//! Windows Firewall self-check and self-repair.
//!
//! Another PC can only start a session with this one if the firewall lets its connection in. The
//! installer adds a rule, but a copy of the app that was just unpacked (or an old rule that only
//! covers Private networks while Hyper-V's switch is "Public") would silently drop the connection.
//! So the app checks for itself and, if needed, fixes it with one Windows permission prompt.

use std::hash::{Hash, Hasher};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use windows::core::BSTR;
use windows::Win32::NetworkManagement::WindowsFirewall::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

use crate::elevate::{system_dir, Launch, LaunchError};

/// Name of the rule the installer creates. The owner's name is in it so that it can never be mistaken for (or
/// deleted along with) a rule of some other program that is also called "Crosswire".
pub const INSTALLER_RULE: &str = "KeyErrorFinn Crosswire";
/// Name the installer used before the owner's name was added. Still honoured when its program path matches.
const LEGACY_RULE: &str = "Crosswire";
const PROFILE_PUBLIC: i32 = 4;

#[derive(Debug, Clone, Serialize)]
pub struct FirewallStatus {
    /// Other PCs on the local network can connect to this app.
    pub ok: bool,
    pub detail: String,
}

fn exe_path() -> Result<String> {
    Ok(std::env::current_exe()?.to_string_lossy().into_owned())
}

/// The rule this copy of the app creates for itself (distinct per install location).
fn own_rule_name(exe: &str) -> String {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    exe.to_lowercase().hash(&mut h);
    format!("{INSTALLER_RULE} [{:08x}]", h.finish() as u32)
}

/// Does a rule called `name` allow this exe in on every currently active network profile?
fn rule_allows(rules: &INetFwRules, name: &str, exe: &str, active_profiles: i32) -> bool {
    unsafe {
        let Ok(rule) = rules.Item(&BSTR::from(name)) else {
            return false;
        };
        let app = rule.ApplicationName().map(|b| b.to_string()).unwrap_or_default();
        let remote = rule
            .RemoteAddresses()
            .map(|b| b.to_string())
            .unwrap_or_default()
            .to_lowercase();
        let profiles = rule.Profiles().unwrap_or(0);
        let enabled = rule.Enabled().map(|b| b.as_bool()).unwrap_or(false);
        let allow = rule.Action().map(|a| a == NET_FW_ACTION_ALLOW).unwrap_or(false);
        let inbound = rule.Direction().map(|d| d == NET_FW_RULE_DIR_IN).unwrap_or(false);
        // Remote scope must at least include the local subnet (the VM / other PCs).
        let scope_ok = remote.is_empty() || remote.contains('*') || remote.contains("localsubnet");
        enabled
            && allow
            && inbound
            && scope_ok
            && app.eq_ignore_ascii_case(exe)
            && (profiles & active_profiles) == active_profiles
    }
}

/// Check whether the firewall lets other PCs reach this app.
pub fn status() -> FirewallStatus {
    match check() {
        Ok(s) => s,
        // If we can't tell, don't nag or block anything.
        Err(e) => FirewallStatus {
            ok: true,
            detail: format!("could not check the firewall ({e:#})"),
        },
    }
}

fn check() -> Result<FirewallStatus> {
    let exe = exe_path()?;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let policy: INetFwPolicy2 =
            CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER).context("firewall API unavailable")?;
        let active = policy.CurrentProfileTypes().unwrap_or(PROFILE_PUBLIC);
        let rules = policy.Rules()?;
        for name in [INSTALLER_RULE.to_string(), own_rule_name(&exe), LEGACY_RULE.to_string()] {
            if rule_allows(&rules, &name, &exe, active) {
                return Ok(FirewallStatus {
                    ok: true,
                    detail: format!("allowed by rule '{name}'"),
                });
            }
        }
    }
    Ok(FirewallStatus {
        ok: false,
        detail: "Windows Firewall would block other PCs from connecting to this PC.".into(),
    })
}

/// Create the firewall rule for this exe. Windows shows its normal permission prompt (UAC).
/// Blocks until the elevated helper has finished.
pub fn repair() -> Result<()> {
    let exe = exe_path()?;
    let name = own_rule_name(&exe);
    let system = system_dir();
    let netsh = system.join("netsh.exe");
    let rule = format!("{} advfirewall firewall", netsh.display());
    // delete-then-add keeps the rule current if it already existed in an outdated form.
    let args = format!(
        "/c \"{rule} delete rule name=\"{name}\" & {rule} add rule name=\"{name}\" dir=in action=allow program=\"{exe}\" enable=yes profile=any remoteip=localsubnet\""
    );
    let result = Launch {
        file: &system.join("cmd.exe"),
        args: &args,
        folder: &system,
        as_admin: true,
        show_window: false,
    }
    .run(Some(Duration::from_secs(30)));
    match result {
        Ok(None | Some(0)) => Ok(()),
        Ok(Some(code)) => bail!("The firewall change failed (exit code {code})."),
        Err(LaunchError::Declined) => bail!("The firewall change was not allowed."),
        Err(LaunchError::TimedOut) => bail!("Timed out while changing the firewall."),
        Err(e) => Err(anyhow!("Could not ask Windows for permission: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_rule_name_is_stable_and_path_specific() {
        let a = own_rule_name(r"C:\Program Files\Crosswire\crosswire.exe");
        assert_eq!(
            a,
            own_rule_name(r"c:\program files\crosswire\CROSSWIRE.EXE"),
            "case-insensitive"
        );
        assert_ne!(a, own_rule_name(r"D:\other\crosswire.exe"));
        assert!(a.starts_with("KeyErrorFinn Crosswire ["));
    }

    #[test]
    fn status_runs_without_admin() {
        // Must never panic or hang, and always produce a verdict.
        let s = status();
        println!("{s:?}");
        assert!(!s.detail.is_empty());
    }
}
