//! Headless command-line front end, handy for testing on a VM or a second PC.
//!
//!   cli devices
//!   cli listen  [stream flags] [--port N] [--target-ms 30] [--seconds N]
//!   cli connect --addr <host:port> --pin <123456> [stream flags] [--seconds N]
//!   cli phone   [stream flags] [--code ABCDEFGHIJKLMNOP] [--port N]   (waits for the Android app / phone page)
//!
//! Stream flags (at least one of `--system` / `--mic` must be `send` or `play`):
//!   --system send|play|off      system audio (send = capture loopback, play = on headphones)
//!   --mic    send|play|off      microphone   (send = real mic, play = e.g. into a virtual cable)
//!   --camera send|play|off      webcam (send = capture, play = decode and count frames)
//!   --camera-device <id>  --camera-tone (synthetic picture)  --camera-file <f> (keep latest frame, NV12)
//!   --camera-size 1280x720  --camera-fps 30  --camera-kbps 3000   (sending side)
//!   --system-device <id>  --mic-device <id>   device ids from `cli devices`
//!   --system-tone / --mic-tone  send a quiet test tone instead of capturing a device
//!   --system-wav <f> / --mic-wav <f>   record received audio to a file instead of playing it
//!   --name <NAME>   the name the other side sees (default: this computer's name), e.g. two test PCs on one machine

use crosswire_core::audio::{self, Flow};
use crosswire_core::session::{self, SessionConfig, SessionEvent, SinkKind, SourceKind, StreamConfig};
use crosswire_core::wire::{Role, StreamKind};

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn stream_arg(args: &[String], kind: StreamKind, name: &str, tone_hz: f64) -> anyhow::Result<Option<StreamConfig>> {
    let role = match arg(args, &format!("--{name}")).as_deref() {
        None | Some("off") => return Ok(None),
        Some("send") => Role::Send,
        Some("play") => Role::Play,
        Some(o) => anyhow::bail!("--{name} must be send, play or off (got {o})"),
    };
    let mut s = StreamConfig::new(kind, role);
    s.device_id = arg(args, &format!("--{name}-device"));
    if flag(args, &format!("--{name}-tone")) {
        s.source = if kind == StreamKind::Camera {
            SourceKind::TestPattern
        } else {
            SourceKind::Tone {
                freq_hz: tone_hz,
                amplitude: 0.05,
            }
        };
    }
    if kind == StreamKind::Camera {
        s.sink = match arg(args, "--camera-file") {
            Some(p) => SinkKind::VideoFile(p.into()),
            None => SinkKind::VideoFile(std::env::temp_dir().join("crosswire-camera.nv12")),
        };
        if let Some((w, h)) =
            arg(args, "--camera-size").and_then(|v| v.split_once('x').map(|(a, b)| (a.to_string(), b.to_string())))
        {
            s.video.width = w.parse()?;
            s.video.height = h.parse()?;
        }
        if let Some(f) = arg(args, "--camera-fps").and_then(|v| v.parse().ok()) {
            s.video.fps = f;
        }
        if let Some(k) = arg(args, "--camera-kbps").and_then(|v| v.parse::<u32>().ok()) {
            s.video.bitrate_bps = k * 1000;
        }
    }
    if let Some(p) = arg(args, &format!("--{name}-wav")) {
        s.sink = SinkKind::Wav(p.into());
    }
    Ok(Some(s))
}

