#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crosswire_core::audio::{self, DeviceInfo, Flow};
use crosswire_core::camera::{self, CameraInfo};
use crosswire_core::discovery::Discovery;
use crosswire_core::firewall::{self, FirewallStatus};
use crosswire_core::follow;
use crosswire_core::session::{
    self, MicTest, SessionConfig, SessionHandle, SinkKind, StreamConfig, Tuning, VideoSettings,
};
use crosswire_core::wire::{Role, StreamKind};
use serde::Deserialize;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, RunEvent, State, WindowEvent};

#[derive(Default)]
struct AppState {
    session: Mutex<Option<SessionHandle>>,
    discovery: Mutex<Option<Discovery>>,
    /// Closing the window hides it to the tray instead of quitting (set from the UI's settings).
    close_to_tray: AtomicBool,
    tray: Mutex<Option<tauri::tray::TrayIcon>>,
    /// Delay mode, microphone clean-up and volumes: shared with every session (they change live).
    tuning: Arc<Tuning>,
    mic_test: Mutex<Option<MicTest>>,
    mini: Mutex<Mini>,
    /// Lock order: `session` before `follow`.
    follow: Mutex<Follow>,
}

/// "Follow the window in front": more PCs connected next to the main session, and which one gets the
/// microphone and webcam (the one whose VM or remote-desktop window is in front, see `crosswire_core::follow`).
/// The others keep their connection with the microphone silent and the webcam off, so switching is instant.
#[derive(Default)]
struct Follow {
    on: bool,
    /// Received sound plays from every connected PC, not only from the one in front.
    hear_all: bool,
    /// While no connected PC's window is in front, none gets the microphone and webcam (otherwise the last one
    /// keeps them, so a call goes on while you look something up on this PC).
    only_in_front: bool,
    /// The connection in front: 0 is the main session, others are extra connections. `None`: none yet.
    front: Option<u32>,
    /// PC name -> the title of the window the user linked to it (kept in `follow-windows.json`).
    links: HashMap<String, String>,
    /// Waiting for the user to click the window to link to this PC.
    picking: Option<Pick>,
    /// The main session's PC, once it is known.
    main_peer: Option<String>,
    extras: Vec<Extra>,
    next_id: u32,
    /// What the mute buttons say; applies to every connection.
    user_muted: [bool; 3],
}

/// "Pick its window": the next window to come to the front is linked to `peer`.
#[derive(Clone)]
struct Pick {
    peer: String,
    since: Instant,
    /// The window in front when the button was pressed (normally Crosswire's own): not the one meant.
    before: Option<follow::Foreground>,
}

/// A connection made next to the main session.
struct Extra {
    id: u32,
    /// The saved PC's name, shown until the PC tells its own.
    name: String,
    peer: Option<String>,
    state: &'static str,
    handle: SessionHandle,
}

const KINDS: [StreamKind; 3] = [StreamKind::SystemAudio, StreamKind::Microphone, StreamKind::Camera];

fn kind_slot(kind: StreamKind) -> usize {
    match kind {
        StreamKind::SystemAudio => 0,
        StreamKind::Microphone => 1,
        StreamKind::Camera => 2,
    }
}

impl Follow {
    /// Does connection `id` get the microphone and webcam now?
    fn in_front(&self, id: u32) -> bool {
        if !self.on {
            return true;
        }
        match self.front {
            Some(front) => front == id,
            None => !self.only_in_front && id == 0,
        }
    }

    fn muted(&self, id: u32, kind: StreamKind) -> bool {
        self.user_muted[kind_slot(kind)] || (!self.in_front(id) && !(kind == StreamKind::SystemAudio && self.hear_all))
    }
}

/// Apply the mute buttons and, with "Follow the window in front", who is in front, to every connection.
fn apply_mutes(state: &AppState) {
    let main = state.session.lock().unwrap();
    let f = state.follow.lock().unwrap();
    for kind in KINDS {
        if let Some(h) = main.as_ref() {
            h.set_muted(kind, f.muted(0, kind));
        }
        for e in &f.extras {
            e.handle.set_muted(kind, f.muted(e.id, kind));
        }
    }
}

/// One connection as the window shows it in the "follow" strip.
#[derive(Clone, serde::Serialize)]
struct FollowConn {
    /// 0: the main session.
    id: u32,
    name: String,
    /// "connecting", "reconnecting" or "live".
    state: &'static str,
    /// A window is linked to it.
    linked: bool,
    front: bool,
    /// Waiting for the user to click its window.
    picking: bool,
}

#[derive(Clone, serde::Serialize)]
struct FollowState {
    on: bool,
    conns: Vec<FollowConn>,
}

/// Tell the window who is connected and who is in front ("follow-state").
fn push_follow(app: &AppHandle) {
    let state = app.state::<AppState>();
    let f = state.follow.lock().unwrap();
    let conn = |id: u32, name: &str, state: &'static str| FollowConn {
        id,
        name: name.to_string(),
        state,
        linked: f.links.contains_key(name),
        front: f.in_front(id),
        picking: f.picking.as_ref().is_some_and(|p| p.peer == name),
    };
    let mut conns: Vec<FollowConn> = f.main_peer.iter().map(|p| conn(0, p, "live")).collect();
    conns.extend(
        f.extras
            .iter()
            .map(|e| conn(e.id, e.peer.as_deref().unwrap_or(&e.name), e.state)),
    );
    let _ = app.emit_to("main", "follow-state", FollowState { on: f.on, conns });
}

fn links_file(app: &AppHandle) -> Option<std::path::PathBuf> {
    Some(app.path().app_config_dir().ok()?.join("follow-windows.json"))
}

