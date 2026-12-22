//! End-to-end tests on one machine: pairing + WebRTC + Opus + playout, with a synthetic
//! tone as the source and a WAV file as the sink, so nothing is audible and no hardware
//! is needed.

use std::time::Duration;

use crosswire_core::audio::read_wav_f32;
use crosswire_core::session::{
    start_connect, start_listen, SessionConfig, SessionEvent, SinkKind, SourceKind, StreamConfig, VideoSettings,
};
use crosswire_core::wire::{Role, StreamKind};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::timeout;

async fn wait_for<F: FnMut(&SessionEvent) -> bool>(
    rx: &mut UnboundedReceiver<SessionEvent>,
    secs: u64,
    mut pred: F,
) -> Option<SessionEvent> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        match timeout(left, rx.recv()).await {
            Ok(Some(ev)) => {
                if pred(&ev) {
                    return Some(ev);
                }
            }
            _ => return None,
        }
    }
}

/// Goertzel magnitude of `freq` in a mono signal.
fn goertzel(samples: &[f32], freq: f64, rate: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI * freq / rate;
    let coeff = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    for &x in samples {
        let s0 = x as f64 + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    (s1 * s1 + s2 * s2 - coeff * s1 * s2).sqrt() / samples.len() as f64 * 2.0
}

/// Tone strength measured in 100 ms windows (median). The player nudges its playback speed by a sample
/// now and then to follow the sender's clock; that is inaudible but breaks the phase over a long
/// stretch, so one long Goertzel run would under-report a perfectly good tone.
fn tone_strength(samples: &[f32], freq: f64, rate: f64) -> f64 {
    let win = (rate / 10.0) as usize;
    let mut mags: Vec<f64> = samples.chunks_exact(win).map(|w| goertzel(w, freq, rate)).collect();
    assert!(!mags.is_empty(), "recording too short to measure");
    mags.sort_by(|a, b| a.partial_cmp(b).unwrap());
    mags[mags.len() / 2]
}

/// Run a test that measures sound or video in real time up to three times. Hosted runners sometimes stop the whole
/// machine for a few dozen milliseconds, which leaves a true gap in the recording. The limits stay strict: a fault that
/// is always there fails all three runs.
async fn up_to_three_times<F, T>(run: F)
where
    F: Fn() -> T,
    T: std::future::Future<Output = ()> + Send + 'static,
{
    for attempt in 1..=3 {
        match tokio::spawn(run()).await {
            Ok(()) => return,
            Err(e) if attempt == 3 || !e.is_panic() => std::panic::resume_unwind(e.into_panic()),
            Err(_) => eprintln!("run {attempt} failed; trying again"),
        }
    }
}

fn base_cfg(streams: Vec<StreamConfig>) -> SessionConfig {
    let mut c = SessionConfig::new(streams);
    c.port = 0;
    c.allow_loopback = true;
    c
}

fn tone_stream(kind: StreamKind, freq_hz: f64) -> StreamConfig {
    let mut s = StreamConfig::new(kind, Role::Send);
    s.source = SourceKind::Tone {
        freq_hz,
        amplitude: 0.5,
    };
    s
}

fn wav_stream(kind: StreamKind, path: &std::path::Path) -> StreamConfig {
    let mut s = StreamConfig::new(kind, Role::Play);
    s.sink = SinkKind::Wav(path.to_path_buf());
    s
}

/// Left channel of a recording, starting half a second after the sound actually begins (how long
/// connecting takes varies with machine load, so a fixed skip is not reliable).
fn left_after_startup(path: &std::path::Path) -> Vec<f32> {
    let pcm = read_wav_f32(path).unwrap();
    let left: Vec<f32> = pcm.as_chunks::<2>().0.iter().map(|f| f[0]).collect();
    let onset = left.iter().position(|s| s.abs() > 0.05).unwrap_or(left.len());
    let start = onset + 24_000;
    assert!(
        left.len() > start + 48_000,
        "recording too short: {} frames, sound starts at {onset}",
        left.len()
    );
    left[start..].to_vec()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tone_travels_from_sender_to_player() {
    up_to_three_times(check_tone).await;
}

async fn check_tone() {
    let dir = std::env::temp_dir().join("crosswire-e2e");
    std::fs::create_dir_all(&dir).unwrap();
    let wav = dir.join("received.wav");
    let _ = std::fs::remove_file(&wav);

    // Player listens and records to a WAV.
    let play_cfg = base_cfg(vec![wav_stream(StreamKind::SystemAudio, &wav)]);
    let (ptx, mut prx) = tokio::sync::mpsc::unbounded_channel();
    let player = start_listen(play_cfg, ptx);
    let Some(SessionEvent::Listening { port, pin, .. }) =
        wait_for(&mut prx, 5, |e| matches!(e, SessionEvent::Listening { .. })).await
    else {
        panic!("listener never started");
    };

    // Sender connects with a 1 kHz tone.
    let send_cfg = base_cfg(vec![tone_stream(StreamKind::SystemAudio, 1000.0)]);
    let (stx, mut srx) = tokio::sync::mpsc::unbounded_channel();
    let sender = start_connect(send_cfg, format!("127.0.0.1:{port}"), pin, stx);

    assert!(
        wait_for(&mut srx, 10, |e| matches!(e, SessionEvent::Streaming { .. }))
            .await
            .is_some(),
        "sender never reached Streaming"
    );
    assert!(
        wait_for(&mut prx, 10, |e| matches!(e, SessionEvent::Streaming { .. }))
            .await
            .is_some(),
        "player never reached Streaming"
    );

    // Let it stream for a few seconds, remember the last player stats.
    let mut last_stats = None;
    let end = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < end {
        if let Ok(Some(SessionEvent::Stats(s))) = timeout(Duration::from_millis(600), prx.recv()).await {
            last_stats = Some(s);
        }
    }
    let stats = last_stats.expect("no player stats");
    println!("player stats: {stats:?}");
    assert!(stats.packets > 200, "too few packets: {}", stats.packets);
    assert!(stats.lost <= 2, "lost {} packets on loopback", stats.lost);
    assert!(stats.kbps > 5.0 && stats.kbps < 200.0, "odd bitrate {}", stats.kbps);

    // Stop from the sender; the player must notice and stop too.
    sender.stop();
    assert!(
        wait_for(&mut prx, 5, |e| matches!(e, SessionEvent::Stopped { .. }))
            .await
            .is_some(),
        "player did not stop after the sender left"
    );
    assert!(
        wait_for(&mut srx, 5, |e| matches!(e, SessionEvent::Stopped { .. }))
            .await
            .is_some(),
        "sender did not stop"
    );
    player.join().await;
    sender.join().await;

    // Analyse the recording: skip 1 s of start-up, expect a clean 1 kHz tone.
    let left = left_after_startup(&wav);
    let tone = tone_strength(&left, 1000.0, 48_000.0);
    let off = tone_strength(&left, 1500.0, 48_000.0);
    println!("1 kHz magnitude {tone:.3}, 1.5 kHz magnitude {off:.4}");
    assert!(tone > 0.4, "tone missing (magnitude {tone})");
    assert!(off < 0.02, "unexpected energy at 1.5 kHz ({off})");

    // Count dropouts: stretches of near-silence longer than 5 ms inside the tone.
    let mut run = 0usize;
    let mut longest = 0usize;
    for s in &left {
        if s.abs() < 0.001 {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    // A pure sine crosses zero briefly; > 240 samples (5 ms) of silence means a dropout.
    assert!(longest < 240, "dropout of {longest} samples inside the tone");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_pin_is_rejected_and_limited() {
    let play_cfg = base_cfg(vec![wav_stream(
        StreamKind::SystemAudio,
        &std::env::temp_dir().join("crosswire-wrongpin.wav"),
    )]);
    let (ptx, mut prx) = tokio::sync::mpsc::unbounded_channel();
    let player = start_listen(play_cfg, ptx);
    let Some(SessionEvent::Listening { port, pin, .. }) =
        wait_for(&mut prx, 5, |e| matches!(e, SessionEvent::Listening { .. })).await
    else {
        panic!("listener never started");
    };
    let wrong = if pin == "000000" {
        "000001".to_string()
    } else {
        "000000".to_string()
    };

    for attempt in 1..=5 {
        let cfg = base_cfg(vec![tone_stream(StreamKind::SystemAudio, 440.0)]);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let h = start_connect(cfg, format!("127.0.0.1:{port}"), wrong.clone(), tx);
        let err = wait_for(&mut rx, 15, |e| matches!(e, SessionEvent::Error { .. })).await;
        match err {
            Some(SessionEvent::Error { message }) => {
                assert!(message.to_lowercase().contains("pin"), "attempt {attempt}: {message}")
            }
            other => panic!("attempt {attempt}: expected an error, got {other:?}"),
        }
        h.join().await;
    }
    // After 5 failures the listener gives up (new PIN needed).
    assert!(
        wait_for(
            &mut prx,
            10,
            |e| matches!(e, SessionEvent::Error { message } if message.contains("Too many"))
        )
        .await
        .is_some(),
        "listener did not lock out after repeated wrong PINs"
    );
    player.join().await;
}

/// System audio flows connector -> listener while the microphone flows listener -> connector,
/// on one pairing and one WebRTC connection. Each recording must contain only its own tone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn headphones_and_microphone_run_simultaneously() {
    up_to_three_times(check_headphones_and_microphone).await;
}

async fn check_headphones_and_microphone() {
    let dir = std::env::temp_dir().join("crosswire-e2e-multi");
    std::fs::create_dir_all(&dir).unwrap();
    let sys_wav = dir.join("system.wav");
    let mic_wav = dir.join("mic.wav");
    let _ = std::fs::remove_file(&sys_wav);
    let _ = std::fs::remove_file(&mic_wav);

    // "Host": listens, plays system audio, sends the microphone (2 kHz).
    let host_cfg = base_cfg(vec![
        wav_stream(StreamKind::SystemAudio, &sys_wav),
        tone_stream(StreamKind::Microphone, 2000.0),
    ]);
    let (htx, mut hrx) = tokio::sync::mpsc::unbounded_channel();
    let host = start_listen(host_cfg, htx);
    let Some(SessionEvent::Listening { port, pin, .. }) =
        wait_for(&mut hrx, 5, |e| matches!(e, SessionEvent::Listening { .. })).await
    else {
        panic!("listener never started");
    };

    // "VM": connects, sends system audio (1 kHz), plays the microphone.
    let vm_cfg = base_cfg(vec![
        tone_stream(StreamKind::SystemAudio, 1000.0),
        wav_stream(StreamKind::Microphone, &mic_wav),
    ]);
    let (vtx, mut vrx) = tokio::sync::mpsc::unbounded_channel();
    let vm = start_connect(vm_cfg, format!("127.0.0.1:{port}"), pin, vtx);

    assert!(wait_for(&mut vrx, 10, |e| matches!(e, SessionEvent::Streaming { .. }))
        .await
        .is_some());
    assert!(wait_for(&mut hrx, 10, |e| matches!(e, SessionEvent::Streaming { .. }))
        .await
        .is_some());

    // Collect the latest stats per stream on the host side.
    let mut sys_stats = None;
    let mut mic_stats = None;
    let end = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < end {
        if let Ok(Some(SessionEvent::Stats(s))) = timeout(Duration::from_millis(600), hrx.recv()).await {
            match s.kind {
                StreamKind::SystemAudio => sys_stats = Some(s),
                StreamKind::Microphone => mic_stats = Some(s),
                StreamKind::Camera => {}
            }
        }
    }
    let sys_stats = sys_stats.expect("no system-audio stats");
    let mic_stats = mic_stats.expect("no microphone stats");
    println!("host system stats: {sys_stats:?}\nhost mic stats: {mic_stats:?}");
    assert_eq!(sys_stats.role, Role::Play);
    assert_eq!(mic_stats.role, Role::Send);
    assert!(sys_stats.packets > 200, "system packets {}", sys_stats.packets);
    assert!(mic_stats.packets > 200, "mic packets {}", mic_stats.packets);

    vm.stop();
    assert!(wait_for(&mut hrx, 5, |e| matches!(e, SessionEvent::Stopped { .. }))
        .await
        .is_some());
    host.join().await;
    vm.join().await;

    let sys = left_after_startup(&sys_wav);
    let mic = left_after_startup(&mic_wav);
    let (s1, s2) = (
        tone_strength(&sys, 1000.0, 48_000.0),
        tone_strength(&sys, 2000.0, 48_000.0),
    );
    let (m1, m2) = (
        tone_strength(&mic, 1000.0, 48_000.0),
        tone_strength(&mic, 2000.0, 48_000.0),
    );
    println!("system: 1k={s1:.3} 2k={s2:.4}   mic: 1k={m1:.4} 2k={m2:.3}");
    assert!(s1 > 0.4 && s2 < 0.02, "system stream wrong: 1k={s1} 2k={s2}");
    // The microphone goes through the Voice profile, so allow a little more tolerance.
    assert!(m2 > 0.3 && m1 < 0.03, "mic stream wrong: 1k={m1} 2k={m2}");
}

/// Two sides that both only send (nothing to play) must be told so instead of hanging.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mismatched_roles_give_a_clear_error() {
    let a = base_cfg(vec![tone_stream(StreamKind::SystemAudio, 440.0)]);
    let (atx, mut arx) = tokio::sync::mpsc::unbounded_channel();
    let listener = start_listen(a, atx);
    let Some(SessionEvent::Listening { port, pin, .. }) =
        wait_for(&mut arx, 5, |e| matches!(e, SessionEvent::Listening { .. })).await
    else {
        panic!("listener never started");
    };
    let b = base_cfg(vec![tone_stream(StreamKind::SystemAudio, 880.0)]);
    let (btx, mut brx) = tokio::sync::mpsc::unbounded_channel();
    let connector = start_connect(b, format!("127.0.0.1:{port}"), pin, btx);
    match wait_for(&mut brx, 10, |e| matches!(e, SessionEvent::Error { .. })).await {
        Some(SessionEvent::Error { message }) => assert!(message.contains("Nothing to stream"), "{message}"),
        other => panic!("expected an error, got {other:?}"),
    }
    connector.join().await;
    listener.stop();
    listener.join().await;
}

/// Video (H.264 over WebRTC) alongside audio in the other direction, on one connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn camera_video_and_microphone_audio_share_a_session() {
    up_to_three_times(check_video_and_microphone).await;
}

async fn check_video_and_microphone() {
    use crosswire_core::video::{read_frame_file, TEST_U, TEST_V};

    let dir = std::env::temp_dir().join("crosswire-e2e-video");
    std::fs::create_dir_all(&dir).unwrap();
    let frame_file = dir.join("frame.nv12");
    let mic_wav = dir.join("mic.wav");
    let _ = std::fs::remove_file(&frame_file);
    let _ = std::fs::remove_file(&mic_wav);

    // Listener ("host PC"): shows the camera, sends a 2 kHz "microphone".
    let mut cam_play = StreamConfig::new(StreamKind::Camera, Role::Play);
    cam_play.sink = SinkKind::VideoFile(frame_file.clone());
    let (htx, mut hrx) = tokio::sync::mpsc::unbounded_channel();
    let host = start_listen(
        base_cfg(vec![cam_play, tone_stream(StreamKind::Microphone, 2000.0)]),
        htx,
    );
    let Some(SessionEvent::Listening { port, pin, .. }) =
        wait_for(&mut hrx, 5, |e| matches!(e, SessionEvent::Listening { .. })).await
    else {
        panic!("listener never started");
    };

    // Connector ("camera PC"): sends the test picture, plays the microphone.
    let mut cam_send = StreamConfig::new(StreamKind::Camera, Role::Send);
    cam_send.source = SourceKind::TestPattern;
    cam_send.video = VideoSettings {
        width: 640,
        height: 360,
        fps: 30,
        bitrate_bps: 1_500_000,
    };
    let (ctx, mut crx) = tokio::sync::mpsc::unbounded_channel();
    let cam_pc = start_connect(
        base_cfg(vec![cam_send, wav_stream(StreamKind::Microphone, &mic_wav)]),
        format!("127.0.0.1:{port}"),
        pin,
        ctx,
    );
    assert!(wait_for(&mut crx, 15, |e| matches!(e, SessionEvent::Streaming { .. }))
        .await
        .is_some());
    assert!(wait_for(&mut hrx, 15, |e| matches!(e, SessionEvent::Streaming { .. }))
        .await
        .is_some());

    let (mut video, mut audio) = (None, None);
    let end = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < end {
        if let Ok(Some(SessionEvent::Stats(s))) = timeout(Duration::from_millis(600), hrx.recv()).await {
            match s.kind {
                StreamKind::Camera => video = Some(s),
                StreamKind::Microphone => audio = Some(s),
                _ => {}
            }
        }
    }
    let video = video.expect("no video stats");
    let audio = audio.expect("no mic stats");
    println!(
        "video: {video:?}
audio: {audio:?}"
    );
    assert_eq!(video.role, Role::Play);
    assert_eq!((video.width, video.height), (640, 360));
    assert!(video.fps > 20.0 && video.fps < 40.0, "fps {}", video.fps);
    assert!(video.packets > 60, "only {} frames decoded", video.packets);
    assert!(audio.packets > 200, "mic packets {}", audio.packets);

    cam_pc.stop();
    assert!(wait_for(&mut hrx, 5, |e| matches!(e, SessionEvent::Stopped { .. }))
        .await
        .is_some());
    host.join().await;
    cam_pc.join().await;

    // The decoded picture must still be the test pattern: right size, right chroma planes, luma ramp.
    let (w, h, nv12) = read_frame_file(&frame_file).unwrap();
    assert_eq!((w, h), (640, 360));
    let (w, h) = (w as usize, h as usize);
    let (mut u, mut v) = (0f64, 0f64);
    for i in 0..w * h / 4 {
        u += nv12[w * h + i * 2] as f64;
        v += nv12[w * h + i * 2 + 1] as f64;
    }
    let n = (w * h / 4) as f64;
    assert!((u / n - TEST_U as f64).abs() < 6.0, "U plane off: {}", u / n);
    assert!((v / n - TEST_V as f64).abs() < 6.0, "V plane off: {}", v / n);
    let row = &nv12[(h / 2) * w..(h / 2) * w + w];
    let (left, right) = (
        row[10..60].iter().map(|&x| x as f64).sum::<f64>() / 50.0,
        row[w - 80..w - 30].iter().map(|&x| x as f64).sum::<f64>() / 50.0,
    );
    assert!(
        right > left + 60.0 || row.iter().any(|&x| x > 200),
        "luma ramp lost: left {left}, right {right}"
    );

    // Microphone audio arrived separately and cleanly.
    let mic = left_after_startup(&mic_wav);
    assert!(tone_strength(&mic, 2000.0, 48_000.0) > 0.3, "mic tone missing");
}

/// A free TCP port (best effort: another process could grab it before we do).
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// The sender vanishes without saying goodbye (crash, network cut). The player must keep its PIN open
/// and accept the sender again, and the sound must flow again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn listener_waits_again_after_the_connection_drops() {
    let wav = std::env::temp_dir().join("crosswire-relisten.wav");
    let _ = std::fs::remove_file(&wav);
    let (ptx, mut prx) = tokio::sync::mpsc::unbounded_channel();
    let player = start_listen(base_cfg(vec![wav_stream(StreamKind::SystemAudio, &wav)]), ptx);
    let Some(SessionEvent::Listening { port, pin, .. }) =
        wait_for(&mut prx, 5, |e| matches!(e, SessionEvent::Listening { .. })).await
    else {
        panic!("listener never started");
    };

    let (stx, mut srx) = tokio::sync::mpsc::unbounded_channel();
    let sender = start_connect(
        base_cfg(vec![tone_stream(StreamKind::SystemAudio, 1000.0)]),
        format!("127.0.0.1:{port}"),
        pin.clone(),
        stx,
    );
    assert!(wait_for(&mut srx, 10, |e| matches!(e, SessionEvent::Streaming { .. }))
        .await
        .is_some());
    assert!(wait_for(&mut prx, 10, |e| matches!(e, SessionEvent::Streaming { .. }))
        .await
        .is_some());

    sender.abort(); // no Bye
    drop(srx);
    let again = wait_for(&mut prx, 15, |e| matches!(e, SessionEvent::Listening { .. })).await;
    let Some(SessionEvent::Listening {
        pin: pin2, port: port2, ..
    }) = again
    else {
        panic!("player did not go back to listening after the sender vanished");
    };
    assert_eq!(
        (pin2.as_str(), port2),
        (pin.as_str(), port),
        "same PIN and port expected"
    );

    let (stx2, mut srx2) = tokio::sync::mpsc::unbounded_channel();
    let sender2 = start_connect(
        base_cfg(vec![tone_stream(StreamKind::SystemAudio, 1000.0)]),
        format!("127.0.0.1:{port}"),
        pin,
        stx2,
    );
    assert!(
        wait_for(&mut srx2, 10, |e| matches!(e, SessionEvent::Streaming { .. }))
            .await
            .is_some(),
        "second sender never streamed"
    );
    assert!(
        wait_for(&mut prx, 10, |e| matches!(e, SessionEvent::Streaming { .. }))
            .await
            .is_some(),
        "player never streamed again"
    );

    // A deliberate stop from the sender still ends the player's session (no endless waiting).
    sender2.stop();
    assert!(
        wait_for(&mut prx, 8, |e| matches!(e, SessionEvent::Stopped { .. }))
            .await
            .is_some(),
        "player kept waiting after a goodbye"
    );
    player.join().await;
    sender2.join().await;
}

/// The player disappears and a new one starts with the same PIN: the sender must find it by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sender_redials_after_the_connection_drops() {
    let wav = std::env::temp_dir().join("crosswire-redial.wav");
    let _ = std::fs::remove_file(&wav);
    let port = free_port();
    let mut play_cfg = base_cfg(vec![wav_stream(StreamKind::SystemAudio, &wav)]);
    play_cfg.port = port;
    play_cfg.pin = Some("424242".into());

    let (ptx, mut prx) = tokio::sync::mpsc::unbounded_channel();
    let player = start_listen(play_cfg.clone(), ptx);
    assert!(wait_for(&mut prx, 5, |e| matches!(e, SessionEvent::Listening { .. }))
        .await
        .is_some());

    let (stx, mut srx) = tokio::sync::mpsc::unbounded_channel();
    let sender = start_connect(
        base_cfg(vec![tone_stream(StreamKind::SystemAudio, 1000.0)]),
        format!("127.0.0.1:{port}"),
        "424242".into(),
        stx,
    );
    assert!(wait_for(&mut srx, 10, |e| matches!(e, SessionEvent::Streaming { .. }))
        .await
        .is_some());

    player.abort();
    assert!(
        wait_for(&mut prx, 10, |e| matches!(e, SessionEvent::Stopped { .. }))
            .await
            .is_some(),
        "crashed player never finished"
    );
    assert!(
        wait_for(&mut srx, 15, |e| matches!(e, SessionEvent::Reconnecting { .. }))
            .await
            .is_some(),
        "sender did not start redialling"
    );

    // The player comes back (new process, same PIN).
    let (ptx2, mut prx2) = tokio::sync::mpsc::unbounded_channel();
    let player2 = start_listen(play_cfg, ptx2);
    let Some(SessionEvent::Listening { port: port2, .. }) =
        wait_for(&mut prx2, 5, |e| matches!(e, SessionEvent::Listening { .. })).await
    else {
        panic!("second player never listened");
    };
    assert_eq!(port2, port, "second player should get the same port");
    assert!(
        wait_for(&mut srx, 20, |e| matches!(e, SessionEvent::Streaming { .. }))
            .await
            .is_some(),
        "sender never reconnected"
    );
    assert!(wait_for(&mut prx2, 10, |e| matches!(e, SessionEvent::Streaming { .. }))
        .await
        .is_some());

    sender.stop();
    assert!(wait_for(&mut srx, 5, |e| matches!(e, SessionEvent::Stopped { .. }))
        .await
        .is_some());
    sender.join().await;
    player2.join().await;
}

