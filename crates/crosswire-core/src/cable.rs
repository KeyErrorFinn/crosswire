//! VB-CABLE, VB-Audio's free virtual audio cable ("CABLE Input" plays into "CABLE Output", which apps can use as a
//! microphone). The installer ships VB-Audio's driver package unchanged next to the app; when the person asks for it,
//! the app starts VB-Audio's own setup program from that folder, which shows its own window and VB-Audio's name.
//!
//! VB-Audio allows shipping the package as is with another app, as long as people can tell it is theirs and can
//! donate (vb-audio.com/Services/licensing.htm; the interface says so next to the button).

use std::path::Path;

use anyhow::{bail, Result};

use crate::elevate::{Launch, LaunchError};

/// The package's setup program for 64-bit Windows (its readme: "VBCABLE_Setup_x64.exe will install driver on 64 bit
/// O/S").
pub const SETUP_EXE: &str = "VBCABLE_Setup_x64.exe";

/// Does `dir` hold the package?
pub fn is_bundled(dir: &Path) -> bool {
    dir.join(SETUP_EXE).is_file()
}

/// Start VB-Audio's setup from `dir` as administrator (one Windows permission prompt) and wait until its window is
/// closed. Whether the cable was installed shows in the device list afterwards; the setup's exit code is not
/// documented, so it is not used.
pub fn run_setup(dir: &Path) -> Result<()> {
    let result = Launch {
        file: &dir.join(SETUP_EXE),
        args: "",
        folder: dir, // the readme says to start the setup from the package's folder
        as_admin: true,
        show_window: true,
    }
    .run(None);
    match result {
        Ok(_) => Ok(()),
        Err(LaunchError::Declined) => bail!("VB-CABLE was not installed: Windows' permission prompt was declined."),
        Err(e) => bail!("Could not start VB-CABLE's setup: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_package_only_where_the_setup_is() {
        let dir = std::env::temp_dir().join(format!("crosswire-cable-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!is_bundled(&dir));
        std::fs::write(dir.join(SETUP_EXE), b"").unwrap();
        assert!(is_bundled(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
