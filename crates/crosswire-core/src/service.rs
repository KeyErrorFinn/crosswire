//! Optional background service: "ready before sign-in". When the person turns it on, Crosswire registers
//! itself as a Windows service (`crosswire.exe --service`) that waits for the other PC with a fixed PIN and
//! the streams chosen at that moment, from start-up until someone opens the app. The app stops the service
//! while it runs (they would share the port and the devices) and starts it again when it quits; the other
//! PC reconnects by itself either way.
//!
//! Safety: the service runs as LocalService (few rights), and its settings file lives in a folder only
//! administrators can change. The settings hold no file paths: streams, device ids, a PIN, this PC's id.
//! Registering, changing and removing the service need one Windows permission prompt
//! ([`elevate_self`]); starting and stopping it are allowed for signed-in users ([`SERVICE_SDDL`]).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, ERROR_SERVICE_DOES_NOT_EXIST, HLOCAL, WAIT_OBJECT_0};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
use windows::Win32::System::Services::*;
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::session::{self, SessionConfig, SessionEvent, SinkKind, StreamConfig};
use crate::wire::{Role, StreamKind};

/// The service's name. The owner's name is in it, as in every machine-wide name (another program may also be
/// called Crosswire).
pub const SERVICE_NAME: &str = "KeyErrorFinnCrosswire";
const DISPLAY_NAME: &str = "KeyErrorFinn Crosswire";
const DESCRIPTION: &str =
    "Lets another PC connect to this one with Crosswire before anyone signs in. Stops while the Crosswire app is open.";
/// Argument that makes the app run as the service.
pub const SERVICE_ARG: &str = "--service";
/// Arguments for the elevated helper: register (with a settings file) or remove the service.
pub const INSTALL_ARG: &str = "--service-install";
pub const UNINSTALL_ARG: &str = "--service-uninstall";
/// Security descriptor of the service ([V] SDDL, service access rights): the system and administrators have
/// full control; interactive users (IU) may also query, start (RP) and stop (WP) it, so the app can hand over.
const SERVICE_SDDL: &str =
    "D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)(A;;CCLCSWRPWPLOCRRC;;;IU)(A;;CCLCSWLOCRRC;;;SU)";

/// The service's settings: no file paths, so a changed file cannot make it write anywhere.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ServiceConfig {
    pub streams: Vec<ServiceStream>,
    /// Six digits; the other PC pairs with it.
    pub pin: String,
    /// This installation's id, so the other PC recognises it as the same PC.
    #[serde(default)]
    pub device_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ServiceStream {
    pub kind: StreamKind,
    pub role: Role,
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub audio_bitrate: Option<i32>,
}

impl ServiceConfig {
    pub fn validate(&self) -> Result<()> {
        if self.pin.len() != 6 || !self.pin.chars().all(|c| c.is_ascii_digit()) {
            bail!("the PIN must be six digits");
        }
        if self.streams.is_empty() || self.streams.len() > 3 {
            bail!("choose at least one stream");
        }
        // Device ids only pick a device (they are never used as file names); just keep them sane.
        if self
            .streams
            .iter()
            .any(|s| s.device_id.as_ref().is_some_and(|d| d.len() > 512))
        {
            bail!("odd device id");
        }
        if self
            .device_id
            .as_ref()
            .is_some_and(|d| !crate::update::valid_device_id(d))
        {
            bail!("odd installation id");
        }
        Ok(())
    }

    /// The session the service runs.
    fn session(&self) -> SessionConfig {
        let streams = self
            .streams
            .iter()
            .map(|s| {
                let mut c = StreamConfig::new(s.kind, s.role);
                c.device_id = s.device_id.clone().filter(|d| !d.is_empty());
                c.audio_bitrate = s.audio_bitrate;
                if s.kind == StreamKind::Camera && s.role == Role::Play {
                    // Nobody is there to watch a preview; only the virtual camera.
                    c.sink = SinkKind::Device;
                }
                c
            })
            .collect();
        let mut cfg = SessionConfig::new(streams);
        cfg.pin = Some(self.pin.clone());
        cfg.device_id = self.device_id.clone();
        cfg.app_version = Some(env!("CARGO_PKG_VERSION").to_string());
        cfg
    }
}