/// Half-open connections (a phone that lost Wi-Fi mid-handshake, a port scanner) must not keep the
/// real peer waiting, neither before nor between sessions.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stalled_connections_do_not_block_pairing() {
    let wav = std::env::temp_dir().join("crosswire-stalled.wav");
    let _ = std::fs::remove_file(&wav);
    let port = free_port();
    let mut play_cfg = base_cfg(vec![wav_stream(StreamKind::SystemAudio, &wav)]);
    play_cfg.port = port;
    play_cfg.pin = Some("515151".into());
    let (ptx, mut prx) = tokio::sync::mpsc::unbounded_channel();
    let player = start_listen(play_cfg, ptx);
    assert!(wait_for(&mut prx, 5, |e| matches!(e, SessionEvent::Listening { .. }))
        .await
        .is_some());

    // Three connections that never say anything.
    let _stalled: Vec<_> = connect_silently(port, 3).await;

    let (stx, mut srx) = tokio::sync::mpsc::unbounded_channel();
    let sender = start_connect(
        base_cfg(vec![tone_stream(StreamKind::SystemAudio, 1000.0)]),
        format!("127.0.0.1:{port}"),
        "515151".into(),
        stx,
    );
    assert!(
        wait_for(&mut srx, 8, |e| matches!(e, SessionEvent::Streaming { .. }))
            .await
            .is_some(),
        "pairing was blocked by silent connections"
    );
    assert!(wait_for(&mut prx, 8, |e| matches!(e, SessionEvent::Streaming { .. }))
        .await
        .is_some());

    sender.stop();
    wait_for(&mut prx, 8, |e| matches!(e, SessionEvent::Stopped { .. })).await;
    player.join().await;
    sender.join().await;
}

