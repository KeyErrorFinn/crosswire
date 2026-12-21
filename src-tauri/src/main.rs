#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use crosswire_core::audio::{self, DeviceInfo, Flow};
use crosswire_core::camera::{self, CameraInfo};
use crosswire_core::discovery::Discovery;
use crosswire_core::firewall::{self, FirewallStatus};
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
/// quality? }`. Streams the user switched off are simply not sent. `quality` is "1080p" or "720p" (sent webcam).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StreamArg {
    kind: StreamKind,
    role: Role,
    device_id: Option<String>,
    #[serde(default)]
    quality: Option<String>,
}

fn build_config(streams: Vec<StreamArg>, tuning: &Arc<Tuning>) -> SessionConfig {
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
    cfg
}

/// Forward session events to the web UI.
/// Preview frames sent to the window that it has not confirmed yet. The webview's event queue is
/// unbounded, so without this a slow window makes the preview fall seconds behind the video.
static PREVIEWS_IN_FLIGHT: AtomicU32 = AtomicU32::new(0);
const MAX_PREVIEWS_IN_FLIGHT: u32 = 2;

fn forward_events(app: AppHandle) -> tokio::sync::mpsc::UnboundedSender<session::SessionEvent> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<session::SessionEvent>();
    PREVIEWS_IN_FLIGHT.store(0, Ordering::Relaxed);
    tauri::async_runtime::spawn(async move {
        let mut last_preview = std::time::Instant::now();
        while let Some(ev) = rx.recv().await {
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
            // Only the main window shows sessions (the mini window gets a summary from it).
            let _ = app.emit_to("main", "session-event", ev);
        }
    });
    tx
}

/// The window finished handling a preview frame.
#[tauri::command]
fn preview_ack() {
    let _ = PREVIEWS_IN_FLIGHT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1));
}

fn stop_existing(state: &AppState) {
    if let Some(h) = state.session.lock().unwrap().take() {
        h.stop();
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
    let mut cfg = build_config(streams, &state.tuning);
    // A remembered PIN (settings: "keep the same PIN") lets the other PC reconnect without looking.
    cfg.pin = pin.filter(|p| p.len() == 6 && p.chars().all(|c| c.is_ascii_digit()));
    let handle = session::start_listen(cfg, forward_events(app));
    *state.session.lock().unwrap() = Some(handle);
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
    let mut cfg = build_config(streams, &state.tuning);
    // A remembered code lets a phone that paired before reconnect with one tap.
    cfg.pin = code
        .map(|c| crosswire_core::phone::normalize_code(&c))
        .filter(|c| c.len() == 16);
    let handle = session::start_phone(cfg, forward_events(app));
    *state.session.lock().unwrap() = Some(handle);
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
    let cfg = build_config(streams, &state.tuning);
    // Accept "host" without a port.
    let addr = if addr.contains(':') {
        addr
    } else {
        format!("{addr}:{}", session::DEFAULT_PORT)
    };
    let handle = session::start_connect(cfg, addr, pin.trim().to_string(), forward_events(app));
    *state.session.lock().unwrap() = Some(handle);
    Ok(())
}

#[tauri::command]
fn stop_session(state: State<'_, AppState>) {
    stop_existing(&state);
}

/// Mute/unmute one stream of the running session (sent: silence / black picture; played: silence).
#[tauri::command]
fn set_muted(state: State<'_, AppState>, kind: StreamKind, muted: bool) {
    if let Some(h) = state.session.lock().unwrap().as_ref() {
        h.set_muted(kind, muted);
    }
}

/// Use another device for one stream of the running session, without reconnecting.
#[tauri::command]
fn set_device(state: State<'_, AppState>, kind: StreamKind, device_id: Option<String>) {
    if let Some(h) = state.session.lock().unwrap().as_ref() {
        h.set_device(kind, device_id.filter(|d| !d.is_empty()));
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
    let open = MenuItem::with_id(app, "open", "Open Crosswire", true, None::<&str>)?;
    let stop = MenuItem::with_id(app, "stop", "Stop streaming", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &stop, &PredefinedMenuItem::separator(app)?, &quit])?;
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
        _ => {}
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
    migrate_old_window_data();
    tracing_subscriber::fmt()
        .with_env_filter("warn,crosswire_core=info")
        .init();
    tauri::Builder::default()
        .manage(AppState::default())
        .setup(|app| {
            migrate_launch_at_login();
            let handle = app.handle().clone();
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
            show_main
        ])
        .build(tauri::generate_context!())
        .expect("error while running the application")
        .run(|app, event| {
            if let RunEvent::Exit = event {
                save_mini_position(app);
            }
        });
}
