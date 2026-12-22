//! Starting, stopping and steering sessions, and passing their events on to the window.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crosswire_core::firewall;
use crosswire_core::session::{
    self, SessionConfig, SessionEvent, SessionHandle, SinkKind, StreamConfig, Tuning, VideoSettings,
};
use crosswire_core::wire::{Role, StreamKind};
use crosswire_core::{phone, photo, update, vcam};
use serde::Deserialize;
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::mpsc::UnboundedSender;

use crate::follow::{apply_mutes, push_follow};
use crate::state::{blocking, AppState};

/// One stream as chosen in the UI: `{ kind: "system_audio"|"microphone", role: "send"|"play", deviceId,
/// quality? }`. Streams the user switched off are simply not sent. `quality` is "1080p" or "720p" (sent webcam)
/// or "standard", "high" or "max" (sent sound: 128, 256 or 510 kbit/s).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamArg {
    pub kind: StreamKind,
    pub role: Role,
    pub device_id: Option<String>,
    #[serde(default)]
    pub quality: Option<String>,
}

/// Bit rate of the sent sound for a quality setting.
pub fn sound_bitrate(quality: Option<&str>) -> Option<i32> {
    match quality {
        Some("high") => Some(256_000),
        Some("max") => Some(510_000),
        _ => None,
    }
}

/// This installation's id (made once, kept in the app's settings folder): lets a saved PC notice when the PC
/// answering under a remembered name is a different computer.
pub fn device_id(app: &AppHandle) -> Option<String> {
    let file = app.path().app_config_dir().ok()?.join("device-id.txt");
    if let Ok(id) = std::fs::read_to_string(&file) {
        let id = id.trim().to_string();
        if update::valid_device_id(&id) {
            return Some(id);
        }
    }
    let id = update::new_device_id();
    let _ = std::fs::create_dir_all(file.parent()?);
    std::fs::write(&file, &id).ok()?;
    Some(id)
}

pub fn build_config(app: &AppHandle, streams: Vec<StreamArg>, tuning: &Arc<Tuning>) -> SessionConfig {
    let mut cfg = SessionConfig::new(
        streams
            .into_iter()
            .map(|a| {
                let mut s = StreamConfig::new(a.kind, a.role);
                s.device_id = a.device_id.filter(|d| !d.is_empty());
                if a.kind == StreamKind::Camera && a.role == Role::Send && a.quality.as_deref() == Some("1080p") {
                    s.video = VideoSettings {
                        width: 1920,
                        height: 1080,
                        fps: 30,
                        bitrate_bps: 8_000_000,
                    };
                }
                if a.kind == StreamKind::SystemAudio && a.role == Role::Send {
                    s.audio_bitrate = sound_bitrate(a.quality.as_deref());
                }
                if a.kind == StreamKind::Camera && a.role == Role::Play {
                    // Also appear as a Windows camera when the virtual camera is installed.
                    s.sink = if vcam::is_installed() {
                        SinkKind::DeviceAndPreview
                    } else {
                        SinkKind::Preview
                    };
                }
                s
            })
            .collect(),
    );
    cfg.tuning = tuning.clone();
    cfg.app_version = Some(app.package_info().version.to_string());
    cfg.device_id = device_id(app);
    // The installer keeps a copy of itself so this PC can hand it to another one.
    cfg.update_file = std::env::current_exe()
        .ok()
        .and_then(|exe| update::installer_copy(&exe));
    cfg
}

/// Preview frames sent to the window that it has not confirmed yet. The webview's event queue is
/// unbounded, so without this a slow window makes the preview fall seconds behind the video.
static PREVIEWS_IN_FLIGHT: AtomicU32 = AtomicU32::new(0);
const MAX_PREVIEWS_IN_FLIGHT: u32 = 2;

/// Counts starts and stops of the main session: a start that was overtaken while it waited notices, and a stopped
/// session's late events do not touch the next one's state.
static MAIN_SESSION: AtomicU32 = AtomicU32::new(0);

