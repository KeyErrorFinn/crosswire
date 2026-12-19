#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;

use crosswire_core::audio::{self, DeviceInfo, Flow};
use crosswire_core::camera::{self, CameraInfo};
use crosswire_core::discovery::Discovery;
use crosswire_core::firewall::{self, FirewallStatus};
use crosswire_core::session::{self, SessionConfig, SessionHandle, SinkKind, StreamConfig};
use crosswire_core::wire::{Role, StreamKind};
use serde::Deserialize;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};

#[derive(Default)]
struct AppState {
    session: Mutex<Option<SessionHandle>>,
    discovery: Mutex<Option<Discovery>>,
    /// Closing the window hides it to the tray instead of quitting (set from the UI's settings).
    close_to_tray: AtomicBool,
    tray: Mutex<Option<tauri::tray::TrayIcon>>,
}

/// Started by Windows at sign-in: stay in the tray instead of opening the window.
const BACKGROUND_ARG: &str = "--background";
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
/// The owner's name is part of it so another program that is also called "Crosswire" cannot share (or remove) it.
const RUN_VALUE: &str = "KeyErrorFinn Crosswire";
/// Names this app had before; a start-up entry under one of them is carried over to the current name.
/// `Crosswire` is a name other programs may use as well, so that one is only taken over when it starts this exe.
const OLD_RUN_VALUES: [&str; 2] = ["Patchbay", "Crosswire"];

/// One stream as chosen in the UI: `{ kind: "system_audio"|"microphone", role: "send"|"play", deviceId }`.
/// Streams the user switched off are simply not sent.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StreamArg {
    kind: StreamKind,
    role: Role,
    device_id: Option<String>,
}

fn build_config(streams: Vec<StreamArg>) -> SessionConfig {
    SessionConfig::new(
        streams
            .into_iter()
            .map(|a| {
                let mut s = StreamConfig::new(a.kind, a.role);
                s.device_id = a.device_id.filter(|d| !d.is_empty());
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
    )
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
            let _ = app.emit("session-event", ev);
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

#[tauri::command]
fn device_name() -> String {
    session::local_device_name()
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
    let mut cfg = build_config(streams);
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
    let mut cfg = build_config(streams);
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
    let cfg = build_config(streams);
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

fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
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
            if !launched_in_background() {
                show_window(&handle);
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let state = window.state::<AppState>();
                if state.close_to_tray.load(Ordering::Relaxed) && state.tray.lock().unwrap().is_some() {
                    api.prevent_close();
                    let _ = window.hide();
                } else {
                    stop_existing(&state);
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            list_devices,
            list_cameras,
            firewall_status,
            fix_firewall,
            virtual_camera_installed,
            device_name,
            start_listen,
            start_phone,
            start_connect,
            stop_session,
            set_muted,
            set_close_to_tray,
            set_tray_status,
            launched_in_background,
            get_launch_at_login,
            set_launch_at_login,
            preview_ack,
            start_discovery
        ])
        .run(tauri::generate_context!())
        .expect("error while running the application");
}
