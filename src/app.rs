use crate::{
    bridge::{self, MidiEvent},
    engine::{self, Engine, Metrics, Slot},
    model::{RackConfig, RackFile, DEFAULT_PLUGIN},
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use eframe::egui::{self, Color32, RichText};
use rtrb::{Producer, RingBuffer};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc, Mutex},
};
#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    plugin: String,
    audio: String,
    midi: String,
    rate: u32,
    buffer: u32,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            plugin: DEFAULT_PLUGIN.into(),
            audio: String::new(),
            midi: String::new(),
            rate: 48000,
            buffer: 512,
        }
    }
}
fn settings_path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        })
        .join("ops7-x8/settings.json")
}
pub struct App {
    settings: Settings,
    config: RackConfig,
    engine: Arc<Mutex<Engine>>,
    metrics: Arc<Metrics>,
    stream: Option<engine::AudioStream>,
    midi: Option<midir::MidiInputConnection<()>>,
    ui_events: Option<Producer<MidiEvent>>,
    status: String,
    errors: [String; 8],
    loaded: [bool; 8],
    selected: usize,
    copy_target: usize,
    audio_devices: Vec<String>,
    midi_devices: Vec<String>,
    show_settings: bool,
    initialized: bool,
    dirty: bool,
    file: Option<PathBuf>,
    held: Option<u8>,
    sustain: bool,
    last_midi_check: std::time::Instant,
}
impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        let mut style = (*cc.egui_ctx.style()).clone();
        style.spacing.item_spacing = egui::vec2(10., 10.);
        style
            .text_styles
            .insert(egui::TextStyle::Body, egui::FontId::proportional(14.));
        style
            .text_styles
            .insert(egui::TextStyle::Button, egui::FontId::proportional(14.));
        style.visuals.panel_fill = Color32::from_rgb(16, 22, 30);
        style.visuals.widgets.inactive.bg_fill = Color32::from_rgb(30, 41, 54);
        cc.egui_ctx.set_style(style);
        let mut settings: Settings = std::fs::read(settings_path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        if ![44100, 48000, 96000].contains(&settings.rate) {
            settings.rate = 48000;
        }
        if ![128, 256, 512, 1024].contains(&settings.buffer) {
            settings.buffer = 512;
        }
        let metrics = Arc::new(Metrics::default());
        let engine = Arc::new(Mutex::new(Engine::new(
            settings.rate as f64,
            metrics.clone(),
        )));
        let mut a = Self {
            settings,
            config: RackConfig::default(),
            engine,
            metrics,
            stream: None,
            midi: None,
            ui_events: None,
            status: "Loading OPS7…".into(),
            errors: std::array::from_fn(|_| String::new()),
            loaded: [false; 8],
            selected: 0,
            copy_target: 1,
            audio_devices: vec![],
            midi_devices: vec![],
            show_settings: false,
            initialized: false,
            dirty: false,
            file: None,
            held: None,
            sustain: false,
            last_midi_check: std::time::Instant::now(),
        };
        a.refresh_devices();
        a
    }
    fn refresh_devices(&mut self) {
        self.audio_devices = engine::audio_devices();
        self.midi_devices = midir::MidiInput::new("OPS7 x8 discovery")
            .map(|m| {
                m.ports()
                    .iter()
                    .filter_map(|p| m.port_name(p).ok())
                    .collect()
            })
            .unwrap_or_default();
        if self.settings.midi.is_empty() {
            if let Some(n) = self.midi_devices.iter().find(|n| n.contains("Keystation")) {
                self.settings.midi = n.clone();
            }
        }
    }
    fn report(&mut self, result: Result<(), String>, success: &str) {
        self.status = match result {
            Ok(()) => success.into(),
            Err(e) => format!("Error: {e}"),
        };
    }
    fn sync(&mut self) {
        let mut e = self.engine.lock().unwrap();
        let changed_channel = e.config.channel != self.config.channel;
        e.config = self.config.clone();
        e.apply_tuning();
        if changed_channel {
            e.panic = true;
        }
        self.dirty = true;
    }
    fn load_enabled(&mut self) -> Result<(), String> {
        let mut e = self.engine.lock().unwrap();
        let seed = e.slots[self.selected]
            .as_ref()
            .map(|s| s.plugin.state())
            .transpose()?;
        let mut first_error = None;
        for i in 0..8 {
            if self.config.slots[i].enabled && e.slots[i].is_none() {
                match Slot::new(&self.settings.plugin, e.rate) {
                    Ok(mut s) => {
                        if let Some(b) = &seed {
                            s.plugin.restore(b)?;
                        }
                        e.slots[i] = Some(s);
                        self.loaded[i] = true;
                        self.errors[i].clear();
                    }
                    Err(err) => {
                        self.errors[i] = err.clone();
                        first_error = Some(err);
                    }
                }
            }
        }
        e.config = self.config.clone();
        e.apply_tuning();
        e.panic = true;
        first_error.map_or(Ok(()), Err)
    }
    fn stop(&mut self) {
        self.stream.take();
        self.midi.take();
        self.ui_events.take();
        self.held = None;
        self.sustain = false;
        let mut e = self.engine.lock().unwrap();
        e.realtime(false, self.settings.buffer);
        e.panic = true;
        for level in &self.metrics.levels {
            level.store(0f32.to_bits(), Ordering::Relaxed);
        }
        self.metrics.peak.store(0f32.to_bits(), Ordering::Relaxed);
        self.metrics.load.store(0, Ordering::Relaxed);
    }
    fn start(&mut self) -> Result<(), String> {
        self.stop();
        if self.engine.lock().unwrap().rate != self.settings.rate as f64 {
            self.reconfigure()?;
        }
        self.load_enabled()?;
        let (mut midi_tx, midi_rx) = RingBuffer::new(4096);
        let (ui_tx, ui_rx) = RingBuffer::new(4096);
        let metrics = self.metrics.clone();
        if !self.settings.midi.is_empty() {
            let mut m = midir::MidiInput::new("OPS7 x8").map_err(|e| e.to_string())?;
            m.ignore(midir::Ignore::Sysex | midir::Ignore::Time);
            let port = m
                .ports()
                .into_iter()
                .find(|p| m.port_name(p).ok().as_deref() == Some(&self.settings.midi))
                .ok_or("MIDI input disconnected; choose another input in Audio / MIDI")?;
            self.midi = Some(
                m.connect(
                    &port,
                    "OPS7 x8 input",
                    move |_, bytes, _| {
                        if !bytes.is_empty()
                            && bytes.len() <= 3
                            && midi_tx.push(MidiEvent::new(bytes)).is_err()
                        {
                            metrics.overflow.store(true, Ordering::Relaxed);
                        }
                    },
                    (),
                )
                .map_err(|e| e.to_string())?,
            );
        }
        let result = engine::start_audio(
            self.engine.clone(),
            &self.settings.audio,
            self.settings.rate,
            self.settings.buffer,
            midi_rx,
            ui_rx,
        );
        match result {
            Ok((s, _)) => {
                self.stream = Some(s);
                self.ui_events = Some(ui_tx);
                self.metrics.fault.store(false, Ordering::Relaxed);
                Ok(())
            }
            Err(e) => {
                self.midi.take();
                self.engine
                    .lock()
                    .unwrap()
                    .realtime(false, self.settings.buffer);
                Err(e)
            }
        }
    }
    fn send(&mut self, bytes: &[u8]) {
        if let Some(p) = &mut self.ui_events {
            if p.push(MidiEvent::new(bytes)).is_err() {
                self.metrics.overflow.store(true, Ordering::Relaxed);
            }
        }
    }
    fn copy(&mut self, all: bool) -> Result<(), String> {
        let mut e = self.engine.lock().unwrap();
        let state = e.slots[self.selected]
            .as_ref()
            .ok_or("Load the source slot first")?
            .plugin
            .state()?;
        for i in 0..8 {
            if i != self.selected
                && ((all && self.config.slots[i].enabled) || (!all && i == self.copy_target))
            {
                if let Some(s) = &mut e.slots[i] {
                    s.plugin.restore(&state)?;
                }
            }
        }
        e.refresh_tuning();
        e.panic = true;
        self.dirty = true;
        Ok(())
    }
    fn save(&mut self, path: &Path) -> Result<(), String> {
        let e = self.engine.lock().unwrap();
        let mut states: [Option<String>; 8] = std::array::from_fn(|_| None);
        for (i, s) in e.slots.iter().enumerate() {
            if let Some(s) = s {
                states[i] = Some(STANDARD.encode(s.plugin.state()?));
            }
        }
        let file = RackFile {
            version: 1,
            plugin_path: self.settings.plugin.clone(),
            config: self.config.clone(),
            states,
        };
        file.validate()?;
        let bytes = serde_json::to_vec_pretty(&file).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("ops7rack.tmp");
        std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
        drop(e);
        self.file = Some(path.into());
        self.dirty = false;
        Ok(())
    }
    fn open(&mut self, path: &Path) -> Result<(), String> {
        let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
        if meta.len() > 128 * 1024 * 1024 {
            return Err("Rack exceeds 128 MiB".into());
        }
        let file: RackFile =
            serde_json::from_slice(&std::fs::read(path).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        file.validate()?;
        let states: Vec<_> = file
            .states
            .iter()
            .map(|s| {
                s.as_ref()
                    .map(|s| STANDARD.decode(s).map_err(|e| e.to_string()))
                    .transpose()
            })
            .collect::<Result<_, _>>()?;
        let plugin = if Path::new(&file.plugin_path).exists() {
            file.plugin_path
        } else {
            self.settings.plugin.clone()
        };
        let rate = self.engine.lock().unwrap().rate;
        let mut slots: [Option<Slot>; 8] = std::array::from_fn(|_| None);
        for (i, b) in states.iter().enumerate() {
            if let Some(b) = b {
                let mut s = Slot::new(&plugin, rate)?;
                s.plugin.restore(b)?;
                slots[i] = Some(s);
            }
        }
        self.stop();
        let mut e = self.engine.lock().unwrap();
        e.slots = slots;
        e.config = file.config.clone();
        e.apply_tuning();
        e.panic = true;
        self.config = file.config;
        self.loaded = std::array::from_fn(|i| e.slots[i].is_some());
        self.errors = std::array::from_fn(|_| String::new());
        self.settings.plugin = plugin;
        self.file = Some(path.into());
        self.dirty = false;
        Ok(())
    }
    fn reconfigure(&mut self) -> Result<(), String> {
        self.stop();
        let mut e = self.engine.lock().unwrap();
        let mut replacements: [Option<Slot>; 8] = std::array::from_fn(|_| None);
        for (i, old) in e.slots.iter().enumerate() {
            if let Some(old) = old {
                let state = old.plugin.state()?;
                let mut s = Slot::new(&self.settings.plugin, self.settings.rate as f64)?;
                s.plugin.restore(&state)?;
                replacements[i] = Some(s);
            }
        }
        e.slots = replacements;
        e.rate = self.settings.rate as f64;
        e.apply_tuning();
        drop(e);
        let path = settings_path();
        std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        std::fs::write(path, serde_json::to_vec_pretty(&self.settings).unwrap())
            .map_err(|e| e.to_string())?;
        Ok(())
    }
    fn settings_ui(&mut self, ctx: &egui::Context) {
        let mut open = self.show_settings;
        egui::Window::new("Audio / MIDI / OPS7")
            .open(&mut open)
            .resizable(true)
            .show(ctx, |ui| {
                ui.label("Output device (ALSA / PipeWire)");
                egui::ComboBox::from_id_salt("audio")
                    .selected_text(if self.settings.audio.is_empty() {
                        "System default"
                    } else {
                        &self.settings.audio
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.settings.audio,
                            String::new(),
                            "System default",
                        );
                        for n in &self.audio_devices {
                            ui.selectable_value(&mut self.settings.audio, n.clone(), n);
                        }
                    });
                ui.label("MIDI input");
                egui::ComboBox::from_id_salt("midi")
                    .selected_text(if self.settings.midi.is_empty() {
                        "On-screen keyboard only"
                    } else {
                        &self.settings.midi
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.settings.midi,
                            String::new(),
                            "On-screen keyboard only",
                        );
                        for n in &self.midi_devices {
                            ui.selectable_value(&mut self.settings.midi, n.clone(), n);
                        }
                    });
                egui::ComboBox::from_label("Sample rate")
                    .selected_text(self.settings.rate.to_string())
                    .show_ui(ui, |ui| {
                        for n in [44100, 48000, 96000] {
                            ui.selectable_value(&mut self.settings.rate, n, n.to_string());
                        }
                    });
                egui::ComboBox::from_label("DSP block samples (ALSA: 4 periods)")
                    .selected_text(self.settings.buffer.to_string())
                    .show_ui(ui, |ui| {
                        for n in [128, 256, 512, 1024] {
                            ui.selectable_value(&mut self.settings.buffer, n, n.to_string());
                        }
                    });
                ui.label("OPS7 VST3 bundle");
                ui.text_edit_singleline(&mut self.settings.plugin);
                if ui.button("Choose .vst3 directory…").clicked() {
                    if let Some(p) = rfd::FileDialog::new()
                        .set_directory("/usr/lib/vst3")
                        .pick_folder()
                    {
                        self.settings.plugin = p.display().to_string();
                    }
                }
                ui.horizontal(|ui| {
                    if ui.button("Refresh devices").clicked() {
                        self.refresh_devices();
                    }
                    if ui.button("Apply (stops audio)").clicked() {
                        let result = self.reconfigure();
                        self.report(result, "Settings saved. Press Start audio.");
                    }
                });
            });
        self.show_settings = open;
    }
}
impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::Q)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        bridge::pump();
        if self.stream.is_some()
            && !self.settings.midi.is_empty()
            && self.last_midi_check.elapsed().as_secs() >= 1
        {
            self.last_midi_check = std::time::Instant::now();
            let present = midir::MidiInput::new("OPS7 x8 check")
                .map(|m| {
                    m.ports()
                        .iter()
                        .any(|p| m.port_name(p).ok().as_deref() == Some(&self.settings.midi))
                })
                .unwrap_or(false);
            if !present {
                self.stop();
                self.status =
                    "MIDI input disconnected. Audio stopped; reconnect and press Start audio."
                        .into();
            }
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
        if !self.initialized {
            self.initialized = true;
            let result = self.load_enabled();
            self.report(
                result,
                "Ready. Choose an OPS7 sound, then Copy to enabled. Press Start audio to play.",
            );
        }
        let mut changed = false;
        let mut load = false;
        egui::TopBottomPanel::top("header").show(ctx, |ui| {
            ui.add_space(12.);
            ui.horizontal(|ui| {
                ui.heading(
                    RichText::new("OPS7 ×8")
                        .size(30.)
                        .color(Color32::from_rgb(116, 221, 210)),
                );
                ui.label("FM PERFORMANCE RACK");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Audio / MIDI").clicked() {
                        self.show_settings = true;
                    }
                    if ui.button("PANIC").clicked() {
                        self.engine.lock().unwrap().panic = true;
                        self.sustain = false;
                    }
                    if self.stream.is_some() {
                        if ui.button("■ Stop audio").clicked() {
                            self.stop();
                            self.status = "Audio stopped".into();
                        }
                    } else if ui.button("▶ Start audio").clicked() {
                        let r = self.start();
                        self.report(r, "Audio running");
                    }
                });
            });
            ui.horizontal(|ui| {
                if ui.button("Open rack…").clicked() {
                    if let Some(p) = rfd::FileDialog::new()
                        .add_filter("OPS7 rack", &["ops7rack"])
                        .pick_file()
                    {
                        let r = self.open(&p);
                        self.report(r, "Rack restored. Press Start audio.");
                    }
                }
                if ui.button("Save rack…").clicked() {
                    if let Some(p) = rfd::FileDialog::new()
                        .add_filter("OPS7 rack", &["ops7rack"])
                        .set_file_name("Electric Piano.ops7rack")
                        .save_file()
                    {
                        let r = self.save(&p);
                        self.report(r, "Rack saved");
                    }
                }
                ui.label(format!(
                    "{}{}",
                    self.file
                        .as_ref()
                        .and_then(|p| p.file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or("Untitled rack".into()),
                    if self.dirty { " •" } else { "" }
                ));
            });
            ui.add_space(6.);
        });
        egui::TopBottomPanel::bottom("footer").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(&self.status);
            });
            ui.horizontal(|ui| {
                ui.label(format!(
                    "DSP {}%  ·  {} Hz / {} samples  ·  Main {:.1} dBFS",
                    self.metrics.load.load(Ordering::Relaxed),
                    self.settings.rate,
                    self.settings.buffer,
                    20. * f32::from_bits(self.metrics.peak.load(Ordering::Relaxed))
                        .max(1e-6)
                        .log10()
                ));
                if self.metrics.clipped.load(Ordering::Relaxed)
                    && ui
                        .add(egui::Button::new(
                            RichText::new("CLIP · Reset").color(Color32::LIGHT_RED),
                        ))
                        .clicked()
                {
                    self.metrics.clipped.store(false, Ordering::Relaxed);
                }
                if self.metrics.fault.load(Ordering::Relaxed) {
                    ui.colored_label(Color32::LIGHT_RED, "Audio error — stop and restart audio");
                }
                ui.label(format!(
                    "Control pauses: {}",
                    self.metrics.skipped.load(Ordering::Relaxed)
                ));
            });
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label("LAYER TEMPLATE");
                for n in [2, 4, 8] {
                    if ui.button(format!("{n} units")).clicked() {
                        self.config.template(n);
                        changed = true;
                        load = true;
                    }
                }
                ui.separator();
                if ui.button("Copy selected to enabled units").clicked() {
                    let r = self.copy(true);
                    self.report(r, "OPS7 sound and FX copied; rack offsets retained");
                }
            });
            ui.horizontal(|ui| {
                changed |= ui
                    .add(
                        egui::Slider::new(&mut self.config.spread, 0. ..=20.)
                            .text("Detune · cents"),
                    )
                    .changed();
                changed |= ui
                    .add(egui::Slider::new(&mut self.config.width, 0. ..=1.).text("Width"))
                    .changed();
                changed |= ui
                    .add(
                        egui::Slider::new(&mut self.config.master_db, -60. ..=6.).text("Master dB"),
                    )
                    .changed();
            });
            ui.horizontal(|ui| {
                ui.label("Receive channel");
                egui::ComboBox::from_id_salt("channel")
                    .selected_text(if self.config.channel == 0 {
                        "Omni".into()
                    } else {
                        self.config.channel.to_string()
                    })
                    .show_ui(ui, |ui| {
                        changed |= ui
                            .selectable_value(&mut self.config.channel, 0, "Omni")
                            .changed();
                        for n in 1..=16 {
                            changed |= ui
                                .selectable_value(&mut self.config.channel, n, n.to_string())
                                .changed();
                        }
                    });
                ui.label(
                    "Native Master Tune · 1.17 cent steps · re-play held notes after adjusting.",
                );
            });
            ui.horizontal(|ui| {
                ui.label("Copy selected sound to");
                egui::ComboBox::from_id_salt("copy_target")
                    .selected_text(format!("Unit {:02}", self.copy_target + 1))
                    .show_ui(ui, |ui| {
                        for i in 0..8 {
                            ui.selectable_value(
                                &mut self.copy_target,
                                i,
                                format!("Unit {:02}", i + 1),
                            );
                        }
                    });
                if ui.button("Copy to unit").clicked() {
                    if self.copy_target == self.selected {
                        self.status = "Choose a different target unit".into();
                    } else if !self.loaded[self.copy_target] {
                        self.status = "Enable the target unit to load it first".into();
                    } else {
                        let r = self.copy(false);
                        self.report(r, "Sound copied to target unit");
                    }
                }
            });
            ui.add_space(10.);
            egui::ScrollArea::vertical()
                .max_height(510.)
                .show(ui, |ui| {
                    egui::Grid::new("rack")
                        .num_columns(9)
                        .min_col_width((ui.available_width() - 112.) / 9.)
                        .spacing([14., 12.])
                        .striped(true)
                        .show(ui, |ui| {
                            for s in [
                                "UNIT",
                                "ON",
                                "MUTE / SOLO",
                                "LEVEL",
                                "BALANCE TRIM",
                                "TUNE TRIM",
                                "ACTUAL",
                                "OUTPUT",
                                "EDITOR",
                            ] {
                                ui.label(RichText::new(s).small().color(Color32::GRAY));
                            }
                            ui.end_row();
                            for i in 0..8 {
                                let tune = crate::tuning::quantized(self.config.tune(i));
                                let pan = self.config.pan(i);
                                if ui
                                    .selectable_label(
                                        self.selected == i,
                                        RichText::new(format!("{:02}", i + 1)).size(22.),
                                    )
                                    .clicked()
                                {
                                    self.selected = i;
                                }
                                let s = &mut self.config.slots[i];
                                let en = ui.checkbox(&mut s.enabled, "").changed();
                                changed |= en;
                                load |= en && s.enabled;
                                ui.horizontal(|ui| {
                                    changed |= ui.toggle_value(&mut s.mute, "M").changed();
                                    changed |= ui.toggle_value(&mut s.solo, "S").changed();
                                });
                                changed |= ui
                                    .add(
                                        egui::DragValue::new(&mut s.gain_db)
                                            .range(-60. ..=6.)
                                            .speed(0.2)
                                            .suffix(" dB"),
                                    )
                                    .changed();
                                changed |= ui
                                    .add(
                                        egui::DragValue::new(&mut s.pan_trim)
                                            .range(-1. ..=1.)
                                            .speed(0.01),
                                    )
                                    .changed();
                                changed |= ui
                                    .add(
                                        egui::DragValue::new(&mut s.tune_trim)
                                            .range(-50. ..=50.)
                                            .speed(0.1)
                                            .suffix(" ct"),
                                    )
                                    .changed();
                                ui.label(format!("{tune:+.1} ct / {pan:+.2}"));
                                let peak =
                                    f32::from_bits(self.metrics.levels[i].load(Ordering::Relaxed));
                                let fraction =
                                    ((20. * peak.max(1e-6).log10() + 60.) / 60.).clamp(0., 1.);
                                let (rect, _) = ui.allocate_exact_size(
                                    egui::vec2(100., 12.),
                                    egui::Sense::hover(),
                                );
                                ui.painter()
                                    .rect_filled(rect, 3., Color32::from_rgb(8, 12, 17));
                                if fraction > 0. {
                                    let mut fill = rect;
                                    fill.max.x = fill.min.x + fill.width() * fraction;
                                    ui.painter().rect_filled(
                                        fill,
                                        3.,
                                        Color32::from_rgb(90, 205, 181),
                                    );
                                }
                                if self.loaded[i] {
                                    if ui.button("OPS7 ↗").clicked() {
                                        let r = self.engine.lock().unwrap().slots[i]
                                            .as_mut()
                                            .unwrap()
                                            .plugin
                                            .editor(i + 1);
                                        self.report(r, "Edit sound and internal FX in OPS7");
                                    }
                                } else {
                                    ui.label(if self.errors[i].is_empty() {
                                        "Not loaded"
                                    } else {
                                        "Load failed"
                                    })
                                    .on_hover_text(&self.errors[i]);
                                }
                                ui.end_row();
                            }
                        });
                });
            ui.add_space(18.);
            ui.separator();
            ui.horizontal(|ui| {
                ui.label("AUDITION  C3–C5");
                if ui.toggle_value(&mut self.sustain, "Sustain").changed() {
                    self.send(&[0xb0, 64, if self.sustain { 127 } else { 0 }]);
                }
                ui.label("Velocity 100 · release outside the keyboard also sends Note Off");
            });
            let mut hover_note = None;
            ui.horizontal(|ui| {
                for n in 48u8..=72 {
                    let black = matches!(n % 12, 1 | 3 | 6 | 8 | 10);
                    let color = if self.held == Some(n) {
                        Color32::from_rgb(80, 190, 176)
                    } else if black {
                        Color32::from_rgb(35, 47, 61)
                    } else {
                        Color32::from_rgb(196, 208, 215)
                    };
                    let response = ui.add_sized(
                        [28., if black { 58. } else { 84. }],
                        egui::Button::new(
                            RichText::new(if n % 12 == 0 {
                                format!("C{}", n / 12 - 1)
                            } else {
                                "".into()
                            })
                            .color(if black {
                                Color32::WHITE
                            } else {
                                Color32::BLACK
                            }),
                        )
                        .fill(color)
                        .sense(egui::Sense::click_and_drag()),
                    );
                    if response.contains_pointer() {
                        hover_note = Some(n);
                    }
                }
            });
            let down = ctx.input(|i| i.pointer.primary_down());
            let next = if down { hover_note } else { None };
            if next != self.held {
                if let Some(n) = self.held {
                    self.send(&[0x80, n, 0]);
                }
                if let Some(n) = next {
                    self.send(&[0x90, n, 100]);
                }
                self.held = next;
            }
        });
        if load {
            let r = self.load_enabled();
            self.report(
                r,
                "Layer template ready. Copy your selected sound to the enabled units.",
            );
        }
        if changed {
            self.sync();
        }
        if self.show_settings {
            self.settings_ui(ctx);
        }
    }
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.stop();
        self.engine.lock().unwrap().slots = std::array::from_fn(|_| None);
        let p = settings_path();
        let _ = std::fs::create_dir_all(p.parent().unwrap());
        if let Ok(b) = serde_json::to_vec_pretty(&self.settings) {
            let _ = std::fs::write(p, b);
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // Also covers a GUI/event-loop error: never let the audio callback own
        // the last plugin reference and destroy a native editor off-thread.
        self.stream.take();
        self.midi.take();
        self.ui_events.take();
        if let Ok(mut engine) = self.engine.lock() {
            engine.realtime(false, self.settings.buffer);
            engine.slots = std::array::from_fn(|_| None);
        }
    }
}