/// Pass session events on to the window.
fn forward_events(app: AppHandle) -> UnboundedSender<SessionEvent> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<SessionEvent>();
    PREVIEWS_IN_FLIGHT.store(0, Ordering::Relaxed);
    let me = MAIN_SESSION.load(Ordering::SeqCst);
    tauri::async_runtime::spawn(async move {
        let mut last_preview = Instant::now();
        while let Some(ev) = rx.recv().await {
            let peer = match &ev {
                SessionEvent::Negotiating { peer, .. } | SessionEvent::Streaming { peer } => Some(Some(peer.clone())),
                SessionEvent::Stopped { .. } => Some(None),
                _ => None,
            };
            if let Some(peer) = peer.filter(|_| MAIN_SESSION.load(Ordering::SeqCst) == me) {
                let changed = app.state::<AppState>().follow.lock().unwrap().set_main_peer(peer);
                if changed {
                    push_follow(&app);
                }
            }
            if matches!(ev, SessionEvent::Preview { .. }) {
                let stuck = last_preview.elapsed() > Duration::from_millis(500);
                if PREVIEWS_IN_FLIGHT.load(Ordering::Relaxed) >= MAX_PREVIEWS_IN_FLIGHT && !stuck {
                    continue; // the window is behind: skip this frame, the next one is newer anyway
                }
                if stuck {
                    PREVIEWS_IN_FLIGHT.store(0, Ordering::Relaxed);
                }
                PREVIEWS_IN_FLIGHT.fetch_add(1, Ordering::Relaxed);
                last_preview = Instant::now();
            }
            // A photo from the phone: save it and put it on the clipboard here; the window only hears where it went.
            if let SessionEvent::Photo { jpeg } = ev {
                let app = app.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    let result = handle_photo(&app, &jpeg);
                    let _ = app.emit_to("main", "photo", result);
                });
                continue;
            }
            // Only the main window shows sessions (the mini window gets a summary from it).
            let _ = app.emit_to("main", "session-event", ev);
        }
    });
    tx
}

/// What became of a photo from the phone (sent to the window as a "photo" event).
#[derive(Clone, serde::Serialize)]
struct PhotoResult {
    /// Where it was saved, if it was.
    path: Option<String>,
    /// It is on the clipboard.
    copied: bool,
    error: Option<String>,
}

fn handle_photo(app: &AppHandle, jpeg: &[u8]) -> PhotoResult {
    let mut errors = Vec::new();
    let stamp = photo::local_stamp();
    let path = match app.path().picture_dir() {
        Ok(dir) => match photo::save(jpeg, &dir.join("Crosswire"), &stamp) {
            Ok(p) => Some(p.display().to_string()),
            Err(e) => {
                errors.push(format!("not saved: {e:#}"));
                None
            }
        },
        Err(e) => {
            errors.push(format!("not saved: {e}"));
            None
        }
    };
    let copied = match photo::decode(jpeg).and_then(|img| photo::copy_to_clipboard(&img)) {
        Ok(()) => true,
        Err(e) => {
            errors.push(format!("not copied: {e:#}"));
            false
        }
    };
    PhotoResult {
        path,
        copied,
        error: (!errors.is_empty()).then(|| errors.join("; ")),
    }
}

/// The window finished handling a preview frame.
#[tauri::command]
pub fn preview_ack() {
    let _ = PREVIEWS_IN_FLIGHT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1));
}

/// Stop the main session and every extra connection. Returns the number for [`launch`].
fn stop_existing(state: &AppState) -> u32 {
    let claim = {
        let mut main = state.session.lock().unwrap();
        if let Some(h) = main.take() {
            h.stop();
        }
        MAIN_SESSION.fetch_add(1, Ordering::SeqCst) + 1
    };
    state.follow.lock().unwrap().end_all();
    claim
}

/// End every connection.
pub fn stop_all(state: &AppState) {
    stop_existing(state);
}

/// Start the main session, unless the user pressed Stop (or started another one) since `claim` was handed out: a start
/// can wait for Windows' permission prompt for a long time.
fn launch(
    app: &AppHandle,
    state: &AppState,
    claim: u32,
    start: impl FnOnce(UnboundedSender<SessionEvent>) -> SessionHandle,
) {
    let started = {
        let mut main = state.session.lock().unwrap();
        if MAIN_SESSION.load(Ordering::SeqCst) == claim {
            *main = Some(start(forward_events(app.clone())));
        }
        main.is_some()
    };
    if started {
        apply_mutes(state);
    } else {
        let reason = "stopped".into();
        let _ = app.emit_to("main", "session-event", SessionEvent::Stopped { reason });
    }
}

/// Accept "host" without a port.
pub fn with_port(addr: String) -> String {
    if addr.contains(':') {
        addr
    } else {
        format!("{addr}:{}", session::DEFAULT_PORT)
    }
}

/// Other devices can only reach us if the firewall allows it: make sure it does (one permission prompt
/// the first time) instead of letting the peer time out with no explanation.
async fn ensure_firewall(app: &AppHandle) {
    let result = blocking(|| {
        if firewall::status().ok {
            Ok(())
        } else {
            firewall::repair()
        }
    })
    .await;
    if let Err(e) = result {
        let message = format!(
            "Windows Firewall may block the other device from connecting ({e}). If it can't connect, press Fix firewall."
        );
        let _ = app.emit_to("main", "session-event", SessionEvent::Warning { message });
    }
}

#[tauri::command]
pub async fn start_listen(
    app: AppHandle,
    state: State<'_, AppState>,
    streams: Vec<StreamArg>,
    pin: Option<String>,
) -> Result<(), String> {
    let claim = stop_existing(&state);
    ensure_firewall(&app).await;
    state.mic_test.lock().unwrap().take(); // the session needs the microphone
    let mut cfg = build_config(&app, streams, &state.tuning);
    // A remembered PIN (settings: "keep the same PIN") lets the other PC reconnect without looking.
    cfg.pin = pin.filter(|p| p.len() == 6 && p.chars().all(|c| c.is_ascii_digit()));
    launch(&app, &state, claim, |events| session::start_listen(cfg, events));
    Ok(())
}

