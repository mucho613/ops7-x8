use crate::{
    bridge::{MidiEvent, Plugin},
    model::{route, RackConfig},
};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rayon::prelude::*;
use rtrb::Consumer;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    Arc, Mutex,
};
pub const BLOCK: usize = 8192;
pub struct Slot {
    pub plugin: Plugin,
    pub latency: usize,
    left: Vec<f32>,
    right: Vec<f32>,
    delay_l: Vec<f32>,
    delay_r: Vec<f32>,
    cursor: usize,
    gain: f32,
    pan: f32,
    was_audible: bool,
    last_tune: f32,
    events: Vec<MidiEvent>,
}
impl Slot {
    pub fn new(path: &str, rate: f64) -> Result<Self, String> {
        let plugin = Plugin::new(path, rate, BLOCK)?;
        crate::tuning::retune(&plugin.state()?, 0.)?;
        let latency = plugin.latency();
        if latency > 65535 {
            return Err("OPS7 latency exceeds supported compensation".into());
        }
        Ok(Self {
            plugin,
            latency,
            left: vec![0.; BLOCK],
            right: vec![0.; BLOCK],
            delay_l: vec![0.; 65536],
            delay_r: vec![0.; 65536],
            cursor: 0,
            gain: 0.,
            pan: 0.,
            was_audible: false,
            last_tune: f32::NAN,
            events: Vec::with_capacity(4096),
        })
    }
}
impl Slot {
    #[allow(clippy::too_many_arguments)]
    fn render(
        &mut self,
        n: usize,
        cfg: crate::model::SlotConfig,
        pan: f32,
        any_solo: bool,
        max_latency: usize,
        smooth: f32,
        incoming: &[MidiEvent],
        panic: bool,
        metrics: &Metrics,
        index: usize,
    ) {
        let audible = cfg.enabled && !cfg.mute && (!any_solo || cfg.solo);
        self.events.clear();
        if panic || self.was_audible && !audible {
            self.delay_l.fill(0.);
            self.delay_r.fill(0.);
            self.events.extend([
                MidiEvent::new(&[0xb0, 64, 0]),
                MidiEvent::new(&[0xb0, 123, 0]),
                MidiEvent::new(&[0xb0, 120, 0]),
            ]);
        }
        if audible && !panic {
            self.events.extend_from_slice(incoming);
        }
        self.was_audible = audible;
        if !cfg.enabled && self.events.is_empty() {
            self.left[..n].fill(0.);
            self.right[..n].fill(0.);
            metrics.levels[index].store(0f32.to_bits(), Ordering::Relaxed);
            return;
        }
        if self
            .plugin
            .process(&mut self.left[..n], &mut self.right[..n], &self.events)
            .is_err()
        {
            self.left[..n].fill(0.);
            self.right[..n].fill(0.);
            metrics.fault.store(true, Ordering::Relaxed);
            return;
        }
        let target = if audible {
            10f32.powf(cfg.gain_db / 20.)
        } else {
            0.
        };
        let delay = max_latency.saturating_sub(self.latency).min(65535);
        let mut peak = 0f32;
        for j in 0..n {
            self.gain += (target - self.gain) * smooth;
            self.pan += (pan - self.pan) * smooth;
            self.delay_l[self.cursor] = self.left[j];
            self.delay_r[self.cursor] = self.right[j];
            let read = (self.cursor + 65536 - delay) % 65536;
            self.cursor = (self.cursor + 1) % 65536;
            let l = self.delay_l[read] * self.gain * (1. - self.pan.max(0.)).sqrt();
            let r = self.delay_r[read] * self.gain * (1. + self.pan.min(0.)).sqrt();
            self.left[j] = if l.is_finite() { l } else { 0. };
            self.right[j] = if r.is_finite() { r } else { 0. };
            peak = peak.max(self.left[j].abs()).max(self.right[j].abs());
        }
        metrics.levels[index].store(peak.to_bits(), Ordering::Relaxed);
    }
}
pub struct Metrics {
    pub levels: [AtomicU32; 8],
    pub peak: AtomicU32,
    pub load: AtomicU32,
    pub clipped: AtomicBool,
    pub overflow: AtomicBool,
    pub fault: AtomicBool,
    pub skipped: AtomicU32,
    pub callbacks: AtomicU32,
    pub late_blocks: AtomicU32,
    pub max_micros: AtomicU32,
    pub rt_workers: AtomicU32,
}
impl Default for Metrics {
    fn default() -> Self {
        Self {
            levels: std::array::from_fn(|_| AtomicU32::new(0)),
            peak: AtomicU32::new(0),
            load: AtomicU32::new(0),
            clipped: AtomicBool::new(false),
            overflow: AtomicBool::new(false),
            fault: AtomicBool::new(false),
            skipped: AtomicU32::new(0),
            callbacks: AtomicU32::new(0),
            late_blocks: AtomicU32::new(0),
            max_micros: AtomicU32::new(0),
            rt_workers: AtomicU32::new(0),
        }
    }
}
pub struct Engine {
    pub slots: [Option<Slot>; 8],
    pub config: RackConfig,
    pub rate: f64,
    pub metrics: Arc<Metrics>,
    events: Vec<MidiEvent>,
    pool: Option<rayon::ThreadPool>,
    pub panic: bool,
    master: f32,
}
impl Engine {
    pub fn new(rate: f64, metrics: Arc<Metrics>) -> Self {
        Self {
            slots: std::array::from_fn(|_| None),
            config: RackConfig::default(),
            rate,
            metrics,
            events: Vec::with_capacity(4096),
            pool: rayon::ThreadPoolBuilder::new()
                .num_threads(
                    4.min(
                        std::thread::available_parallelism()
                            .map(|n| n.get())
                            .unwrap_or(1),
                    ),
                )
                .thread_name(|i| format!("ops7-dsp-{i}"))
                .build()
                .ok(),
            panic: false,
            master: 0.,
        }
    }
    pub fn realtime(&mut self, enabled: bool, buffer: u32) {
        if let Some(pool) = &self.pool {
            let rate = self.rate as u32;
            let results = pool.broadcast(|_| {
                if enabled {
                    crate::priority::enable(buffer, rate)
                } else {
                    crate::priority::disable();
                    false
                }
            });
            self.metrics.rt_workers.store(
                results.iter().filter(|&&r| r).count() as u32,
                Ordering::Relaxed,
            );
        }
    }
    pub fn apply_tuning(&mut self) {
        for (i, s) in self.slots.iter_mut().enumerate() {
            if let Some(s) = s {
                s.latency = s.plugin.latency();
                let cents = crate::tuning::quantized(self.config.tune(i));
                if !s.last_tune.is_finite() || (s.last_tune - cents).abs() > 0.0001 {
                    if s.plugin.tune(cents).is_err() {
                        self.metrics.fault.store(true, Ordering::Relaxed);
                    } else {
                        s.last_tune = cents;
                        self.panic = true;
                    }
                }
            }
        }
    }
    pub fn refresh_tuning(&mut self) {
        for s in self.slots.iter_mut().flatten() {
            s.last_tune = f32::NAN;
        }
        self.apply_tuning();
    }
    pub fn render(
        &mut self,
        out: &mut [f32],
        channels: usize,
        midi: &mut Consumer<MidiEvent>,
        ui: &mut Consumer<MidiEvent>,
    ) {
        let start = std::time::Instant::now();
        out.fill(0.);
        self.events.clear();
        while let Ok(e) = midi.pop() {
            if self.events.len() < 4000 {
                if let Some(e) = route(e, self.config.channel) {
                    self.events.push(e)
                }
            } else {
                self.panic = true;
            }
        }
        while let Ok(e) = ui.pop() {
            if self.events.len() < 4000 {
                self.events.push(e)
            } else {
                self.panic = true;
            }
        }
        if self.metrics.overflow.swap(false, Ordering::Relaxed) {
            self.panic = true;
        }
        let do_panic = self.panic;
        self.panic = false;
        let any_solo = self.config.slots.iter().any(|s| s.enabled && s.solo);
        let max_latency = self
            .slots
            .iter()
            .enumerate()
            .filter(|(i, _)| self.config.slots[*i].enabled)
            .filter_map(|(_, s)| s.as_ref().map(|s| s.latency))
            .max()
            .unwrap_or(0);
        let smooth = 1. - (-1. / (self.rate as f32 * 0.01)).exp();
        let mut peak = 0f32;
        for (chunk_i, chunk) in out.chunks_mut(BLOCK * channels).enumerate() {
            let n = chunk.len() / channels;
            let pans: [f32; 8] = std::array::from_fn(|i| self.config.pan(i));
            let incoming = if chunk_i == 0 {
                self.events.as_slice()
            } else {
                &[]
            };
            let panic = do_panic && chunk_i == 0;
            let settings = &self.config.slots;
            let metrics = &self.metrics;
            let process = |(i, slot): (usize, &mut Option<Slot>)| {
                if let Some(s) = slot {
                    s.render(
                        n,
                        settings[i],
                        pans[i],
                        any_solo,
                        max_latency,
                        smooth,
                        incoming,
                        panic,
                        metrics,
                        i,
                    );
                }
            };
            if let Some(pool) = &self.pool {
                pool.install(|| self.slots.par_iter_mut().enumerate().for_each(process));
            } else {
                self.slots.iter_mut().enumerate().for_each(process);
            }
            for s in self.slots.iter().flatten() {
                for j in 0..n {
                    if channels == 1 {
                        chunk[j] += (s.left[j] + s.right[j]) * 0.5;
                    } else {
                        chunk[j * channels] += s.left[j];
                        chunk[j * channels + 1] += s.right[j];
                    }
                }
            }
            let target = 10f32.powf(self.config.master_db / 20.);
            for frame in chunk.chunks_mut(channels) {
                self.master += (target - self.master) * smooth;
                for v in frame {
                    *v *= self.master;
                    peak = peak.max(v.abs());
                    if v.abs() > 1. {
                        self.metrics.clipped.store(true, Ordering::Relaxed);
                    }
                    *v = v.clamp(-1., 1.);
                }
            }
        }
        self.metrics.peak.store(peak.to_bits(), Ordering::Relaxed);
        let duration = out.len() as f64 / channels as f64 / self.rate;
        let elapsed = start.elapsed().as_secs_f64();
        self.metrics.callbacks.fetch_add(1, Ordering::Relaxed);
        self.metrics
            .max_micros
            .fetch_max((elapsed * 1_000_000.) as u32, Ordering::Relaxed);
        if elapsed > duration {
            self.metrics.late_blocks.fetch_add(1, Ordering::Relaxed);
        }
        self.metrics.load.store(
            (start.elapsed().as_secs_f64() / duration * 100.) as f32 as u32,
            Ordering::Relaxed,
        );
    }
}
pub fn audio_devices() -> Vec<String> {
    cpal::default_host()
        .output_devices()
        .map(|d| d.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
}
pub struct AudioStream {
    _stream: cpal::Stream,
    priority: Option<audio_thread_priority::RtPriorityThreadInfo>,
}
impl Drop for AudioStream {
    fn drop(&mut self) {
        if let Some(h) = self.priority.take() {
            let _ = audio_thread_priority::demote_thread_from_real_time(h);
        }
    }
}
pub fn start_audio(
    engine: Arc<Mutex<Engine>>,
    name: &str,
    rate: u32,
    buffer: u32,
    mut midi: Consumer<MidiEvent>,
    mut ui: Consumer<MidiEvent>,
) -> Result<(AudioStream, u32), String> {
    let host = cpal::default_host();
    let device = if name.is_empty() {
        host.default_output_device()
    } else {
        host.output_devices()
            .map_err(|e| e.to_string())?
            .find(|d| d.name().ok().as_deref() == Some(name))
    }
    .ok_or("Audio output device not found")?;
    let supported=device.supported_output_configs().map_err(|e|e.to_string())?.filter(|c|c.channels()==2&&c.min_sample_rate().0<=rate&&c.max_sample_rate().0>=rate&&c.sample_format()==cpal::SampleFormat::F32).next().ok_or("Select a stereo float device supporting the chosen rate (e.g. ALSA default / pipewire)")?;
    let mut config = supported.with_sample_rate(cpal::SampleRate(rate)).config();
    // CPAL 0.15 ALSA uses four periods per buffer. Expose the processing
    // period in the UI, not a misleading quarter-sized callback.
    config.buffer_size = cpal::BufferSize::Fixed(buffer.saturating_mul(4));
    let metrics = engine.lock().unwrap().metrics.clone();
    engine.lock().unwrap().realtime(true, buffer);
    let mut priority_set = false;
    let (priority_tx, priority_rx) = std::sync::mpsc::sync_channel(1);
    let err_metrics = metrics.clone();
    let channels = config.channels as usize;
    let stream = device
        .build_output_stream(
            &config,
            move |out: &mut [f32], _| {
                if !priority_set {
                    if let Ok(info) = audio_thread_priority::get_current_thread_info() {
                        let _ = priority_tx.try_send(info);
                    }
                    priority_set = true;
                }
                if let Ok(mut e) = engine.try_lock() {
                    e.render(out, channels, &mut midi, &mut ui)
                } else {
                    out.fill(0.);
                    metrics.skipped.fetch_add(1, Ordering::Relaxed);
                }
            },
            move |_| {
                err_metrics.fault.store(true, Ordering::Relaxed);
            },
            None,
        )
        .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    // Do D-Bus work on the control thread, never inside the audio callback.
    let priority = priority_rx
        .recv_timeout(std::time::Duration::from_millis(200))
        .ok()
        .and_then(|info| {
            match audio_thread_priority::promote_thread_to_real_time(info, BLOCK as u32, rate) {
                Ok(_handle) => Some(info),
                Err(e) => {
                    eprintln!("OPS7 x8: audio priority unavailable: {e}");
                    None
                }
            }
        });
    Ok((
        AudioStream {
            _stream: stream,
            priority,
        },
        rate,
    ))
}
