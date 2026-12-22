//! The tray icon and its menu.

use std::sync::atomic::Ordering;

use serde::Deserialize;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::sessions::stop_all;
use crate::state::AppState;
use crate::window::show_window;

#[tauri::command]
pub fn set_close_to_tray(state: State<'_, AppState>, on: bool) {
    state.close_to_tray.store(on, Ordering::Relaxed);
}

/// Shown when hovering the tray icon, e.g. "Crosswire - Streaming with STUDIO-PC".
#[tauri::command]
pub fn set_tray_status(state: State<'_, AppState>, text: String) {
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
pub struct TrayMenu {
    pcs: Vec<TrayPc>,
    live: bool,
    /// The sent microphone, if one is being sent: is it muted?
    mic_muted: Option<bool>,
}

#[tauri::command]
pub fn set_tray_menu(app: AppHandle, state: State<'_, AppState>, menu: TrayMenu) -> Result<(), String> {
    let built = tray_menu(&app, &menu).map_err(|e| e.to_string())?;
    if let Some(t) = state.tray.lock().unwrap().as_ref() {
        t.set_menu(Some(built)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The tray menu. Ids: "open", "quit", "stop", "mute", "unmute", "pc:<saved id>".
fn tray_menu(app: &AppHandle, m: &TrayMenu) -> tauri::Result<Menu<tauri::Wry>> {
    let menu = Menu::new(app)?;
    let item =
        |id: &str, text: &str, enabled: bool| menu.append(&MenuItem::with_id(app, id, text, enabled, None::<&str>)?);
    let line = || menu.append(&PredefinedMenuItem::separator(app)?);
    item("open", "Open Crosswire", true)?;
    line()?;
    if m.live {
        match m.mic_muted {
            Some(true) => item("unmute", "Unmute my microphone", true)?,
            Some(false) => item("mute", "Mute my microphone", true)?,
            None => {}
        }
        item("stop", "Stop streaming", true)?;
    } else if m.pcs.is_empty() {
        item("none", "No saved PCs yet", false)?;
    } else {
        for pc in m.pcs.iter().take(8) {
            // Menu text treats "&" as a shortcut marker.
            let label = format!("Connect to {}", pc.name.replace('&', "&&"));
            item(&format!("pc:{}", pc.id), &label, true)?;
        }
    }
    line()?;
    item("quit", "Quit", true)?;
    Ok(menu)
}

pub fn build(app: &AppHandle) -> tauri::Result<TrayIcon> {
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
            stop_all(&app.state::<AppState>());
            let _ = app.emit("tray-stop", ());
        }
        "quit" => {
            stop_all(&app.state::<AppState>());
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