async fn connect_silently(port: u16, n: usize) -> Vec<tokio::net::TcpStream> {
    let mut v = Vec::new();
    for _ in 0..n {
        v.push(tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap());
    }
    v
}

/// Muting a sent stream mid-session turns it into silence at the other end (and unmuting brings it back).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn muting_a_stream_silences_it_at_the_other_end() {
    let wav = std::env::temp_dir().join("crosswire-mute.wav");
    let _ = std::fs::remove_file(&wav);
    let (ptx, mut prx) = tokio::sync::mpsc::unbounded_channel();
    let player = start_listen(base_cfg(vec![wav_stream(StreamKind::Microphone, &wav)]), ptx);
    let Some(SessionEvent::Listening { port, pin, .. }) =
        wait_for(&mut prx, 5, |e| matches!(e, SessionEvent::Listening { .. })).await
    else {
        panic!("listener never started");
    };
    let (stx, mut srx) = tokio::sync::mpsc::unbounded_channel();
    let sender = start_connect(
        base_cfg(vec![tone_stream(StreamKind::Microphone, 1000.0)]),
        format!("127.0.0.1:{port}"),
        pin,
        stx,
    );
    assert!(wait_for(&mut srx, 10, |e| matches!(e, SessionEvent::Streaming { .. }))
        .await
        .is_some());

    tokio::time::sleep(Duration::from_millis(1500)).await;
    sender.set_muted(StreamKind::Microphone, true);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    sender.stop();
    wait_for(&mut prx, 8, |e| matches!(e, SessionEvent::Stopped { .. })).await;
    player.join().await;
    sender.join().await;

    let left = left_after_startup(&wav);
    let rate = 48_000.0;
    let audible = tone_strength(&left[..24_000.min(left.len())], 1000.0, rate);
    // The last half second before the stop was recorded while muted.
    let tail_start = left.len().saturating_sub(36_000);
    let tail = &left[tail_start..left.len() - 12_000];
    let muted_peak = tail.iter().fold(0f32, |m, s| m.max(s.abs()));
    assert!(audible > 0.1, "tone missing before mute ({audible})");
    assert!(muted_peak < 0.01, "still audible after mute (peak {muted_peak})");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pairing_code_test_sound_and_update_from_the_peer() {
    let dir = std::env::temp_dir().join("crosswire-e2e-extras");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let wav = dir.join("received.wav");
    // A pretend installer, a few pieces long.
    let installer = dir.join("Crosswire-setup.exe");
    let payload: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
    std::fs::write(&installer, &payload).unwrap();

    // Player: an older version that plays the sound.
    let mut play_cfg = base_cfg(vec![wav_stream(StreamKind::SystemAudio, &wav)]);
    play_cfg.app_version = Some("0.5.0".into());
    play_cfg.device_id = Some("aaaaaaaaaaaaaaaa".into());
    play_cfg.update_dir = dir.join("received");
    let (ptx, mut prx) = tokio::sync::mpsc::unbounded_channel();
    let player = start_listen(play_cfg, ptx);
    let Some(SessionEvent::Listening { port, pin, .. }) =
        wait_for(&mut prx, 5, |e| matches!(e, SessionEvent::Listening { .. })).await
    else {
        panic!("listener never started");
    };

    // Sender: a newer version that can hand over its installer; sends a quiet low tone.
    let mut tone = tone_stream(StreamKind::SystemAudio, 300.0);
    tone.source = SourceKind::Tone {
        freq_hz: 300.0,
        amplitude: 0.2,
    };
    let mut send_cfg = base_cfg(vec![tone]);
    send_cfg.app_version = Some("0.6.0".into());
    send_cfg.device_id = Some("bbbbbbbbbbbbbbbb".into());
    send_cfg.update_file = Some(installer.clone());
    let (stx, mut srx) = tokio::sync::mpsc::unbounded_channel();
    let sender = start_connect(send_cfg, format!("127.0.0.1:{port}"), pin, stx);

    let Some(SessionEvent::Negotiating {
        pairing_code: send_code,
        peer_id: send_peer,
        update: send_update,
        ..
    }) = wait_for(&mut srx, 10, |e| matches!(e, SessionEvent::Negotiating { .. })).await
    else {
        panic!("sender never paired");
    };
    let Some(SessionEvent::Negotiating {
        pairing_code: play_code,
        peer_id: play_peer,
        update: play_update,
        test_sound,
        ..
    }) = wait_for(&mut prx, 10, |e| matches!(e, SessionEvent::Negotiating { .. })).await
    else {
        panic!("player never paired");
    };
    // Both sides show the same six digits.
    assert!(send_code.as_deref().is_some_and(|c| c.len() == 7), "{send_code:?}");
    assert_eq!(send_code, play_code);
    assert_eq!(play_peer.as_deref(), Some("bbbbbbbbbbbbbbbb"));
    assert_eq!(send_peer.as_deref(), Some("aaaaaaaaaaaaaaaa"));
    // Only the older side is offered an update.
    assert_eq!(play_update.as_deref(), Some("0.6.0"));
    assert_eq!(send_update, None);
    assert!(test_sound);

    assert!(wait_for(&mut prx, 10, |e| matches!(e, SessionEvent::Streaming { .. }))
        .await
        .is_some());
    tokio::time::sleep(Duration::from_millis(1500)).await;

    // The player asks for a test sound: the sender mixes the chime into what it sends.
    player.test_sound();
    // ... and for the installer.
    player.request_update();
    let Some(SessionEvent::UpdateReady { path, version }) =
        wait_for(&mut prx, 15, |e| matches!(e, SessionEvent::UpdateReady { .. })).await
    else {
        panic!("the update never arrived");
    };
    assert_eq!(version, "0.6.0");
    assert!(path.ends_with("Crosswire_0.6.0_x64-setup.exe"), "{path}");
    assert_eq!(std::fs::read(&path).unwrap(), payload);
    tokio::time::sleep(Duration::from_millis(1500)).await;

    sender.stop();
    let _ = wait_for(&mut prx, 5, |e| matches!(e, SessionEvent::Stopped { .. })).await;
    player.join().await;
    sender.join().await;

    // The chime's first note (880 Hz) is in the recording, well above the tone-only level.
    let pcm = read_wav_f32(&wav).unwrap();
    let left: Vec<f32> = pcm.as_chunks::<2>().0.iter().map(|f| f[0]).collect();
    let best = left
        .as_chunks::<4800>()
        .0
        .iter()
        .map(|w| goertzel(w, 880.0, 48_000.0))
        .fold(0.0f64, f64::max);
    println!("strongest 880 Hz window: {best:.3}");
    assert!(best > 0.05, "test chime not heard (880 Hz magnitude {best})");
    let _ = std::fs::remove_dir_all(&dir);
}

