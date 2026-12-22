//! What the commands, the tray and the windows share.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use crosswire_core::discovery::Discovery;
use crosswire_core::session::{MicTest, SessionHandle, Tuning};

use crate::follow::Follow;
use crate::mini::Mini;

#[derive(Default)]
pub struct AppState {
    pub session: Mutex<Option<SessionHandle>>,
    pub discovery: Mutex<Option<Discovery>>,
    /// Closing the window hides it to the tray instead of quitting (set from the UI's settings).
    pub close_to_tray: AtomicBool,
    pub tray: Mutex<Option<tauri::tray::TrayIcon>>,
    /// Delay mode, microphone clean-up and volumes: shared with every session (they change live).
    pub tuning: Arc<Tuning>,
    pub mic_test: Mutex<Option<MicTest>>,
    pub mini: Mutex<Mini>,
    /// Lock order: `session` before `follow`.
    pub follow: Mutex<Follow>,
}

/// Run something that waits (for a device, the network, Windows' permission prompt) away from the window's thread.
pub async fn blocking<T, E>(work: impl FnOnce() -> Result<T, E> + Send + 'static) -> Result<T, String>
where
    T: Send + 'static,
    E: std::fmt::Display + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))
}
