use crate::{
    bridge::{self, MidiEvent, Plugin},
    model::DEFAULT_PLUGIN,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use std::{
    sync::{atomic::Ordering, Arc, Mutex},
    time::Instant,
};
pub fn run() -> Result<(), String> {
    let mut p = Plugin::new(DEFAULT_PLUGIN, 48000., 256)?;
    println!("OPS7 parameters: {}", p.params().len());
    println!(
        "Master Tune exposed: {}",
        p.params()
            .iter()
            .any(|(_, n, _, _)| n.to_lowercase().contains("master")
                && n.to_lowercase().contains("tun"))
    );
    std::fs::create_dir_all("target/diagnostics").map_err(|e| e.to_string())?;
    for cents in [-10f32, 0., 10.] {
        let mut test = Plugin::new(DEFAULT_PLUGIN, 48000., 8192)?;
        test.tune(cents)?;
        let mut output = Vec::new();
        let mut a = [0.; 256];
        let mut b = [0.; 256];
        for j in 0..188 {
            let ev = if j == 0 {
                vec![MidiEvent::new(&[0x90, 69, 100])]
            } else {
                vec![]
            };
            test.process(&mut a, &mut b, &ev)?;
            for x in a {
                if !x.is_finite() {
                    return Err("Non-finite audio".into());
                }
                output.extend_from_slice(&x.to_le_bytes());
            }
        }
        std::fs::write(format!("target/diagnostics/tune-{cents}.f32"), output)
            .map_err(|e| e.to_string())?;
    }
    {
        let mut test = Plugin::new(DEFAULT_PLUGIN, 48000., 8192)?;
        test.tune(10.)?;
        let mut data = Vec::new();
        let mut l = [0.; 256];
        let mut r = [0.; 256];
        for block in 0..188 {
            let events = if block == 0 {
                vec![
                    MidiEvent::new(&[0xe0, 127, 127]),
                    MidiEvent::new(&[0x90, 69, 100]),
                ]
            } else {
                vec![]
            };
            test.process(&mut l, &mut r, &events)?;
            for v in l {
                data.extend_from_slice(&v.to_le_bytes());
            }
        }
        std::fs::write("target/diagnostics/bend.f32", data).map_err(|e| e.to_string())?;
    }
    let volume = p
        .params()
        .iter()
        .find(|(_, n, _, _)| n == "A:Operator 6 : Volume")
        .map(|p| p.0)
        .ok_or("Volume parameter missing")?;
    p.set(volume, 1.0);
    p.process(&mut [0.; 256], &mut [0.; 256], &[])?;
    if std::env::args().any(|a| a == "--tuning-only") {
        return Ok(());
    }
    let state = p.state()?;
    let mut q = Plugin::new(DEFAULT_PLUGIN, 48000., 256)?;
    q.restore(&state)?;
    let original = p.params();
    let restored = q.params();
    for ((_, name, a, _), (_, _, b, _)) in original.iter().zip(restored.iter()).take(459) {
        if (a - b).abs() > 0.0001 {
            return Err(format!("State mismatch: {name}"));
        }
    }
    p.process(
        &mut [0.; 256],
        &mut [0.; 256],
        &[MidiEvent::new(&[0x90, 60, 100])],
    )?;
    println!(
        "State restore: passed ({} bytes); latency {} samples",
        state.len(),
        p.latency()
    );
    drop(q);
    drop(p);
    for n in [1, 2, 4, 8] {
        let metrics = Arc::new(crate::engine::Metrics::default());
        let mut e = crate::engine::Engine::new(48000., metrics.clone());
        e.config.template(n);
        for i in 0..n {
            e.slots[i] = Some(crate::engine::Slot::new(DEFAULT_PLUGIN, 48000.)?);
        }
        e.apply_tuning();
        let (mut tx, mut rx) = rtrb::RingBuffer::new(4096);
        let (_utx, mut urx) = rtrb::RingBuffer::new(4096);
        for note in [48, 55, 60, 64, 67, 71] {
            tx.push(MidiEvent::new(&[0x90, note, 100])).unwrap();
        }
        tx.push(MidiEvent::new(&[0xb0, 64, 127])).unwrap();
        let start = Instant::now();
        let mut out = [0.; 512];
        let mut peak = 0f32;
        let mut worst = 0f64;
        for block in 0..6000 {
            if block % 375 == 374 {
                for note in [48, 55, 60, 64, 67, 71] {
                    tx.push(MidiEvent::new(&[0x80, note, 0])).unwrap();
                    tx.push(MidiEvent::new(&[0x90, note, 100])).unwrap();
                }
            }
            let t = Instant::now();
            e.render(&mut out, 2, &mut rx, &mut urx);
            worst = worst.max(t.elapsed().as_secs_f64());
            for v in out {
                if !v.is_finite() {
                    return Err("Non-finite mix".into());
                }
                peak = peak.max(v.abs());
            }
        }
        if peak < 1e-5 || metrics.fault.load(Ordering::Relaxed) {
            return Err(format!("{n}-slot render failed"));
        }
        for i in 0..n {
            if f32::from_bits(metrics.levels[i].load(Ordering::Relaxed)) <= 0. {
                return Err(format!("Slot {} silent", i + 1));
            }
        }
        println!(
            "{n} slots: 32 s / {:.3} s wall, DSP {:.1}%, worst block {:.2} ms, peak {:.4}",
            start.elapsed().as_secs_f64(),
            start.elapsed().as_secs_f64() / 32. * 100.,
            worst * 1000.,
            peak
        );
        e.panic = true;
        for _ in 0..500 {
            e.render(&mut out, 2, &mut rx, &mut urx);
        }
        let tail = out.iter().fold(0f32, |a, &b| a.max(b.abs()));
        if tail > 0.0001 {
            return Err(format!("Panic left audio: {tail}"));
        }
        if n == 8 {
            let states: Result<Vec<_>, _> = e
                .slots
                .iter()
                .map(|s| {
                    s.as_ref()
                        .map(|s| s.plugin.state().map(|b| STANDARD.encode(b)))
                        .transpose()
                })
                .collect();
            let file = crate::model::RackFile {
                version: 1,
                plugin_path: DEFAULT_PLUGIN.into(),
                config: e.config.clone(),
                states: states?.try_into().unwrap(),
            };
            file.validate()?;
            let text = serde_json::to_vec(&file).map_err(|e| e.to_string())?;
            let restored: crate::model::RackFile =
                serde_json::from_slice(&text).map_err(|e| e.to_string())?;
            restored.validate()?;
            for i in 0..8 {
                let raw = STANDARD
                    .decode(restored.states[i].as_ref().unwrap())
                    .map_err(|e| e.to_string())?;
                e.slots[i].as_mut().unwrap().plugin.restore(&raw)?;
            }
            e.apply_tuning();
            std::fs::write("target/diagnostics/roundtrip.ops7rack", text)
                .map_err(|e| e.to_string())?;
            println!("8-slot rack round trip: passed");
        }
    }
    println!("All offline checks passed");
    Ok(())
}
pub fn audio() -> Result<(), String> {
    let metrics = Arc::new(crate::engine::Metrics::default());
    let mut engine = crate::engine::Engine::new(48000., metrics.clone());
    engine.config.template(8);
    engine.config.master_db = -60.;
    for i in 0..8 {
        engine.slots[i] = Some(crate::engine::Slot::new(DEFAULT_PLUGIN, 48000.)?);
    }
    engine.apply_tuning();
    engine.panic = false;
    let e = Arc::new(Mutex::new(engine));
    let long = std::env::args().any(|a| a == "--long-audio-test");
    let buffers: &[u32] = if long { &[512] } else { &[256, 512, 1024] };
    for &buffer in buffers {
        metrics.callbacks.store(0, Ordering::Relaxed);
        metrics.late_blocks.store(0, Ordering::Relaxed);
        metrics.max_micros.store(0, Ordering::Relaxed);
        let (mut tx, rx) = rtrb::RingBuffer::new(4096);
        let (_utx, urx) = rtrb::RingBuffer::new(4096);
        let (stream, _) = crate::engine::start_audio(e.clone(), "", 48000, buffer, rx, urx)?;
        std::thread::sleep(std::time::Duration::from_millis(100));
        for n in [48, 55, 60, 64, 67, 71] {
            tx.push(MidiEvent::new(&[0x90, n, 100])).unwrap();
        }
        tx.push(MidiEvent::new(&[0xb0, 64, 127])).unwrap();
        let mut last_chord = 0;
        let start = Instant::now();
        while start.elapsed().as_secs() < if long { 30 } else { 5 } {
            let chord = start.elapsed().as_secs() / 2;
            if chord > last_chord {
                last_chord = chord;
                for n in [48, 55, 60, 64, 67, 71] {
                    tx.push(MidiEvent::new(&[0x80, n, 0])).unwrap();
                    tx.push(MidiEvent::new(&[0x90, n, 100])).unwrap();
                }
            }
            bridge::pump();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let rt_workers = metrics.rt_workers.load(Ordering::Relaxed);
        drop(stream);
        e.lock().unwrap().realtime(false, buffer);
        if metrics.fault.load(Ordering::Relaxed) {
            return Err("Audio stream fault".into());
        }
        println!("8 OPS7 / RT workers {rt_workers} / ALSA default / 48 kHz / {buffer}: {} callbacks, {} late blocks, worst {:.3} ms (master -60 dB)",metrics.callbacks.load(Ordering::Relaxed),metrics.late_blocks.load(Ordering::Relaxed),metrics.max_micros.load(Ordering::Relaxed)as f32/1000.);
        e.lock().unwrap().panic = true;
    }
    // Explicitly destroy all plugins on the message thread.
    e.lock().unwrap().slots = std::array::from_fn(|_| None);
    Ok(())
}
pub fn editor() -> Result<(), String> {
    std::fs::create_dir_all("target/diagnostics").map_err(|e| e.to_string())?;
    let mut p = Plugin::new(DEFAULT_PLUGIN, 48000., 256)?;
    p.editor(1)?;
    let start = Instant::now();
    while start.elapsed().as_secs() < 120 {
        bridge::pump();
        std::fs::write("target/diagnostics/editor-state.bin", p.state()?)
            .map_err(|e| e.to_string())?;
        p.process(&mut [0.; 256], &mut [0.; 256], &[])?;
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    Ok(())
}