/// "Follow the window in front": one PC connected to two at once, the microphone moving from one to the other by
/// muting. Both connections run side by side and each mute only touches its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_pc_follows_two_peers_by_muting() {
    let wavs = [
        std::env::temp_dir().join("crosswire-follow-a.wav"),
        std::env::temp_dir().join("crosswire-follow-b.wav"),
    ];
    let mut players = Vec::new();
    let mut senders = Vec::new();
    let mut player_rx = Vec::new();
    for (i, wav) in wavs.iter().enumerate() {
        let _ = std::fs::remove_file(wav);
        let (ptx, mut prx) = tokio::sync::mpsc::unbounded_channel();
        players.push(start_listen(
            base_cfg(vec![wav_stream(StreamKind::Microphone, wav)]),
            ptx,
        ));
        let Some(SessionEvent::Listening { port, pin, .. }) =
            wait_for(&mut prx, 5, |e| matches!(e, SessionEvent::Listening { .. })).await
        else {
            panic!("listener {i} never started");
        };
        let (stx, mut srx) = tokio::sync::mpsc::unbounded_channel();
        let sender = start_connect(
            base_cfg(vec![tone_stream(StreamKind::Microphone, 1000.0)]),
            format!("127.0.0.1:{port}"),
            pin,
            stx,
        );
        // The second PC is not in front yet.
        sender.set_muted(StreamKind::Microphone, i == 1);
        assert!(wait_for(&mut srx, 10, |e| matches!(e, SessionEvent::Streaming { .. }))
            .await
            .is_some());
        senders.push(sender);
        player_rx.push(prx);
    }

    // Long enough for sound to flow on a slow, busy test machine too.
    tokio::time::sleep(Duration::from_millis(3000)).await;
    // The second PC's window comes to the front.
    senders[0].set_muted(StreamKind::Microphone, true);
    senders[1].set_muted(StreamKind::Microphone, false);
    tokio::time::sleep(Duration::from_millis(3000)).await;
    for s in &senders {
        s.stop();
    }
    for prx in &mut player_rx {
        wait_for(prx, 8, |e| matches!(e, SessionEvent::Stopped { .. })).await;
    }
    for p in players {
        p.join().await;
    }
    for s in senders {
        s.join().await;
    }

    let rate = 48_000.0;
    let first = left_after_startup(&wavs[0]);
    let audible = tone_strength(&first[..24_000.min(first.len())], 1000.0, rate);
    let tail = &first[first.len().saturating_sub(36_000)..first.len() - 12_000];
    let muted_peak = tail.iter().fold(0f32, |m, s| m.max(s.abs()));
    assert!(
        audible > 0.1,
        "first PC did not hear the microphone while in front ({audible})"
    );
    assert!(
        muted_peak < 0.01,
        "first PC still hears it after the switch (peak {muted_peak})"
    );

    // The second recording starts silent; the tone appears after the switch and lasts to the end.
    let second = read_wav_f32(&wavs[1]).unwrap();
    let left: Vec<f32> = second.as_chunks::<2>().0.iter().map(|f| f[0]).collect();
    let onset = left
        .iter()
        .position(|s| s.abs() > 0.05)
        .expect("second PC never heard the microphone");
    assert!(
        onset >= 24_000,
        "second PC heard the microphone before the switch (at {onset})"
    );
    let after = &left[onset + 12_000..left.len().saturating_sub(12_000)];
    assert!(
        tone_strength(after, 1000.0, rate) > 0.1,
        "second PC's tone too weak after the switch"
    );
}

