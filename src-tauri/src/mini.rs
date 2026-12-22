//! The floating mini window shown while streaming (see `ui/mini.html`).

use tauri::{AppHandle, Manager, State};

use crate::state::AppState;

#[derive(Default)]
pub struct Mini {
    /// A session is live and the user has not switched the mini window off or closed it.
    pub wanted: bool,
    /// Show it even while the main window is open (otherwise only when that is minimised or in the tray).
    pub always: bool,
    /// Where the user last put it (physical pixels), kept between runs.
    pub position: Option<(i32, i32)>,
}

pub const LABEL: &str = "mini";
const SIZE: (f64, f64) = (404.0, 56.0);

/// The UI's wishes for the mini window: `wanted` while a session is live (and the user has not closed it
/// or switched it off), `always` to show it even while the main window is open.
#[tauri::command]
pub fn set_mini(app: AppHandle, state: State<'_, AppState>, wanted: bool, always: bool) {
    {
        let mut m = state.mini.lock().unwrap();
        m.wanted = wanted;
        m.always = always;
    }
    update(&app);
}

/// Show or hide the mini window: it appears while it is wanted and the main window is out of sight (or always,
/// if the user chose that), so it never sits on top of the window it summarises unless asked to.
pub fn update(app: &AppHandle) {
    let Some(mini) = app.get_webview_window(LABEL) else {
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
        save_position(app);
    }
}

fn position_file(app: &AppHandle) -> Option<std::path::PathBuf> {
    app.path().app_config_dir().ok().map(|d| d.join("mini-window.json"))
}

pub fn save_position(app: &AppHandle) {
    let pos = app.state::<AppState>().mini.lock().unwrap().position;
    if let (Some((x, y)), Some(file)) = (pos, position_file(app)) {
        let _ = std::fs::create_dir_all(file.parent().unwrap_or(&file));
        let _ = std::fs::write(file, format!("{{\"x\":{x},\"y\":{y}}}"));
    }
}

/// The saved position if it is still on a screen, else the bottom right corner of the main screen's work area.
fn initial_position(app: &AppHandle) -> Option<tauri::PhysicalPosition<i32>> {
    let monitors = app.available_monitors().unwrap_or_default();
    let saved = position_file(app)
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
    let (w, h) = ((SIZE.0 * scale) as i32, (SIZE.1 * scale) as i32);
    let margin = (16.0 * scale) as i32;
    Some(tauri::PhysicalPosition::new(
        area.position.x + area.size.width as i32 - w - margin,
        area.position.y + area.size.height as i32 - h - margin,
    ))
}

pub fn build(app: &AppHandle) -> tauri::Result<()> {
    let mut builder = tauri::WebviewWindowBuilder::new(app, LABEL, tauri::WebviewUrl::App("mini.html".into()));
    // Windows that share a WebView2 profile must start it with the same arguments, or the second one fails to open.
    if let Some(args) = app
        .config()
        .app
        .windows
        .first()
        .and_then(|w| w.additional_browser_args.as_deref())
    {
        builder = builder.additional_browser_args(args);
    }
    let mini = builder
        .title("Crosswire")
        .inner_size(SIZE.0, SIZE.1)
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
    if let Some(p) = initial_position(app) {
        let _ = mini.set_position(p);
    }
    Ok(())
}