/// Wait for the Android phone app: the UI shows a QR code and a pairing code.
#[tauri::command]
pub async fn start_phone(
    app: AppHandle,
    state: State<'_, AppState>,
    streams: Vec<StreamArg>,
    code: Option<String>,
) -> Result<(), String> {
    let claim = stop_existing(&state);
    ensure_firewall(&app).await;
    state.mic_test.lock().unwrap().take(); // the session needs the microphone
    let mut cfg = build_config(&app, streams, &state.tuning);
    // A remembered code lets a phone that paired before reconnect with one tap.
    cfg.pin = code.map(|c| phone::normalize_code(&c)).filter(|c| c.len() == 16);
    launch(&app, &state, claim, |events| session::start_phone(cfg, events));
    Ok(())
}

#[tauri::command]
pub async fn start_connect(
    app: AppHandle,
    state: State<'_, AppState>,
    streams: Vec<StreamArg>,
    addr: String,
    pin: String,
) -> Result<(), String> {
    let claim = stop_existing(&state);
    state.mic_test.lock().unwrap().take(); // the session needs the microphone
    let cfg = build_config(&app, streams, &state.tuning);
    let (addr, pin) = (with_port(addr), pin.trim().to_string());
    launch(&app, &state, claim, |events| {
        session::start_connect(cfg, addr, pin, events)
    });
    Ok(())
}

#[tauri::command]
pub fn stop_session(state: State<'_, AppState>) {
    stop_all(&state);
}

/// Mute/unmute one stream of every connection (sent: silence / camera off; played: silence).
#[tauri::command]
pub fn set_muted(state: State<'_, AppState>, kind: StreamKind, muted: bool) {
    state.follow.lock().unwrap().set_user_muted(kind, muted);
    apply_mutes(&state);
}

/// Use another device for one stream of every connection, without reconnecting.
#[tauri::command]
pub fn set_device(state: State<'_, AppState>, kind: StreamKind, device_id: Option<String>) {
    let device_id = device_id.filter(|d| !d.is_empty());
    let main = state.session.lock().unwrap();
    if let Some(h) = main.as_ref() {
        h.set_device(kind, device_id.clone());
    }
    state.follow.lock().unwrap().set_device(kind, device_id.as_deref());
}

/// Low delay (false) or smooth (true): bigger buffers for fewer dropouts. Applies at once.
#[tauri::command]
pub fn set_latency_mode(state: State<'_, AppState>, smooth: bool) {
    state.tuning.smooth.store(smooth, Ordering::Relaxed);
}

/// Clean-up of the sent microphone. Applies at once, also to a running microphone test.
#[tauri::command]
pub fn set_mic_processing(state: State<'_, AppState>, denoise: bool, auto_level: bool) {
    state.tuning.denoise.store(denoise, Ordering::Relaxed);
    state.tuning.auto_level.store(auto_level, Ordering::Relaxed);
}

/// Volume of a received stream in percent (0 to 200).
#[tauri::command]
pub fn set_volume(state: State<'_, AppState>, kind: StreamKind, percent: u32) {
    state.tuning.set_volume(kind, percent);
}

/// Lip sync: delay the received microphone to match the received webcam. Applies at once.
#[tauri::command]
pub fn set_lip_sync(state: State<'_, AppState>, on: bool) {
    state.tuning.lip_sync.store(on, Ordering::Relaxed);
}

/// Play the test chime on the other side's headphones (or ours, depending on who sends the sound).
#[tauri::command]
pub fn test_sound(state: State<'_, AppState>) {
    if let Some(h) = state.session.lock().unwrap().as_ref() {
        h.test_sound();
    }
}

/// Ask the other PC for its (newer) installer; progress comes as session events.
#[tauri::command]
pub fn request_update(state: State<'_, AppState>) {
    if let Some(h) = state.session.lock().unwrap().as_ref() {
        h.request_update();
    }
}

/// Start an installer received from the other PC, then quit so it can replace this app.
#[tauri::command]
pub async fn run_update(app: AppHandle, state: State<'_, AppState>, path: String) -> Result<(), String> {
    let dir = update::download_dir();
    let file = std::path::PathBuf::from(path);
    blocking(move || update::run_installer(&file, &dir)).await?;
    stop_all(&state);
    let app2 = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(800)).await;
        app2.exit(0);
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_gets_the_usual_port_unless_it_has_one() {
        assert_eq!(with_port("192.168.1.20".into()), "192.168.1.20:47800");
        assert_eq!(with_port("studio-pc:5000".into()), "studio-pc:5000");
    }
}
