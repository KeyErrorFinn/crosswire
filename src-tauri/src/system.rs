//! What the window asks about this PC and its network: devices, firewall, VB-CABLE, other PCs, the background service.

use std::path::PathBuf;

use crosswire_core::audio::{self, AppInfo, DeviceInfo, Flow};
use crosswire_core::camera::{self, CameraInfo};
use crosswire_core::discovery::Discovery;
use crosswire_core::firewall::{self, FirewallStatus};
use crosswire_core::net::{self, NetCheck};
use crosswire_core::service::{self, ServiceConfig, ServiceStatus, ServiceStream};
use crosswire_core::wire::{Role, StreamKind};
use crosswire_core::{cable, release, session};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::sessions::{device_id, sound_bitrate, StreamArg};
use crate::state::{blocking, AppState};

#[tauri::command]
pub async fn list_devices(flow: Flow) -> Result<Vec<DeviceInfo>, String> {
    blocking(move || audio::list_devices(flow)).await
}

#[tauri::command]
pub async fn list_cameras() -> Result<Vec<CameraInfo>, String> {
    blocking(camera::list_cameras).await
}

/// Apps playing sound, for sending one app instead of a whole output device.
#[tauri::command]
pub async fn list_audio_apps() -> Result<Vec<AppInfo>, String> {
    blocking(audio::list_audio_apps).await
}

/// Apps recording right now from an input device whose name contains `device` (e.g. "CABLE Output").
#[tauri::command]
pub async fn mic_users(device: String) -> Result<Vec<AppInfo>, String> {
    blocking(move || audio::list_recording_apps(&device)).await
}

#[tauri::command]
pub fn virtual_camera_installed() -> bool {
    crosswire_core::vcam::is_installed()
}

#[tauri::command]
pub async fn firewall_status() -> FirewallStatus {
    tauri::async_runtime::spawn_blocking(firewall::status)
        .await
        .unwrap_or(FirewallStatus {
            ok: true,
            detail: "check failed".into(),
        })
}
/// Add the firewall rule for this app (Windows shows its permission prompt).
#[tauri::command]
pub async fn fix_firewall() -> Result<(), String> {
    blocking(firewall::repair).await
}

/// The folder the installer put VB-Audio's VB-CABLE package in, if it is there (not in a development build).
fn cable_dir(app: &AppHandle) -> Option<PathBuf> {
    let dir = app.path().resource_dir().ok()?.join("vbcable");
    cable::is_bundled(&dir).then_some(dir)
}

/// Can the app install VB-CABLE itself?
#[tauri::command]
pub fn cable_setup_available(app: AppHandle) -> bool {
    cable_dir(&app).is_some()
}

/// Run VB-Audio's setup for VB-CABLE (Windows asks for permission) and return once its window is closed.
#[tauri::command]
pub async fn install_cable(app: AppHandle) -> Result<(), String> {
    let dir = cable_dir(&app).ok_or("This copy of Crosswire does not include VB-CABLE.")?;
    blocking(move || cable::run_setup(&dir)).await
}

#[tauri::command]
pub fn device_name() -> String {
    session::local_device_name()
}

/// The virtualisation this PC runs in (e.g. "Hyper-V"), or null on a physical PC: the UI suggests a set-up from it.
#[tauri::command]
pub fn virtual_machine() -> Option<String> {
    crosswire_core::system::virtual_machine()
}

/// The newest release on GitHub: the app's only call to the internet (at start-up unless switched off, or on request).
#[tauri::command]
pub async fn newest_release() -> Result<release::Newest, String> {
    blocking(release::check).await
}

/// Open the newest release's page in the browser.
#[tauri::command]
pub async fn open_release_page() -> Result<(), String> {
    blocking(release::open_page).await
}

/// Open Crosswire's website in the browser.
#[tauri::command]
pub async fn open_website() -> Result<(), String> {
    blocking(release::open_website).await
}

/// Start browsing for devices on the LAN (idempotent).
#[tauri::command]
pub fn start_discovery(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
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

/// Check the network to another PC: pings it for about three seconds.
#[tauri::command]
pub async fn network_check(ip: String) -> Result<NetCheck, String> {
    let ip: std::net::Ipv4Addr = ip
        .trim()
        .parse()
        .map_err(|_| "That is not an IPv4 address.".to_string())?;
    blocking(move || net::check(ip)).await
}

/// The hardware address of a PC on this network (for waking it later), e.g. "01-23-45-67-89-AB".
#[tauri::command]
pub async fn peer_mac(ip: String) -> Option<String> {
    let ip: std::net::Ipv4Addr = ip.trim().parse().ok()?;
    tauri::async_runtime::spawn_blocking(move || net::mac_of(ip))
        .await
        .ok()
        .flatten()
        .map(|m| net::format_mac(&m))
}

/// Send Wake-on-LAN packets to a saved PC.
#[tauri::command]
pub fn wake_pc(mac: String) -> Result<(), String> {
    let mac = net::parse_mac(&mac).ok_or("That is not a hardware address.")?;
    net::wake(&mac).map_err(|e| format!("{e:#}"))
}

/// The optional background service ("ready before sign-in").
#[tauri::command]
pub async fn service_status() -> ServiceStatus {
    tauri::async_runtime::spawn_blocking(service::status)
        .await
        .unwrap_or_default()
}

/// Turn the background service on (with these streams and PIN) or off. Windows asks for permission.
#[tauri::command]
pub async fn set_service(app: AppHandle, on: bool, streams: Vec<StreamArg>, pin: Option<String>) -> Result<(), String> {
    if !on {
        return blocking(|| service::elevate_self(service::UNINSTALL_ARG)).await;
    }
    let streams = streams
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
        .collect();
    let cfg = ServiceConfig {
        streams,
        pin: pin.unwrap_or_default(),
        device_id: device_id(&app),
    };
    blocking(move || service::install_elevated(&cfg)).await
}

/// Record a microphone without connecting and send its level to the window ("mic-level" events, 0..1).
#[tauri::command]
pub fn start_mic_test(app: AppHandle, state: State<'_, AppState>, device_id: Option<String>) {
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
pub fn stop_mic_test(state: State<'_, AppState>) {
    state.mic_test.lock().unwrap().take();
}
