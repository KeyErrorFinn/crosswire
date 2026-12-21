//! Hardware smoke test: lists render devices and the apps playing sound, runs a loopback capture for
//! ~2 s and a silent renderer for ~1 s, and prints the delays measured on each. Pass `--beep` to
//! additionally play a very quiet 1 kHz tone on the default device and verify that loopback capture
//! hears it, or `--app spotify.exe` to record one app instead of the whole device.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crosswire_core::audio::{self, Gauge, Meter};
use crosswire_core::codec::{FRAME_SAMPLES, SAMPLE_RATE};
use crosswire_core::device::DeviceSlot;
use crosswire_core::jitter::{Playout, PlayoutConfig};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let beep = args.iter().any(|a| a == "--beep");
    let app = args
        .iter()
        .position(|a| a == "--app")
        .and_then(|i| args.get(i + 1))
        .map(|exe| format!("{}{}", audio::APP_PREFIX, exe.to_lowercase()));

    println!("Render devices:");
    for d in audio::list_render_devices()? {
        println!("  {} {}  [{}]", if d.is_default { "*" } else { " " }, d.name, d.id);
    }
    println!("Apps with sound:");
    for a in audio::list_audio_apps()? {
        println!("  {} {}  [{}]", if a.active { "*" } else { " " }, a.name, a.id);
    }

    // 1. Loopback capture of the default device (or of one app).
    let frames = Arc::new(AtomicU64::new(0));
    let peak = Arc::new(Meter::default());
    let capture_ms = Arc::new(Gauge::default());
    let (f2, p2) = (frames.clone(), peak.clone());
    let cap = audio::spawn_capture(
        audio::CaptureSource::Loopback,
        DeviceSlot::new(app.clone()),
        capture_ms.clone(),
        move |pcm| {
            f2.fetch_add(1, Ordering::Relaxed);
            p2.update(pcm);
        },
        |w| eprintln!("capture warning: {w}"),
        |e| eprintln!("capture error: {e:#}"),
    );

    // 2. Optional audible check.
    let _tone_thread = if beep {
        let playout = Arc::new(Mutex::new(Playout::new(PlayoutConfig::default())));
        let r = audio::spawn_renderer(
            DeviceSlot::new(None),
            playout.clone(),
            Arc::new(Meter::default()),
            Arc::new(Gauge::default()),
            |w| eprintln!("render warning: {w}"),
            |e| eprintln!("render error: {e:#}"),
        );
        let po = playout.clone();
        let tone = audio::spawn_tone(1000.0, 0.02, move |pcm| {
            // `spawn_tone` already generates frames; mirror them to the renderer.
            po.lock().unwrap().push(pcm);
        });
        Some((r, tone))
    } else {
        None
    };

    std::thread::sleep(Duration::from_secs(2));
    let n = frames.load(Ordering::Relaxed);
    let secs = n as f64 * FRAME_SAMPLES as f64 / SAMPLE_RATE as f64;
    println!(
        "{}: {n} frames = {secs:.2}s audio in 2 s wall clock, peak {:.4}, capture delay {}",
        app.as_deref().unwrap_or("loopback"),
        peak.take(),
        capture_ms
            .get()
            .map_or("not measured (nothing played)".into(), |ms| format!("{ms:.1} ms"))
    );
    drop(cap);
    drop(_tone_thread);

    // 3. Silent renderer.
    let playout = Arc::new(Mutex::new(Playout::new(PlayoutConfig::default())));
    let output_ms = Arc::new(Gauge::default());
    let r = audio::spawn_renderer(
        DeviceSlot::new(None),
        playout.clone(),
        Arc::new(Meter::default()),
        output_ms.clone(),
        |w| eprintln!("render warning: {w}"),
        |e| eprintln!("render error: {e:#}"),
    );
    std::thread::sleep(Duration::from_secs(1));
    println!(
        "renderer ran 1 s, output delay {:?} ms, stats {:?}",
        output_ms.get(),
        playout.lock().unwrap().stats()
    );
    drop(r);
    Ok(())
}
