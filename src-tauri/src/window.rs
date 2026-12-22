//! The main window: its size, and when it is shown.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tauri::{AppHandle, Manager};

use crate::mini;
use crate::startup::launched_in_background;

/// Set once the window has been shown for the first time (by the page when it has sized itself, or by the fallback).
static FIRST_SHOWN: AtomicBool = AtomicBool::new(false);

/// Sizes the main window's inner area to `width` x `height` logical pixels, kept inside the work area of the screen
/// it is on (minus a small margin), and centres it there. The page calls this at start, while the window is hidden.
#[tauri::command]
pub fn fit_window(window: tauri::WebviewWindow, width: f64, height: f64) {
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

/// Makes the main window taller, to `height` logical pixels inside, when what it shows no longer fits (a session's
/// meters and picture). It keeps its place and only moves up as far as the bottom of the screen makes it. It never
/// shrinks, and a maximised window is left alone. Returns whether the window changed.
#[tauri::command]
pub fn grow_window(window: tauri::WebviewWindow, height: f64) -> bool {
    if window.is_maximized().unwrap_or(false)
        || window.is_minimized().unwrap_or(false)
        || window.is_fullscreen().unwrap_or(false)
    {
        return false;
    }
    let (Ok(Some(monitor)), Ok(outer), Ok(inner), Ok(pos)) = (
        window.current_monitor(),
        window.outer_size(),
        window.inner_size(),
        window.outer_position(),
    ) else {
        return false;
    };
    let area = *monitor.work_area();
    let frame = outer.height.saturating_sub(inner.height);
    let wanted = (height * monitor.scale_factor()).ceil() as u32;
    let new = wanted.min(area.size.height.saturating_sub(frame));
    if new <= inner.height {
        return false;
    }
    let bottom = area.position.y + area.size.height as i32;
    let y = pos.y.min(bottom - (new + frame) as i32).max(area.position.y);
    if y != pos.y {
        let _ = window.set_position(tauri::PhysicalPosition::new(pos.x, y));
    }
    window.set_size(tauri::PhysicalSize::new(inner.width, new)).is_ok()
}

/// The page has sized the window: show it, unless Windows started Crosswire in the background at sign-in.
#[tauri::command]
pub fn window_ready(app: AppHandle) {
    if !FIRST_SHOWN.swap(true, Ordering::SeqCst) && !launched_in_background() {
        show_window(&app);
    }
}

/// The page normally shows the window (see [`window_ready`]); if it never says so, show it anyway.
pub fn show_if_page_is_silent(app: AppHandle) {
    if launched_in_background() {
        return;
    }
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(4));
        if !FIRST_SHOWN.swap(true, Ordering::SeqCst) {
            show_window(&app);
        }
    });
}

/// Bring the main window back (the mini window's "open" button).
#[tauri::command]
pub fn show_main(app: AppHandle) {
    show_window(&app);
}

pub fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
    mini::update(app);
}
