//! Updating from the other PC: a paired PC with a newer Crosswire hands over its installer on the paired
//! connection (see `UpdateRequest` in the wire protocol), so a PC without internet access can catch up.
//!
//! The installer keeps a copy of itself in the install folder ([`INSTALLER_COPY`]) for exactly this. A
//! received installer is only kept when its SHA-256 matches what the peer announced, and only started when
//! the person presses Install.

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};

use crate::elevate::{Launch, LaunchError};

/// Where the installer leaves a copy of itself, relative to the install folder.
pub const INSTALLER_COPY: &str = "installer\\Crosswire-setup.exe";

/// The installer copy next to `exe` (the running app), if the installer left one.
pub fn installer_copy(exe: &Path) -> Option<PathBuf> {
    let p = exe.parent()?.join(INSTALLER_COPY);
    p.is_file().then_some(p)
}

/// Default folder for installers received from the other PC.
pub fn download_dir() -> PathBuf {
    std::env::temp_dir().join("Crosswire-update")
}

/// A random id for this PC (16 hex digits), kept by the app so a saved PC can tell when "the same name" is
/// a different computer.
pub fn new_device_id() -> String {
    use rand::RngExt;
    let n: u64 = rand::rng().random();
    format!("{n:016x}")
}

/// Is `id` something [`new_device_id`] could have made?
pub fn valid_device_id(id: &str) -> bool {
    id.len() == 16 && id.chars().all(|c| c.is_ascii_hexdigit())
}

/// Start a received installer (Windows asks for permission, as for any installer). Only files that
/// Crosswire saved in `dir` are started.
pub fn run_installer(path: &Path, dir: &Path) -> Result<()> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let inside = path
        .parent()
        .zip(Some(dir))
        .is_some_and(|(p, d)| p.canonicalize().ok() == d.canonicalize().ok());
    if !inside || !name.starts_with("Crosswire_") || !name.ends_with("_x64-setup.exe") || !path.is_file() {
        bail!("that is not an update Crosswire received");
    }
    let result = Launch {
        file: path,
        // The person already pressed Install: only a progress bar, keep what is there, open Crosswire again after.
        args: "/P /UPDATE /R",
        folder: dir,
        as_admin: false,
        show_window: true,
    }
    .start();
    match result {
        Ok(()) => Ok(()),
        Err(LaunchError::Declined) => bail!("The update was not installed: Windows' permission prompt was declined."),
        Err(e) => bail!("Could not start the update: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_ids() {
        let a = new_device_id();
        assert!(valid_device_id(&a), "{a}");
        assert_ne!(a, new_device_id());
        assert!(!valid_device_id("xyz"));
        assert!(!valid_device_id("0123456789abcdeg"));
    }

    #[test]
    fn only_received_installers_are_started() {
        let dir = std::env::temp_dir().join(format!("crosswire-run-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let other = dir.join("notepad.exe");
        std::fs::write(&other, b"x").unwrap();
        assert!(run_installer(&other, &dir).is_err());
        assert!(run_installer(Path::new("C:\\Windows\\notepad.exe"), &dir).is_err());
        let missing = dir.join("Crosswire_0.6.0_x64-setup.exe");
        assert!(run_installer(&missing, &dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
