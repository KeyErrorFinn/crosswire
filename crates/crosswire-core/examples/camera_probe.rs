//! Webcam smoke test: lists cameras, captures for a few seconds and prints frame statistics
//! (frame rate, mean brightness) without saving any picture.
//!   camera_probe [width height fps] [name-substring]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crosswire_core::camera;
use crosswire_core::device::DeviceSlot;

fn main() -> anyhow::Result<()> {
    let a: Vec<u32> = std::env::args().skip(1).filter_map(|v| v.parse().ok()).collect();
    let (w, h, fps) = (
        a.first().copied().unwrap_or(1280),
        a.get(1).copied().unwrap_or(720),
        a.get(2).copied().unwrap_or(30),
    );
    let want = std::env::args().skip(1).find(|v| v.parse::<u32>().is_err());
    let mut chosen = None;
    for c in camera::list_cameras()? {
        println!("camera: {}", c.name);
        if chosen.is_none()
            && want
                .as_ref()
                .is_none_or(|w| c.name.to_lowercase().contains(&w.to_lowercase()))
        {
            chosen = Some(c.id);
        }
    }
    let stats = Arc::new(Mutex::new((0u32, 0f64, 0u32, 0u32)));
    let chroma = Arc::new(Mutex::new((0f64, 0f64, 0f64, 0f64)));
    let c2 = chroma.clone();
    let s2 = stats.clone();
    let err = Arc::new(Mutex::new(None));
    let e2 = err.clone();
    let start = Instant::now();
    let _cam = camera::spawn_camera(
        DeviceSlot::new(chosen),
        w,
        h,
        fps,
        move |f| {
            let mut s = s2.lock().unwrap();
            s.0 += 1;
            let luma = &f.nv12[..(f.width * f.height) as usize];
            s.1 = luma.iter().step_by(97).map(|&v| v as f64).sum::<f64>() / (luma.len() / 97) as f64;
            s.2 = f.width;
            s.3 = f.height;
            let n = (f.width * f.height) as usize;
            let uv = &f.nv12[n..];
            let cnt = (uv.len() / 2) as f64;
            let (mut u, mut v) = (0f64, 0f64);
            for p in uv.as_chunks::<2>().0 {
                u += p[0] as f64;
                v += p[1] as f64;
            }
            let (mn, mx) = luma.iter().fold((255u8, 0u8), |(a, b), &x| (a.min(x), b.max(x)));
            *c2.lock().unwrap() = (u / cnt, v / cnt, mn as f64, mx as f64);
        },
        |w| eprintln!("camera warning: {w}"),
        move |e| *e2.lock().unwrap() = Some(format!("{e:#}")),
        || false,
    );
    std::thread::sleep(Duration::from_secs(4));
    let (n, luma, fw, fh) = *stats.lock().unwrap();
    println!(
        "{n} frames of {fw}x{fh} in {:.1}s = {:.1} fps, mean luma {luma:.0}/255",
        start.elapsed().as_secs_f32(),
        n as f32 / start.elapsed().as_secs_f32()
    );
    let (u, v, mn, mx) = *chroma.lock().unwrap();
    println!("mean U {u:.1}, mean V {v:.1} (neutral = 128/128); luma range {mn}..{mx}");
    if let Some(e) = err.lock().unwrap().take() {
        println!("ERROR: {e}");
    }
    Ok(())
}