fn config(args: &[String]) -> anyhow::Result<SessionConfig> {
    let streams: Vec<StreamConfig> = [
        stream_arg(args, StreamKind::SystemAudio, "system", 440.0)?,
        stream_arg(args, StreamKind::Microphone, "mic", 660.0)?,
        stream_arg(args, StreamKind::Camera, "camera", 0.0)?,
    ]
    .into_iter()
    .flatten()
    .collect();
    if streams.is_empty() {
        anyhow::bail!("choose at least one stream: --system / --mic / --camera send|play");
    }
    let mut cfg = SessionConfig::new(streams);
    if let Some(ms) = arg(args, "--target-ms").and_then(|v| v.parse().ok()) {
        cfg.playout.target_ms = ms;
        cfg.playout.prebuffer_ms = ms;
    }
    if let Some(p) = arg(args, "--port").and_then(|v| v.parse().ok()) {
        cfg.port = p;
    }
    cfg.pin = arg(args, "--code");
    if let Some(name) = arg(args, "--name") {
        cfg.name = name;
    }
    cfg.allow_loopback = flag(args, "--loopback");
    Ok(cfg)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let default = |_| "warn,crosswire_core=info".into();
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(default);
    tracing_subscriber::fmt().with_env_filter(filter).init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

    let handle = match args.first().map(String::as_str) {
        Some("devices") => {
            for (title, flow) in [
                ("Outputs (system audio capture / playback)", Flow::Output),
                ("Inputs (microphones)", Flow::Input),
            ] {
                println!("{title}:");
                for d in audio::list_devices(flow)? {
                    println!("  {} {}  [{}]", if d.is_default { "*" } else { " " }, d.name, d.id);
                }
            }
            println!("Cameras:");
            for c in crosswire_core::camera::list_cameras()? {
                println!("    {}  [{}]", c.name, c.id);
            }
            return Ok(());
        }
        Some("listen") => session::start_listen(config(&args)?, tx),
        Some("phone") => session::start_phone(config(&args)?, tx),
        Some("connect") => {
            let addr = arg(&args, "--addr").ok_or_else(|| anyhow::anyhow!("--addr required"))?;
            let pin = arg(&args, "--pin").ok_or_else(|| anyhow::anyhow!("--pin required"))?;
            session::start_connect(config(&args)?, addr, pin, tx)
        }
        _ => {
            eprintln!("usage: cli devices | listen ... | connect ...  (see source header)");
            return Ok(());
        }
    };

    let mut ctrl_c = Box::pin(tokio::signal::ctrl_c());
    let auto_stop = arg(&args, "--seconds").and_then(|v| v.parse::<u64>().ok());
    let mut auto = Box::pin(async move {
        match auto_stop {
            Some(s) => tokio::time::sleep(std::time::Duration::from_secs(s)).await,
            None => std::future::pending().await,
        }
    });
    let mut auto_fired = false;
    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Some(SessionEvent::Stats(s)) if s.kind == StreamKind::Camera => println!(
                    "[{:?} {:?}] {}x{}  {:>4.1} fps  {:>7.1} kbps  frames {}  lost {}  delay {:.0} ms  whole delay {:.0} ms",
                    s.kind, s.role, s.width, s.height, s.fps, s.kbps, s.packets, s.lost, s.buffer_ms, s.delay_ms.unwrap_or(0.0)),
                Some(SessionEvent::Stats(s)) => println!(
                    "[{:?} {:?}] level {:>4.0}%  {:>6.1} kbps  pkts {}  lost {}  buffer {:>5.1} ms  under/over {}/{}  whole delay {:.0} ms",
                    s.kind, s.role, s.level * 100.0, s.kbps, s.packets, s.lost, s.buffer_ms, s.underruns, s.overruns, s.delay_ms.unwrap_or(0.0)),
                Some(SessionEvent::Preview { .. }) => {}
                Some(SessionEvent::Photo { jpeg }) => println!("PHOTO: {} bytes", jpeg.len()),
                Some(SessionEvent::PhoneListening { port, code, addrs, url, .. }) => {
                    println!("Waiting for the phone on port {port}, addresses {addrs:?}
    CODE: {code}
    URL: {url}");
                }
                Some(SessionEvent::Listening { port, pin, addrs }) => {
                    println!("Listening on port {port}, addresses {addrs:?}\n    PIN: {pin}");
                }
                Some(ev @ SessionEvent::Stopped { .. }) => { println!("{ev:?}"); break; }
                Some(ev) => println!("{ev:?}"),
                None => break,
            },
            _ = &mut ctrl_c => { println!("stopping..."); handle.stop(); }
            _ = &mut auto, if !auto_fired => {
                auto_fired = true;
                println!("time is up, stopping...");
                handle.stop();
            }
        }
    }
    handle.join().await;
    Ok(())
}
