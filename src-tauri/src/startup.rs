//! Starting with Windows, and carrying over what earlier versions of the app left.

use std::path::{Path, PathBuf};

use crosswire_core::elevate::system_tool;

use crate::state::blocking;

/// Started by Windows at sign-in: stay in the tray instead of opening the window.
const BACKGROUND_ARG: &str = "--background";
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
/// The owner's name is part of it so another program that is also called "Crosswire" cannot share (or remove) it.
const RUN_VALUE: &str = "KeyErrorFinn Crosswire";
/// Names this app had before; a start-up entry under one of them is carried over to the current name.
/// `Crosswire` is a name other programs may use as well, so that one is only taken over when it starts this exe.
const OLD_RUN_VALUES: [&str; 2] = ["Patchbay", "Crosswire"];

/// Was this launch started by Windows at sign-in (so the UI should start its automatic session quietly)?
#[tauri::command]
pub fn launched_in_background() -> bool {
    std::env::args().any(|a| a == BACKGROUND_ARG)
}

fn reg(args: &[&str]) -> std::io::Result<std::process::Output> {
    system_tool("reg.exe").args(args).output()
}

#[tauri::command]
pub async fn get_launch_at_login() -> Result<bool, String> {
    blocking(|| reg(&["query", RUN_KEY, "/v", RUN_VALUE]).map(|o| o.status.success())).await
}

/// Start with Windows (signed-in user only), straight into the tray.
#[tauri::command]
pub async fn set_launch_at_login(on: bool) -> Result<(), String> {
    blocking(move || write_launch_at_login(on)).await
}

fn write_launch_at_login(on: bool) -> Result<(), String> {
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
pub fn migrate_launch_at_login() {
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
            let _ = write_launch_at_login(true);
        }
    }
}

/// The app used to keep its window data (the saved setup, last PC, ...) under another identifier. Before the
/// window exists, carry the saved settings over once so renaming the app does not reset them.
pub fn migrate_old_window_data() {
    fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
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
    let Some(base) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) else {
        return;
    };
    let storage = Path::new("EBWebView").join("Default").join("Local Storage");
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