fn load_links(app: &AppHandle) -> HashMap<String, String> {
    links_file(app)
        .and_then(|f| std::fs::read(f).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_links(app: &AppHandle, links: &HashMap<String, String>) {
    if let (Some(file), Ok(json)) = (links_file(app), serde_json::to_vec_pretty(links)) {
        let _ = std::fs::create_dir_all(file.parent().unwrap_or(&file));
        let _ = std::fs::write(file, json);
    }
}

/// How long "Pick its window" waits for a click on another window.
const PICK_TIME: Duration = Duration::from_secs(15);

/// Watch which window is in front (a few times a second, only while "Follow the window in front" is on or a
/// window is being picked) and give the microphone and webcam to the PC it shows.
fn watch_focus(app: AppHandle) {
    let spawned = std::thread::Builder::new().name("follow-focus".into()).spawn(move || {
        let own = std::process::id();
        loop {
            std::thread::sleep(Duration::from_millis(150));
            let state = app.state::<AppState>();
            {
                let f = state.follow.lock().unwrap();
                if f.picking.is_none() && !(f.on && (f.main_peer.is_some() || !f.extras.is_empty())) {
                    continue;
                }
            }
            let Some(win) = follow::foreground() else { continue };
            let mine = win.pid == own;
            let (mut changed, mut moved, mut picked) = (false, false, None);
            {
                let mut f = state.follow.lock().unwrap();
                if let Some(pick) = f.picking.clone() {
                    if pick.since.elapsed() > PICK_TIME {
                        f.picking = None;
                        changed = true;
                    } else if !mine && !win.title.trim().is_empty() && pick.before.as_ref() != Some(&win) {
                        f.links.insert(pick.peer, win.title.trim().to_string());
                        f.picking = None;
                        picked = Some(f.links.clone());
                        changed = true;
                    }
                }
                if f.on {
                    let mut ids = Vec::new();
                    let mut names = Vec::new();
                    if let Some(p) = &f.main_peer {
                        ids.push(0);
                        names.push(p.clone());
                    }
                    for e in &f.extras {
                        if let Some(p) = &e.peer {
                            ids.push(e.id);
                            names.push(p.clone());
                        }
                    }
                    let found = {
                        let candidates: Vec<follow::Candidate> = names
                            .iter()
                            .map(|n| follow::Candidate {
                                peer: n,
                                link: f.links.get(n).map(String::as_str),
                            })
                            .collect();
                        follow::match_window(&win, &candidates).map(|i| ids[i])
                    };
                    // Crosswire's own window and, unless asked otherwise, other programs leave things as they are.
                    let front = match found {
                        Some(id) => Some(id),
                        None if !mine && f.only_in_front => None,
                        None => f.front,
                    };
                    if front != f.front {
                        f.front = front;
                        moved = true;
                        changed = true;
                    }
                }
            }
            if let Some(links) = picked {
                save_links(&app, &links);
            }
            if moved {
                apply_mutes(&state);
            }
            if changed {
                push_follow(&app);
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!("cannot follow the window in front: {e}");
    }
}

/// Events of an extra connection: the strip shows its state, problems go to the activity list ("follow-note").
fn forward_extra(app: AppHandle, id: u32) -> tokio::sync::mpsc::UnboundedSender<session::SessionEvent> {
    use session::SessionEvent as Ev;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Ev>();
    tauri::async_runtime::spawn(async move {
        while let Some(ev) = rx.recv().await {
            let state = app.state::<AppState>();
            let mut note = None;
            let mut gone = false;
            {
                let mut f = state.follow.lock().unwrap();
                let Some(i) = f.extras.iter().position(|e| e.id == id) else {
                    continue;
                };
                let e = &mut f.extras[i];
                let name = e.peer.clone().unwrap_or_else(|| e.name.clone());
                match ev {
                    Ev::Connecting => e.state = "connecting",
                    Ev::Reconnecting { .. } => e.state = "reconnecting",
                    Ev::Negotiating { peer, .. } => e.peer = Some(peer),
                    Ev::Streaming { peer } => {
                        e.peer = Some(peer);
                        e.state = "live";
                    }
                    Ev::Warning { message } => note = Some(("warn", format!("{name}: {message}"))),
                    Ev::Error { message } => note = Some(("error", format!("{name}: {message}"))),
                    Ev::Stopped { .. } => {
                        f.extras.remove(i);
                        if f.front == Some(id) {
                            f.front = None;
                        }
                        gone = true;
                    }
                    _ => continue,
                }
            }
            if gone {
                apply_mutes(&state);
            }
            if let Some((level, message)) = note {
                let _ = app.emit_to(
                    "main",
                    "follow-note",
                    serde_json::json!({ "level": level, "message": message }),
                );
            }
            push_follow(&app);
        }
    });
    tx
}

/// "Follow the window in front" and its two options. Switching it off ends the extra connections.
#[tauri::command]
fn set_follow(app: AppHandle, state: State<'_, AppState>, on: bool, hear_all: bool, only_in_front: bool) {
    let extras = {
        let mut f = state.follow.lock().unwrap();
        f.on = on;
        f.hear_all = hear_all;
        f.only_in_front = only_in_front;
        if !on {
            f.picking = None;
            f.front = None;
        }
        if on {
            Vec::new()
        } else {
            std::mem::take(&mut f.extras)
        }
    };
    for e in extras {
        e.handle.stop();
    }
    apply_mutes(&state);
    push_follow(&app);
}

/// Connect to one more PC next to the main session, with the same set-up. Returns its id in the strip.
#[tauri::command]
async fn add_connection(
    app: AppHandle,
    state: State<'_, AppState>,
    streams: Vec<StreamArg>,
    addr: String,
    pin: String,
    name: String,
) -> Result<u32, String> {
    if state.session.lock().unwrap().is_none() {
        return Err("Connect to the first PC before adding another.".into());
    }
    if !state.follow.lock().unwrap().on {
        return Err("Switch on \"Follow the window in front\" in the settings first.".into());
    }
    let cfg = build_config(&app, streams, &state.tuning);
    let id = {
        // Held while it starts, so its first events find it in the list.
        let mut f = state.follow.lock().unwrap();
        f.next_id += 1;
        let id = f.next_id;
        let handle = session::start_connect(
            cfg,
            with_port(addr),
            pin.trim().to_string(),
            forward_extra(app.clone(), id),
        );
        // Muted before its streams start: it is not in front yet.
        for kind in KINDS {
            handle.set_muted(kind, f.muted(id, kind));
        }
        f.extras.push(Extra {
            id,
            name,
            peer: None,
            state: "connecting",
            handle,
        });
        id
    };
    push_follow(&app);
    Ok(id)
}

/// End one extra connection.
#[tauri::command]
fn stop_connection(app: AppHandle, state: State<'_, AppState>, id: u32) {
    let gone = {
        let mut f = state.follow.lock().unwrap();
        let i = f.extras.iter().position(|e| e.id == id);
        if f.front == Some(id) {
            f.front = None;
        }
        i.map(|i| f.extras.remove(i))
    };
    if let Some(e) = gone {
        e.handle.stop();
    }
    apply_mutes(&state);
    push_follow(&app);
}

/// Link a PC to the next window the user clicks (within 15 seconds), or (`peer` empty) stop waiting.
#[tauri::command]
fn pick_window(app: AppHandle, state: State<'_, AppState>, peer: String) {
    let before = follow::foreground();
    state.follow.lock().unwrap().picking = (!peer.is_empty()).then(|| Pick {
        peer,
        since: Instant::now(),
        before,
    });
    push_follow(&app);
}

/// Forget the window linked to a PC (it is then found by its name in VM and remote-desktop windows again).
#[tauri::command]
fn forget_window(app: AppHandle, state: State<'_, AppState>, peer: String) {
    let links = {
        let mut f = state.follow.lock().unwrap();
        f.links.remove(&peer);
        f.links.clone()
    };
    save_links(&app, &links);
    push_follow(&app);
}

/// The window asks for the strip again (after it loaded).
#[tauri::command]
fn follow_state(app: AppHandle) {
    push_follow(&app);
}

/// The floating mini window shown while streaming (see `ui/mini.html`).
#[derive(Default)]
struct Mini {
    /// A session is live and the user has not switched the mini window off or closed it.
    wanted: bool,
    /// Show it even while the main window is open (otherwise only when that is minimised or in the tray).
    always: bool,
    /// Where the user last put it (physical pixels), kept between runs.
    position: Option<(i32, i32)>,
}

const MINI_LABEL: &str = "mini";
const MINI_SIZE: (f64, f64) = (404.0, 56.0);

/// Started by Windows at sign-in: stay in the tray instead of opening the window.
const BACKGROUND_ARG: &str = "--background";
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
/// The owner's name is part of it so another program that is also called "Crosswire" cannot share (or remove) it.
const RUN_VALUE: &str = "KeyErrorFinn Crosswire";
/// Names this app had before; a start-up entry under one of them is carried over to the current name.
/// `Crosswire` is a name other programs may use as well, so that one is only taken over when it starts this exe.
const OLD_RUN_VALUES: [&str; 2] = ["Patchbay", "Crosswire"];

/// One stream as chosen in the UI: `{ kind: "system_audio"|"microphone", role: "send"|"play", deviceId,
/// quality? }`. Streams the user switched off are simply not sent. `quality` is "1080p" or "720p" (sent webcam)
/// or "standard", "high" or "max" (sent sound: 128, 256 or 510 kbit/s).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StreamArg {
    kind: StreamKind,
    role: Role,
    device_id: Option<String>,
    #[serde(default)]
    quality: Option<String>,
}

/// Bit rate of the sent sound for a quality setting.
fn sound_bitrate(quality: Option<&str>) -> Option<i32> {
    match quality {
        Some("high") => Some(256_000),
        Some("max") => Some(510_000),
        _ => None,
    }
}

/// This installation's id (made once, kept in the app's settings folder): lets a saved PC notice when the PC
/// answering under a remembered name is a different computer.
fn device_id(app: &AppHandle) -> Option<String> {
    let file = app.path().app_config_dir().ok()?.join("device-id.txt");
    if let Ok(id) = std::fs::read_to_string(&file) {
        let id = id.trim().to_string();
        if crosswire_core::update::valid_device_id(&id) {
            return Some(id);
        }
    }
    let id = crosswire_core::update::new_device_id();
    let _ = std::fs::create_dir_all(file.parent()?);
    std::fs::write(&file, &id).ok()?;
    Some(id)
}

fn build_config(app: &AppHandle, streams: Vec<StreamArg>, tuning: &Arc<Tuning>) -> SessionConfig {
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
                    s.sink = if crosswire_core::vcam::is_installed() {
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
        .and_then(|exe| crosswire_core::update::installer_copy(&exe));
    cfg
}

/// Forward session events to the web UI.
/// Preview frames sent to the window that it has not confirmed yet. The webview's event queue is
/// unbounded, so without this a slow window makes the preview fall seconds behind the video.
static PREVIEWS_IN_FLIGHT: AtomicU32 = AtomicU32::new(0);
const MAX_PREVIEWS_IN_FLIGHT: u32 = 2;

/// Counts main sessions, so a stopped one's late events do not touch the next one's state.
static MAIN_SESSION: AtomicU32 = AtomicU32::new(0);

fn forward_events(app: AppHandle) -> tokio::sync::mpsc::UnboundedSender<session::SessionEvent> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<session::SessionEvent>();
    PREVIEWS_IN_FLIGHT.store(0, Ordering::Relaxed);
    let me = MAIN_SESSION.load(Ordering::SeqCst);
    tauri::async_runtime::spawn(async move {
        let mut last_preview = std::time::Instant::now();
        while let Some(ev) = rx.recv().await {
            let peer = match &ev {
                session::SessionEvent::Negotiating { peer, .. } | session::SessionEvent::Streaming { peer } => {
                    Some(Some(peer.clone()))
                }
                session::SessionEvent::Stopped { .. } => Some(None),
                _ => None,
            };
            if let Some(peer) = peer.filter(|_| MAIN_SESSION.load(Ordering::SeqCst) == me) {
                let changed = {
                    let state = app.state::<AppState>();
                    let mut f = state.follow.lock().unwrap();
                    std::mem::replace(&mut f.main_peer, peer.clone()) != peer
                };
                if changed {
                    push_follow(&app);
                }
            }
            if matches!(ev, session::SessionEvent::Preview { .. }) {
                let stuck = last_preview.elapsed() > std::time::Duration::from_millis(500);
                if PREVIEWS_IN_FLIGHT.load(Ordering::Relaxed) >= MAX_PREVIEWS_IN_FLIGHT && !stuck {
                    continue; // the window is behind: skip this frame, the next one is newer anyway
                }
                if stuck {
                    PREVIEWS_IN_FLIGHT.store(0, Ordering::Relaxed);
                }
                PREVIEWS_IN_FLIGHT.fetch_add(1, Ordering::Relaxed);
                last_preview = std::time::Instant::now();
            }
            // A photo from the phone: save it and put it on the clipboard here; the window only hears where it went.
            if let session::SessionEvent::Photo { jpeg } = ev {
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
    let stamp = crosswire_core::photo::local_stamp();
    let path = match app.path().picture_dir() {
        Ok(dir) => match crosswire_core::photo::save(jpeg, &dir.join("Crosswire"), &stamp) {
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
    let copied =
        match crosswire_core::photo::decode(jpeg).and_then(|img| crosswire_core::photo::copy_to_clipboard(&img)) {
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
fn preview_ack() {
    let _ = PREVIEWS_IN_FLIGHT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1));
}

/// Stop the main session and every extra connection.
fn stop_existing(state: &AppState) {
    if let Some(h) = state.session.lock().unwrap().take() {
        h.stop();
    }
    MAIN_SESSION.fetch_add(1, Ordering::SeqCst);
    let mut f = state.follow.lock().unwrap();
    for e in f.extras.drain(..) {
        e.handle.stop();
    }
    f.main_peer = None;
    f.front = None;
    f.picking = None;
    f.user_muted = [false; 3];
}

/// Accept "host" without a port.
fn with_port(addr: String) -> String {
    if addr.contains(':') {
        addr
    } else {
        format!("{addr}:{}", session::DEFAULT_PORT)
    }
}

#[tauri::command]
fn list_devices(flow: Flow) -> Result<Vec<DeviceInfo>, String> {
    audio::list_devices(flow).map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn list_cameras() -> Result<Vec<CameraInfo>, String> {
    camera::list_cameras().map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn virtual_camera_installed() -> bool {
    crosswire_core::vcam::is_installed()
}

#[tauri::command]
async fn firewall_status() -> FirewallStatus {
    tauri::async_runtime::spawn_blocking(firewall::status)
        .await
        .unwrap_or(FirewallStatus {
            ok: true,
            detail: "check failed".into(),
        })
}

/// Add the firewall rule for this app (Windows shows its permission prompt).
#[tauri::command]
async fn fix_firewall() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(firewall::repair)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))
}

/// The folder the installer put VB-Audio's VB-CABLE package in, if it is there (not in a development build).
fn cable_dir(app: &AppHandle) -> Option<std::path::PathBuf> {
    let dir = app.path().resource_dir().ok()?.join("vbcable");
    crosswire_core::cable::is_bundled(&dir).then_some(dir)
}

/// Can the app install VB-CABLE itself?
#[tauri::command]
fn cable_setup_available(app: AppHandle) -> bool {
    cable_dir(&app).is_some()
}

/// Run VB-Audio's setup for VB-CABLE (Windows asks for permission) and return once its window is closed.
#[tauri::command]
async fn install_cable(app: AppHandle) -> Result<(), String> {
    let dir = cable_dir(&app).ok_or("This copy of Crosswire does not include VB-CABLE.")?;
    tauri::async_runtime::spawn_blocking(move || crosswire_core::cable::run_setup(&dir))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn device_name() -> String {
    session::local_device_name()
}

/// The virtualisation this PC runs in (e.g. "Hyper-V"), or null on a physical PC: the UI suggests a set-up from it.
#[tauri::command]
fn virtual_machine() -> Option<String> {
    crosswire_core::system::virtual_machine()
}

/// Other devices can only reach us if the firewall allows it: make sure it does (one permission prompt
/// the first time) instead of letting the peer time out with no explanation.
async fn ensure_firewall(app: &AppHandle) -> Result<(), String> {
    let fw = tauri::async_runtime::spawn_blocking(firewall::status)
        .await
        .map_err(|e| e.to_string())?;
    if !fw.ok {
        let fixed = tauri::async_runtime::spawn_blocking(firewall::repair)
            .await
            .map_err(|e| e.to_string())?;
        if let Err(e) = fixed {
            let _ = app.emit(
                "session-event",
                session::SessionEvent::Warning {
                    message: format!("Windows Firewall may block the other device from connecting ({e:#}). If it can't connect, press Fix firewall."),
                },
            );
        }
    }
    Ok(())
}

#[tauri::command]
async fn start_listen(
    app: AppHandle,
    state: State<'_, AppState>,
    streams: Vec<StreamArg>,
    pin: Option<String>,
) -> Result<(), String> {
    stop_existing(&state);
    ensure_firewall(&app).await?;
    state.mic_test.lock().unwrap().take(); // the session needs the microphone
    let mut cfg = build_config(&app, streams, &state.tuning);
    // A remembered PIN (settings: "keep the same PIN") lets the other PC reconnect without looking.
    cfg.pin = pin.filter(|p| p.len() == 6 && p.chars().all(|c| c.is_ascii_digit()));
    let handle = session::start_listen(cfg, forward_events(app));
    *state.session.lock().unwrap() = Some(handle);
    apply_mutes(&state);
    Ok(())
}

/// Wait for the Android phone app: the UI shows a QR code and a pairing code.
#[tauri::command]
async fn start_phone(
    app: AppHandle,
    state: State<'_, AppState>,
    streams: Vec<StreamArg>,
    code: Option<String>,
) -> Result<(), String> {
    stop_existing(&state);
    ensure_firewall(&app).await?;
    state.mic_test.lock().unwrap().take(); // the session needs the microphone
    let mut cfg = build_config(&app, streams, &state.tuning);
    // A remembered code lets a phone that paired before reconnect with one tap.
    cfg.pin = code
        .map(|c| crosswire_core::phone::normalize_code(&c))
        .filter(|c| c.len() == 16);
    let handle = session::start_phone(cfg, forward_events(app));
    *state.session.lock().unwrap() = Some(handle);
    apply_mutes(&state);
    Ok(())
}

#[tauri::command]
async fn start_connect(
    app: AppHandle,
    state: State<'_, AppState>,
    streams: Vec<StreamArg>,
    addr: String,
    pin: String,
) -> Result<(), String> {
    stop_existing(&state);
    state.mic_test.lock().unwrap().take(); // the session needs the microphone
    let cfg = build_config(&app, streams, &state.tuning);
    let handle = session::start_connect(cfg, with_port(addr), pin.trim().to_string(), forward_events(app));
    *state.session.lock().unwrap() = Some(handle);
    apply_mutes(&state);
    Ok(())
}

#[tauri::command]
fn stop_session(state: State<'_, AppState>) {
    stop_existing(&state);
}

/// Mute/unmute one stream of every connection (sent: silence / camera off; played: silence).
#[tauri::command]
fn set_muted(state: State<'_, AppState>, kind: StreamKind, muted: bool) {
    state.follow.lock().unwrap().user_muted[kind_slot(kind)] = muted;
    apply_mutes(&state);
}

/// Use another device for one stream of every connection, without reconnecting.
#[tauri::command]
fn set_device(state: State<'_, AppState>, kind: StreamKind, device_id: Option<String>) {
    let device_id = device_id.filter(|d| !d.is_empty());
    let main = state.session.lock().unwrap();
    if let Some(h) = main.as_ref() {
        h.set_device(kind, device_id.clone());
    }
    for e in &state.follow.lock().unwrap().extras {
        e.handle.set_device(kind, device_id.clone());
    }
}

/// Apps playing sound, for sending one app instead of a whole output device.
#[tauri::command]
fn list_audio_apps() -> Result<Vec<audio::AppInfo>, String> {
    audio::list_audio_apps().map_err(|e| format!("{e:#}"))
}

/// Low delay (false) or smooth (true): bigger buffers for fewer dropouts. Applies at once.
#[tauri::command]
fn set_latency_mode(state: State<'_, AppState>, smooth: bool) {
    state.tuning.smooth.store(smooth, Ordering::Relaxed);
}

/// Clean-up of the sent microphone. Applies at once, also to a running microphone test.
#[tauri::command]
fn set_mic_processing(state: State<'_, AppState>, denoise: bool, auto_level: bool) {
    state.tuning.denoise.store(denoise, Ordering::Relaxed);
    state.tuning.auto_level.store(auto_level, Ordering::Relaxed);
}

/// Volume of a received stream in percent (0 to 200).
#[tauri::command]
fn set_volume(state: State<'_, AppState>, kind: StreamKind, percent: u32) {
    state.tuning.set_volume(kind, percent);
}

/// Lip sync: delay the received microphone to match the received webcam. Applies at once.
#[tauri::command]
fn set_lip_sync(state: State<'_, AppState>, on: bool) {
    state.tuning.lip_sync.store(on, Ordering::Relaxed);
}

/// Play the test chime on the other side's headphones (or ours, depending on who sends the sound).
#[tauri::command]
fn test_sound(state: State<'_, AppState>) {
    if let Some(h) = state.session.lock().unwrap().as_ref() {
        h.test_sound();
    }
}

/// Ask the other PC for its (newer) installer; progress comes as session events.
#[tauri::command]
fn request_update(state: State<'_, AppState>) {
    if let Some(h) = state.session.lock().unwrap().as_ref() {
        h.request_update();
    }
}

/// Start an installer received from the other PC, then quit so it can replace this app.
#[tauri::command]
async fn run_update(app: AppHandle, state: State<'_, AppState>, path: String) -> Result<(), String> {
    let dir = crosswire_core::update::download_dir();
    let file = std::path::PathBuf::from(path);
    tauri::async_runtime::spawn_blocking(move || crosswire_core::update::run_installer(&file, &dir))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))?;
    stop_existing(&state);
    let app2 = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        app2.exit(0);
    });
    Ok(())
}

/// Check the network to another PC: pings it for about three seconds.
#[tauri::command]
async fn network_check(ip: String) -> Result<crosswire_core::net::NetCheck, String> {
    let ip: std::net::Ipv4Addr = ip
        .trim()
        .parse()
        .map_err(|_| "That is not an IPv4 address.".to_string())?;
    tauri::async_runtime::spawn_blocking(move || crosswire_core::net::check(ip))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))
}

/// The hardware address of a PC on this network (for waking it later), e.g. "01-23-45-67-89-AB".
#[tauri::command]
async fn peer_mac(ip: String) -> Option<String> {
    let ip: std::net::Ipv4Addr = ip.trim().parse().ok()?;
    tauri::async_runtime::spawn_blocking(move || crosswire_core::net::mac_of(ip))
        .await
        .ok()
        .flatten()
        .map(|m| crosswire_core::net::format_mac(&m))
}

/// Send Wake-on-LAN packets to a saved PC.
#[tauri::command]
fn wake_pc(mac: String) -> Result<(), String> {
    let mac = crosswire_core::net::parse_mac(&mac).ok_or("That is not a hardware address.")?;
    crosswire_core::net::wake(&mac).map_err(|e| format!("{e:#}"))
}

/// Apps recording right now from an input device whose name contains `device` (e.g. "CABLE Output").
#[tauri::command]
async fn mic_users(device: String) -> Result<Vec<audio::AppInfo>, String> {
    tauri::async_runtime::spawn_blocking(move || audio::list_recording_apps(&device))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))
}

/// The optional background service ("ready before sign-in").
#[tauri::command]
fn service_status() -> crosswire_core::service::ServiceStatus {
    crosswire_core::service::status()
}

/// Turn the background service on (with these streams and PIN) or off. Windows asks for permission.
#[tauri::command]
async fn set_service(app: AppHandle, on: bool, streams: Vec<StreamArg>, pin: Option<String>) -> Result<(), String> {
    use crosswire_core::service::{self as svc, ServiceConfig, ServiceStream};
    let args = if on {
        let cfg = ServiceConfig {
            streams: streams
                .into_iter()
                .map(|a| ServiceStream {
                    kind: a.kind,
                    role: a.role,
                    device_id: a.device_id.filter(|d| !d.is_empty()),
                    audio_bitrate: if a.kind == StreamKind::SystemAudio && a.role == Role::Send {
                        sound_bitrate(a.quality.as_deref())
                    } else {
                        None
                    },
                })
                .collect(),
            pin: pin.unwrap_or_default(),
            device_id: device_id(&app),
        };
        cfg.validate().map_err(|e| format!("{e:#}"))?;
        let file = std::env::temp_dir().join(format!("crosswire-service-{}.json", std::process::id()));
        std::fs::write(&file, serde_json::to_vec(&cfg).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        format!("{} \"{}\"", svc::INSTALL_ARG, file.display())
    } else {
        svc::UNINSTALL_ARG.to_string()
    };
    let result = tauri::async_runtime::spawn_blocking(move || svc::elevate_self(&args))
        .await
        .map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(std::env::temp_dir().join(format!("crosswire-service-{}.json", std::process::id())));
    result.map_err(|e| format!("{e:#}"))
}

/// Record a microphone without connecting and send its level to the window ("mic-level" events, 0..1).
#[tauri::command]
fn start_mic_test(app: AppHandle, state: State<'_, AppState>, device_id: Option<String>) {
    let (a1, a2) = (app.clone(), app);
    let test = session::start_mic_test(
        device_id.filter(|d| !d.is_empty()),
        state.tuning.clone(),
        move |level| {
            let _ = a1.emit_to("main", "mic-level", level);
        },
        move |message| {
            let _ = a2.emit_to("main", "mic-test-problem", message);
        },
    );
    *state.mic_test.lock().unwrap() = Some(test);
}

#[tauri::command]
fn stop_mic_test(state: State<'_, AppState>) {
    state.mic_test.lock().unwrap().take();
}

/// The UI's wishes for the mini window: `wanted` while a session is live (and the user has not closed it
/// or switched it off), `always` to show it even while the main window is open.
#[tauri::command]
fn set_mini(app: AppHandle, state: State<'_, AppState>, wanted: bool, always: bool) {
    {
        let mut m = state.mini.lock().unwrap();
        m.wanted = wanted;
        m.always = always;
    }
    update_mini(&app);
}

/// Bring the main window back (the mini window's "open" button).
#[tauri::command]
fn show_main(app: AppHandle) {
    show_window(&app);
}

/// Show or hide the mini window: it appears while it is wanted and the main window is out of sight (or always,
/// if the user chose that), so it never sits on top of the window it summarises unless asked to.
fn update_mini(app: &AppHandle) {
    let Some(mini) = app.get_webview_window(MINI_LABEL) else {
        return;
    };
    let (wanted, always) = {
        let m = app.state::<AppState>();
        let m = m.mini.lock().unwrap();
        (m.wanted, m.always)
    };
    let main_in_sight = app
        .get_webview_window("main")
        .map(|w| w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false))
        .unwrap_or(false);
    let show = wanted && (always || !main_in_sight);
    if show == mini.is_visible().unwrap_or(false) {
        return;
    }
    if show {
        let _ = mini.show();
    } else {
        let _ = mini.hide();
        save_mini_position(app);
    }
}

fn mini_position_file(app: &AppHandle) -> Option<std::path::PathBuf> {
    app.path().app_config_dir().ok().map(|d| d.join("mini-window.json"))
}

fn save_mini_position(app: &AppHandle) {
    let pos = app.state::<AppState>().mini.lock().unwrap().position;
    if let (Some((x, y)), Some(file)) = (pos, mini_position_file(app)) {
        let _ = std::fs::create_dir_all(file.parent().unwrap_or(&file));
        let _ = std::fs::write(file, format!("{{\"x\":{x},\"y\":{y}}}"));
    }
}

/// The saved position if it is still on a screen, else the bottom right corner of the main screen's work area.
fn initial_mini_position(app: &AppHandle) -> Option<tauri::PhysicalPosition<i32>> {
    let monitors = app.available_monitors().unwrap_or_default();
    let saved = mini_position_file(app)
        .and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| Some((v["x"].as_i64()? as i32, v["y"].as_i64()? as i32)));
    if let Some((x, y)) = saved {
        let on_screen = monitors.iter().any(|m| {
            let (p, s) = (m.work_area().position, m.work_area().size);
            x >= p.x && y >= p.y && x < p.x + s.width as i32 - 40 && y < p.y + s.height as i32 - 20
        });
        if on_screen {
            app.state::<AppState>().mini.lock().unwrap().position = Some((x, y));
            return Some(tauri::PhysicalPosition::new(x, y));
        }
    }
    let m = app.primary_monitor().ok().flatten()?;
    let (scale, area) = (m.scale_factor(), *m.work_area());
    let (w, h) = ((MINI_SIZE.0 * scale) as i32, (MINI_SIZE.1 * scale) as i32);
    let margin = (16.0 * scale) as i32;
    Some(tauri::PhysicalPosition::new(
        area.position.x + area.size.width as i32 - w - margin,
        area.position.y + area.size.height as i32 - h - margin,
    ))
}

fn build_mini(app: &AppHandle) -> tauri::Result<()> {
    let mini = tauri::WebviewWindowBuilder::new(app, MINI_LABEL, tauri::WebviewUrl::App("mini.html".into()))
        .title("Crosswire")
        .inner_size(MINI_SIZE.0, MINI_SIZE.1)
        .resizable(false)
        .maximizable(false)
        .minimizable(false)
        .decorations(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .focusable(false)
        .focused(false)
        .shadow(true)
        .visible(false)
        .build()?;
    if let Some(p) = initial_mini_position(app) {
        let _ = mini.set_position(p);
    }
    Ok(())
}

#[tauri::command]
fn set_close_to_tray(state: State<'_, AppState>, on: bool) {
    state.close_to_tray.store(on, Ordering::Relaxed);
}

/// Shown when hovering the tray icon, e.g. "Crosswire - Streaming with STUDIO-PC".
#[tauri::command]
fn set_tray_status(state: State<'_, AppState>, text: String) {
    if let Some(t) = state.tray.lock().unwrap().as_ref() {
        let _ = t.set_tooltip(Some(format!("Crosswire - {text}")));
    }
}

/// A saved PC as the tray menu shows it.
#[derive(Deserialize)]
struct TrayPc {
    id: String,
    name: String,
}

/// What the tray menu offers right now (sent by the window whenever it changes): saved PCs to connect to
/// while idle; mute and stop while streaming.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrayMenu {
    pcs: Vec<TrayPc>,
    live: bool,
    /// The sent microphone, if one is being sent: is it muted?
    mic_muted: Option<bool>,
}

#[tauri::command]
fn set_tray_menu(app: AppHandle, state: State<'_, AppState>, menu: TrayMenu) -> Result<(), String> {
    let built = tray_menu(&app, &menu).map_err(|e| e.to_string())?;
    if let Some(t) = state.tray.lock().unwrap().as_ref() {
        t.set_menu(Some(built)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The tray menu. Ids: "open", "quit", "stop", "mute", "unmute", "pc:<saved id>".
fn tray_menu(app: &AppHandle, m: &TrayMenu) -> tauri::Result<Menu<tauri::Wry>> {
    let menu = Menu::new(app)?;
    menu.append(&MenuItem::with_id(app, "open", "Open Crosswire", true, None::<&str>)?)?;
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    if m.live {
        match m.mic_muted {
            Some(true) => menu.append(&MenuItem::with_id(
                app,
                "unmute",
                "Unmute my microphone",
                true,
                None::<&str>,
            )?)?,
            Some(false) => menu.append(&MenuItem::with_id(
                app,
                "mute",
                "Mute my microphone",
                true,
                None::<&str>,
            )?)?,
            None => {}
        }
        menu.append(&MenuItem::with_id(app, "stop", "Stop streaming", true, None::<&str>)?)?;
    } else {
        for pc in m.pcs.iter().take(8) {
            // Menu text treats "&" as a shortcut marker.
            let label = format!("Connect to {}", pc.name.replace('&', "&&"));
            menu.append(&MenuItem::with_id(
                app,
                format!("pc:{}", pc.id),
                label,
                true,
                None::<&str>,
            )?)?;
        }
        if m.pcs.is_empty() {
            menu.append(&MenuItem::with_id(
                app,
                "none",
                "No saved PCs yet",
                false,
                None::<&str>,
            )?)?;
        }
    }
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    menu.append(&MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?)?;
    Ok(menu)
}

/// Was this launch started by Windows at sign-in (so the UI should start its automatic session quietly)?
#[tauri::command]
fn launched_in_background() -> bool {
    std::env::args().any(|a| a == BACKGROUND_ARG)
}

fn reg(args: &[&str]) -> std::io::Result<std::process::Output> {
    let mut cmd = std::process::Command::new("reg");
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.output()
}

#[tauri::command]
fn get_launch_at_login() -> bool {
    reg(&["query", RUN_KEY, "/v", RUN_VALUE])
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Start with Windows (signed-in user only), straight into the tray.
#[tauri::command]
fn set_launch_at_login(on: bool) -> Result<(), String> {
    let out = if on {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let cmd = format!("\"{}\" {BACKGROUND_ARG}", exe.display());
        reg(&["add", RUN_KEY, "/v", RUN_VALUE, "/t", "REG_SZ", "/d", &cmd, "/f"])
    } else {
        reg(&["delete", RUN_KEY, "/v", RUN_VALUE, "/f"])
    }
    .map_err(|e| e.to_string())?;
    if out.status.success() || !on {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Carry a "start with Windows" entry made under an earlier name of the app over to the current one.
fn migrate_launch_at_login() {
    let this_exe = std::env::current_exe()
        .map(|p| p.display().to_string().to_lowercase())
        .unwrap_or_default();
    for old in OLD_RUN_VALUES {
        let Ok(out) = reg(&["query", RUN_KEY, "/v", old]) else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        // An entry under a name that could belong to another program is left alone unless it starts this exe.
        let ours = old != "Crosswire"
            || (!this_exe.is_empty() && String::from_utf8_lossy(&out.stdout).to_lowercase().contains(&this_exe));
        if ours {
            let _ = reg(&["delete", RUN_KEY, "/v", old, "/f"]);
            let _ = set_launch_at_login(true);
        }
    }
}

/// Set once the window has been shown for the first time (by the page when it has sized itself, or by the fallback).
static FIRST_SHOWN: AtomicBool = AtomicBool::new(false);

/// Sizes the main window's inner area to `width` x `height` logical pixels, kept inside the work area of the screen
/// it is on (minus a small margin), and centres it there. The page calls this at start, while the window is hidden.
#[tauri::command]
fn fit_window(window: tauri::WebviewWindow, width: f64, height: f64) {
    let monitor = window
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| window.primary_monitor().ok().flatten());
    let Some(monitor) = monitor else {
        return;
    };
    let scale = monitor.scale_factor();
    let area = *monitor.work_area();
    let (outer, inner) = match (window.outer_size(), window.inner_size()) {
        (Ok(o), Ok(i)) => (o, i),
        _ => return,
    };
    // The frame around the inner area: title bar and borders.
    let frame_w = outer.width.saturating_sub(inner.width) as f64 / scale;
    let frame_h = outer.height.saturating_sub(inner.height) as f64 / scale;
    const MARGIN: f64 = 16.0;
    let max_w = area.size.width as f64 / scale - frame_w - MARGIN;
    let max_h = area.size.height as f64 / scale - frame_h - MARGIN;
    let w = width.min(max_w).max(420.0);
    let h = height.min(max_h).max(400.0);
    let _ = window.set_size(tauri::LogicalSize::new(w, h));
    // Centre on the work area (not the whole screen, so the taskbar is not counted).
    let outer_w = ((w + frame_w) * scale) as i32;
    let outer_h = ((h + frame_h) * scale) as i32;
    let x = area.position.x + (area.size.width as i32 - outer_w) / 2;
    let y = area.position.y + (area.size.height as i32 - outer_h) / 2;
    let _ = window.set_position(tauri::PhysicalPosition::new(x, y.max(area.position.y)));
}

/// The page has sized the window: show it, unless Windows started Crosswire in the background at sign-in.
#[tauri::command]
fn window_ready(app: AppHandle) {
    if !FIRST_SHOWN.swap(true, Ordering::SeqCst) && !launched_in_background() {
        show_window(&app);
    }
}

fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
    update_mini(app);
}

fn build_tray(app: &AppHandle) -> tauri::Result<tauri::tray::TrayIcon> {
    let menu = tray_menu(
        app,
        &TrayMenu {
            pcs: Vec::new(),
            live: false,
            mic_muted: None,
        },
    )?;
    let mut b = TrayIconBuilder::with_id("main")
        .menu(&menu)
        .tooltip("Crosswire")
        .show_menu_on_left_click(false);
    if let Some(icon) = app.default_window_icon() {
        b = b.icon(icon.clone());
    }
    b.on_menu_event(|app, ev| match ev.id().as_ref() {
        "open" => show_window(app),
        "stop" => {
            stop_existing(&app.state::<AppState>());
            let _ = app.emit("tray-stop", ());
        }
        "quit" => {
            stop_existing(&app.state::<AppState>());
            app.exit(0);
        }
        "mute" | "unmute" => {
            let _ = app.emit_to("main", "tray-action", serde_json::json!({ "action": ev.id().as_ref() }));
        }
        id => {
            if let Some(pc) = id.strip_prefix("pc:") {
                let _ = app.emit_to(
                    "main",
                    "tray-action",
                    serde_json::json!({ "action": "connect", "id": pc }),
                );
            }
        }
    })
    .on_tray_icon_event(|tray, ev| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = ev
        {
            show_window(tray.app_handle());
        }
    })
    .build(app)
}

/// Start browsing for devices on the LAN (idempotent).
#[tauri::command]
fn start_discovery(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let mut guard = state.discovery.lock().unwrap();
    if guard.is_some() {
        return Ok(());
    }
    let d = Discovery::new().map_err(|e| format!("{e:#}"))?;
    d.browse(move |ev| {
        let _ = app.emit("discovery-event", ev);
    })
    .map_err(|e| format!("{e:#}"))?;
    *guard = Some(d);
    Ok(())
}

/// The app used to keep its window data (the saved setup, last PC, ...) under another identifier. Before the
/// window exists, carry the saved settings over once so renaming the app does not reset them.
fn migrate_old_window_data() {
    fn copy_dir(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            let target = to.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                copy_dir(&entry.path(), &target)?;
            } else {
                std::fs::copy(entry.path(), target)?;
            }
        }
        Ok(())
    }
    let Some(base) = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from) else {
        return;
    };
    let storage = std::path::Path::new("EBWebView").join("Default").join("Local Storage");
    let new = base.join("dev.keyerrorfinn.crosswire").join(&storage);
    if new.exists() {
        return;
    }
    // Newest first: the identifiers this app has used before.
    for old_id in ["dev.crosswire.app", "dev.mpcstreamer.app"] {
        let old = base.join(old_id).join(&storage);
        if old.exists() {
            if let Err(e) = copy_dir(&old, &new) {
                tracing::warn!("could not carry over the saved settings: {e}");
            }
            return;
        }
    }
}

fn main() {
    // The same exe is also the background service and its (elevated) set-up helper.
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some(crosswire_core::service::SERVICE_ARG) => {
            let _ = crosswire_core::service::run_dispatcher();
            return;
        }
        Some(crosswire_core::service::INSTALL_ARG) | Some(crosswire_core::service::UNINSTALL_ARG) => {
            std::process::exit(crosswire_core::service::run_helper(&args));
        }
        _ => {}
    }
    // The app takes over from the background service while it runs (they would share the port and devices).
    let _ = crosswire_core::service::stop();
    migrate_old_window_data();
    tracing_subscriber::fmt()
        .with_env_filter("warn,crosswire_core=info")
        .init();
    tauri::Builder::default()
        .manage(AppState::default())
        .setup(|app| {
            migrate_launch_at_login();
            let handle = app.handle().clone();
            app.state::<AppState>().follow.lock().unwrap().links = load_links(&handle);
            watch_focus(handle.clone());
            match build_tray(&handle) {
                Ok(t) => *app.state::<AppState>().tray.lock().unwrap() = Some(t),
                Err(e) => tracing::warn!("no tray icon: {e}"),
            }
            if let Err(e) = build_mini(&handle) {
                tracing::warn!("no mini window: {e}");
            }
            // The page shows the window once it has sized it (window_ready); if it never says so, show it anyway.
            if !launched_in_background() {
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(4));
                    if !FIRST_SHOWN.swap(true, Ordering::SeqCst) {
                        show_window(&handle);
                    }
                });
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == MINI_LABEL {
                match event {
                    WindowEvent::Moved(p) => {
                        window.state::<AppState>().mini.lock().unwrap().position = Some((p.x, p.y));
                    }
                    // Alt+F4 on the mini window: hide it for this session, like its own close button.
                    WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        let _ = window.emit_to("main", "mini-action", serde_json::json!({ "action": "dismiss" }));
                    }
                    _ => {}
                }
                return;
            }
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    let state = window.state::<AppState>();
                    if state.close_to_tray.load(Ordering::Relaxed) && state.tray.lock().unwrap().is_some() {
                        api.prevent_close();
                        let _ = window.hide();
                        update_mini(window.app_handle());
                    } else {
                        stop_existing(&state);
                        // The hidden mini window would keep the app running otherwise.
                        window.app_handle().exit(0);
                    }
                }
                // Minimised, restored or brought back: the mini window stands in while this one is out of sight.
                WindowEvent::Resized(_) | WindowEvent::Focused(_) => update_mini(window.app_handle()),
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            list_devices,
            list_cameras,
            firewall_status,
            fix_firewall,
            cable_setup_available,
            install_cable,
            virtual_camera_installed,
            device_name,
            virtual_machine,
            start_listen,
            start_phone,
            start_connect,
            stop_session,
            set_muted,
            set_device,
            set_close_to_tray,
            set_tray_status,
            launched_in_background,
            get_launch_at_login,
            set_launch_at_login,
            preview_ack,
            start_discovery,
            fit_window,
            window_ready,
            list_audio_apps,
            set_latency_mode,
            set_mic_processing,
            set_volume,
            start_mic_test,
            stop_mic_test,
            set_mini,
            show_main,
            set_lip_sync,
            test_sound,
            request_update,
            run_update,
            network_check,
            peer_mac,
            wake_pc,
            mic_users,
            set_tray_menu,
            service_status,
            set_service,
            set_follow,
            add_connection,
            stop_connection,
            pick_window,
            forget_window,
            follow_state
        ])
        .build(tauri::generate_context!())
        .expect("error while running the application")
        .run(|app, event| {
            if let RunEvent::Exit = event {
                save_mini_position(app);
                stop_existing(&app.state::<AppState>());
                // Hand back to the background service, if it is turned on.
                if crosswire_core::service::status().installed {
                    let _ = crosswire_core::service::start();
                }
            }
        });
}