/// Somebody else guessing PINs must not end a session that is running, but must still be locked out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_pins_do_not_end_a_running_session() {
    let wav = std::env::temp_dir().join("crosswire-guessing.wav");
    let mut play_cfg = base_cfg(vec![wav_stream(StreamKind::SystemAudio, &wav)]);
    play_cfg.pin = Some("616161".into());
    let (ptx, mut prx) = tokio::sync::mpsc::unbounded_channel();
    let player = start_listen(play_cfg, ptx);
    let Some(SessionEvent::Listening { port, .. }) =
        wait_for(&mut prx, 5, |e| matches!(e, SessionEvent::Listening { .. })).await
    else {
        panic!("listener never started");
    };
    let addr = format!("127.0.0.1:{port}");
    let dial = |pin: &str| {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let cfg = base_cfg(vec![tone_stream(StreamKind::SystemAudio, 1000.0)]);
        (start_connect(cfg, addr.clone(), pin.into(), tx), rx)
    };
    let (sender, mut srx) = dial("616161");
    assert!(wait_for(&mut srx, 10, |e| matches!(e, SessionEvent::Streaming { .. }))
        .await
        .is_some());

    // All at once: guesses that overlap must not get past the limit either.
    let guesses: Vec<_> = (0..8).map(|_| dial("000000")).collect();
    for (h, mut rx) in guesses {
        assert!(wait_for(&mut rx, 25, |e| matches!(e, SessionEvent::Stopped { .. }))
            .await
            .is_some());
        h.join().await;
    }
    assert!(!sender.is_finished() && !player.is_finished(), "the session was ended");
    // The right PIN is no use any more either.
    let (late, mut lrx) = dial("616161");
    assert!(wait_for(&mut lrx, 25, |e| matches!(e, SessionEvent::Error { .. }))
        .await
        .is_some());
    late.join().await;
    assert!(!sender.is_finished(), "the newcomer replaced the session");

    sender.stop();
    sender.join().await;
    player.join().await;
}