/// `%ProgramData%\KeyErrorFinn\Crosswire`.
pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join("KeyErrorFinn").join("Crosswire")
}

pub fn config_path() -> PathBuf {
    data_dir().join("service.json")
}

#[derive(Debug, Clone, Serialize, Default, PartialEq)]
pub struct ServiceStatus {
    pub installed: bool,
    pub running: bool,
}

struct Handle(SC_HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle came from OpenSCManagerW / OpenServiceW / CreateServiceW.
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

fn manager(access: u32) -> Result<Handle> {
    // SAFETY: plain call; the handle is closed by `Handle`.
    unsafe { Ok(Handle(OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), access)?)) }
}

fn open(access: u32) -> Result<Option<Handle>> {
    let scm = manager(SC_MANAGER_CONNECT)?;
    // SAFETY: as above.
    match unsafe { OpenServiceW(scm.0, &HSTRING::from(SERVICE_NAME), access) } {
        Ok(h) => Ok(Some(Handle(h))),
        Err(e) if e.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn state(h: &Handle) -> Result<SERVICE_STATUS_CURRENT_STATE> {
    let mut st = SERVICE_STATUS::default();
    // SAFETY: out-parameter.
    unsafe { QueryServiceStatus(h.0, &mut st)? };
    Ok(st.dwCurrentState)
}

/// Is the service registered, and is it running?
pub fn status() -> ServiceStatus {
    match open(SERVICE_QUERY_STATUS) {
        Ok(Some(h)) => ServiceStatus {
            installed: true,
            running: matches!(state(&h), Ok(s) if s != SERVICE_STOPPED),
        },
        _ => ServiceStatus::default(),
    }
}

/// Stop the service if it runs (the app is taking over). Returns whether it was running.
pub fn stop() -> Result<bool> {
    let Some(h) = open(SERVICE_STOP | SERVICE_QUERY_STATUS)? else {
        return Ok(false);
    };
    if state(&h)? == SERVICE_STOPPED {
        return Ok(false);
    }
    let mut st = SERVICE_STATUS::default();
    // SAFETY: out-parameter.
    unsafe { ControlService(h.0, SERVICE_CONTROL_STOP, &mut st)? };
    // Wait (up to 10 s) until it has let go of the port and the devices.
    for _ in 0..100 {
        if state(&h)? == SERVICE_STOPPED {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Ok(true)
}

/// Start the service (the app is closing).
pub fn start() -> Result<()> {
    let Some(h) = open(SERVICE_START | SERVICE_QUERY_STATUS)? else {
        return Ok(());
    };
    if state(&h)? != SERVICE_STOPPED {
        return Ok(());
    }
    // SAFETY: no arguments.
    unsafe { StartServiceW(h.0, None)? };
    Ok(())
}

/// Register (or update) the service with `cfg`. Needs administrator rights: called by the elevated helper.
pub fn install(exe: &Path, cfg: &ServiceConfig) -> Result<()> {
    cfg.validate()?;
    let dir = data_dir();
    std::fs::create_dir_all(&dir)?;
    std::fs::write(config_path(), serde_json::to_vec_pretty(cfg)?)?;
    let command = HSTRING::from(format!("\"{}\" {SERVICE_ARG}", exe.display()));
    let scm = manager(SC_MANAGER_ALL_ACCESS)?;
    // SAFETY: strings outlive the calls; handles are closed by `Handle`.
    unsafe {
        let existing = OpenServiceW(scm.0, &HSTRING::from(SERVICE_NAME), SERVICE_ALL_ACCESS);
        let h = match existing {
            Ok(h) => {
                let h = Handle(h);
                ChangeServiceConfigW(
                    h.0,
                    ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
                    SERVICE_AUTO_START,
                    SERVICE_ERROR(SERVICE_NO_CHANGE),
                    &command,
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                )?;
                h
            }
            Err(_) => Handle(CreateServiceW(
                scm.0,
                &HSTRING::from(SERVICE_NAME),
                &HSTRING::from(DISPLAY_NAME),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                &command,
                PCWSTR::null(),
                None,
                PCWSTR::null(),
                w!("NT AUTHORITY\\LocalService"),
                PCWSTR::null(),
            )?),
        };
        let mut text: Vec<u16> = DESCRIPTION.encode_utf16().chain([0]).collect();
        let desc = SERVICE_DESCRIPTIONW {
            lpDescription: PWSTR(text.as_mut_ptr()),
        };
        let _ = ChangeServiceConfig2W(h.0, SERVICE_CONFIG_DESCRIPTION, Some(&desc as *const _ as *const _));
        let mut sd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &HSTRING::from(SERVICE_SDDL),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )?;
        let r = SetServiceObjectSecurity(h.0, DACL_SECURITY_INFORMATION, sd);
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        r?;
    }
    Ok(())
}

/// Remove the service and its settings. Needs administrator rights.
pub fn uninstall() -> Result<()> {
    let _ = stop();
    if let Some(h) = open(SERVICE_ALL_ACCESS)? {
        // SAFETY: valid handle.
        unsafe { DeleteService(h.0)? };
    }
    let _ = std::fs::remove_file(config_path());
    Ok(())
}

/// Run this exe again as administrator with `args` (one Windows permission prompt) and wait for it.
pub fn elevate_self(args: &str) -> Result<()> {
    let exe = HSTRING::from(std::env::current_exe()?.as_os_str());
    let params = HSTRING::from(args);
    // SAFETY: strings outlive the call; the process handle is closed below.
    unsafe {
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(exe.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        ShellExecuteExW(&mut info).map_err(|e| {
            if e.code().0 as u32 == 0x8007_04C7 {
                anyhow!("Windows' permission prompt was declined.")
            } else {
                anyhow!("{e}")
            }
        })?;
        if info.hProcess.is_invalid() {
            return Ok(());
        }
        let waited = WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        if waited != WAIT_OBJECT_0 || code != 0 {
            bail!("the change did not go through (code {code})");
        }
    }
    Ok(())
}

/// The elevated helper: `--service-install <settings file>` or `--service-uninstall`. Returns the exit code.
pub fn run_helper(args: &[String]) -> i32 {
    let result = (|| -> Result<()> {
        match args.first().map(String::as_str) {
            Some(INSTALL_ARG) => {
                let file = args.get(1).context("settings file missing")?;
                let cfg: ServiceConfig = serde_json::from_slice(&std::fs::read(file)?)?;
                install(&std::env::current_exe()?, &cfg)
            }
            Some(UNINSTALL_ARG) => uninstall(),
            _ => bail!("unknown command"),
        }
    })();
    match result {
        Ok(()) => 0,
        Err(e) => {
            let _ = std::fs::write(data_dir().join("service-setup.log"), format!("{e:#}\n"));
            1
        }
    }
}

// --- the service itself ------------------------------------------------------------------------

/// The status handle (a pointer-sized value, kept as a number so it can live in a static).
static STATUS: OnceLock<usize> = OnceLock::new();
static STOPPING: OnceLock<Arc<AtomicBool>> = OnceLock::new();
static WAKE: OnceLock<tokio::sync::Notify> = OnceLock::new();

fn report(state: SERVICE_STATUS_CURRENT_STATE, exit: u32) {
    let Some(&h) = STATUS.get() else { return };
    let st = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
        } else {
            0
        },
        dwWin32ExitCode: exit,
        dwWaitHint: if state == SERVICE_RUNNING || state == SERVICE_STOPPED {
            0
        } else {
            10_000
        },
        ..Default::default()
    };
    // SAFETY: the handle came from RegisterServiceCtrlHandlerExW.
    unsafe {
        let _ = SetServiceStatus(SERVICE_STATUS_HANDLE(h as *mut _), &st);
    }
}

unsafe extern "system" fn control(
    code: u32,
    _event: u32,
    _data: *mut core::ffi::c_void,
    _ctx: *mut core::ffi::c_void,
) -> u32 {
    if code == SERVICE_CONTROL_STOP || code == SERVICE_CONTROL_SHUTDOWN {
        report(SERVICE_STOP_PENDING, 0);
        if let Some(s) = STOPPING.get() {
            s.store(true, Ordering::SeqCst);
        }
        if let Some(n) = WAKE.get() {
            n.notify_waiters();
        }
    }
    0 // NO_ERROR (also for SERVICE_CONTROL_INTERROGATE)
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    // SAFETY: called by the service control dispatcher on its own thread.
    let Ok(h) = (unsafe { RegisterServiceCtrlHandlerExW(&HSTRING::from(SERVICE_NAME), Some(control), None) }) else {
        return;
    };
    let _ = STATUS.set(h.0 as usize);
    report(SERVICE_START_PENDING, 0);
    let code = match run_service() {
        Ok(()) => 0,
        Err(e) => {
            let _ = std::fs::write(data_dir().join("service.log"), format!("{e:#}\n"));
            1
        }
    };
    report(SERVICE_STOPPED, code);
}

/// Wait for the other PC until asked to stop; start over after a session ends.
fn run_service() -> Result<()> {
    let cfg: ServiceConfig = serde_json::from_slice(&std::fs::read(config_path()).context("settings")?)?;
    cfg.validate()?;
    let stopping = STOPPING.get_or_init(|| Arc::new(AtomicBool::new(false))).clone();
    let wake = WAKE.get_or_init(tokio::sync::Notify::new);
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    report(SERVICE_RUNNING, 0);
    rt.block_on(async {
        while !stopping.load(Ordering::SeqCst) {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let handle = session::start_listen(cfg.session(), tx);
            loop {
                tokio::select! {
                    ev = rx.recv() => match ev {
                        Some(SessionEvent::Stopped { .. }) | None => break,
                        _ => {}
                    },
                    _ = wake.notified() => {}
                }
                if stopping.load(Ordering::SeqCst) {
                    handle.stop();
                    break;
                }
            }
            handle.join().await;
            if !stopping.load(Ordering::SeqCst) {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
        }
    });
    Ok(())
}

/// `crosswire.exe --service`: hand this process to the service control manager. Returns when the service stops.
pub fn run_dispatcher() -> Result<()> {
    let mut name: Vec<u16> = SERVICE_NAME.encode_utf16().chain([0]).collect();
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(name.as_mut_ptr()),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    // SAFETY: the table and the name live until the dispatcher returns.
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr())? };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> ServiceConfig {
        ServiceConfig {
            streams: vec![ServiceStream {
                kind: StreamKind::SystemAudio,
                role: Role::Play,
                device_id: None,
                audio_bitrate: None,
            }],
            pin: "123456".into(),
            device_id: Some("0123456789abcdef".into()),
        }
    }

    #[test]
    fn settings_are_checked() {
        assert!(cfg().validate().is_ok());
        let mut c = cfg();
        c.pin = "12345".into();
        assert!(c.validate().is_err());
        let mut c = cfg();
        c.streams.clear();
        assert!(c.validate().is_err());
        let mut c = cfg();
        c.device_id = Some("not an id".into());
        assert!(c.validate().is_err());
    }

    #[test]
    fn settings_round_trip_and_make_a_listening_session() {
        let c = cfg();
        let back: ServiceConfig = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
        let s = c.session();
        assert_eq!(s.pin.as_deref(), Some("123456"));
        assert_eq!(s.streams.len(), 1);
    }

    #[test]
    fn status_of_a_service_that_is_not_there() {
        // Not registered on a build machine; must not fail.
        let st = status();
        assert!(!st.running || st.installed);
    }
}
