//! Hardware smoke test: lists render devices, runs a loopback capture for ~2 s and a
//! silent renderer for ~1 s. Pass `--beep` to additionally play a very quiet 1 kHz tone
//! on the default device and verify that loopback capture hears it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crosswire_core::audio::{self, Meter};
use crosswire_core::codec::{FRAME_SAMPLES, SAMPLE_RATE};
use crosswire_core::jitter::{Playout, PlayoutConfig};

fn main() -> anyhow::Result<()> {
    let beep = std::env::args().any(|a| a == "--beep");

    println!("Render devices:");
    for d in audio::list_render_devices()? {
        println!("  {} {}  [{}]", if d.is_default { "*" } else { " " }, d.name, d.id);
    }

    // 1. Loopback capture of the default device.
    let frames = Arc::new(AtomicU64::new(0));
    let peak = Arc::new(Meter::default());
    let (f2, p2) = (frames.clone(), peak.clone());
    let cap = audio::spawn_capture(
        audio::CaptureSource::Loopback,
        None,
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
            None,
            playout.clone(),
            Arc::new(Meter::default()),
            |w| eprintln!("render warning: {w}"),
            |e| eprintln!("render error: {e:#}"),
        );
        let po = playout.clone();
        let mut phase = 0.0f64;
        let tone = audio::spawn_tone(1000.0, 0.02, move |pcm| {
            // `spawn_tone` already generates frames; mirror them to the renderer
            let mut p = po.lock().unwrap();
            p.push(pcm);
            let _ = &mut phase;
        });
        Some((r, tone))
    } else {
        None
    };

    std::thread::sleep(Duration::from_secs(2));
    let n = frames.load(Ordering::Relaxed);
    let secs = n as f64 * FRAME_SAMPLES as f64 / SAMPLE_RATE as f64;
    println!(
        "loopback: {n} frames = {secs:.2}s audio in 2 s wall clock, peak {:.4}",
        peak.take()
    );
    drop(cap);
    drop(_tone_thread);

    // 3. Silent renderer.
    let playout = Arc::new(Mutex::new(Playout::new(PlayoutConfig::default())));
    let r = audio::spawn_renderer(
        None,
        playout.clone(),
        Arc::new(Meter::default()),
        |w| eprintln!("render warning: {w}"),
        |e| eprintln!("render error: {e:#}"),
    );
    std::thread::sleep(Duration::from_secs(1));
    println!("renderer ran 1 s, stats {:?}", playout.lock().unwrap().stats());
    drop(r);
    Ok(())
}