/// Stop works at every moment: before anything happened, and while the other side never answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_is_never_lost() {
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = silent.local_addr().unwrap().to_string();
    for wait_ms in [0, 500] {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let cfg = base_cfg(vec![tone_stream(StreamKind::SystemAudio, 1000.0)]);
        let h = start_connect(cfg, addr.clone(), "123456".into(), tx);
        tokio::time::sleep(Duration::from_millis(wait_ms)).await;
        h.stop();
        assert!(
            wait_for(
                &mut rx,
                2,
                |e| matches!(e, SessionEvent::Stopped { reason } if reason == "stopped")
            )
            .await
            .is_some(),
            "still dialling after a stop at {wait_ms} ms"
        );
        h.join().await;
    }
}

/// The other PC comes back with a new PIN: the sender gives up before it uses up that PC's wrong attempts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn redialling_with_an_old_pin_gives_up() {
    let wav = std::env::temp_dir().join("crosswire-newpin.wav");
    let port = free_port();
    let mut play_cfg = base_cfg(vec![wav_stream(StreamKind::SystemAudio, &wav)]);
    play_cfg.port = port;
    play_cfg.pin = Some("424242".into());
    let (ptx, mut prx) = tokio::sync::mpsc::unbounded_channel();
    let player = start_listen(play_cfg.clone(), ptx);
    assert!(wait_for(&mut prx, 5, |e| matches!(e, SessionEvent::Listening { .. }))
        .await
        .is_some());
    let (stx, mut srx) = tokio::sync::mpsc::unbounded_channel();
    let sender = start_connect(
        base_cfg(vec![tone_stream(StreamKind::SystemAudio, 1000.0)]),
        format!("127.0.0.1:{port}"),
        "424242".into(),
        stx,
    );
    assert!(wait_for(&mut srx, 10, |e| matches!(e, SessionEvent::Streaming { .. }))
        .await
        .is_some());
    player.abort();
    player.join().await;

    play_cfg.pin = Some("535353".into());
    let (ptx2, _prx2) = tokio::sync::mpsc::unbounded_channel();
    let player2 = start_listen(play_cfg, ptx2);
    assert!(
        wait_for(
            &mut srx,
            40,
            |e| matches!(e, SessionEvent::Error { message } if message.contains("no longer accepts this PIN"))
        )
        .await
        .is_some(),
        "the sender kept trying the old PIN"
    );
    sender.join().await;
    assert!(!player2.is_finished(), "the new listener was locked out");
    player2.stop();
    player2.join().await;
}
