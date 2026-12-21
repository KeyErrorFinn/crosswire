//! VB-CABLE, VB-Audio's free virtual audio cable ("CABLE Input" plays into "CABLE Output", which apps can use as a
//! microphone). The installer ships VB-Audio's driver package unchanged next to the app; when the person asks for it,
//! the app starts VB-Audio's own setup program from that folder, which shows its own window and VB-Audio's name.
//!
//! VB-Audio allows shipping the package as is with another app, as long as people can tell it is theirs and can
//! donate (vb-audio.com/Services/licensing.htm; the interface says so next to the button).

use std::path::Path;

use anyhow::{anyhow, Result};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{WaitForSingleObject, INFINITE};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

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
    let exe = HSTRING::from(dir.join(SETUP_EXE).as_os_str());
    // The readme says to start the setup from the package's folder.
    let folder = HSTRING::from(dir.as_os_str());
    unsafe {
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(exe.as_ptr()),
            lpDirectory: PCWSTR(folder.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        ShellExecuteExW(&mut info).map_err(|e| {
            // 1223 = the user pressed "No" on the permission prompt.
            if e.code().0 as u32 == 0x8007_04C7 {
                anyhow!("VB-CABLE was not installed: Windows' permission prompt was declined.")
            } else {
                anyhow!("Could not start VB-CABLE's setup: {e}")
            }
        })?;
        if !info.hProcess.is_invalid() {
            WaitForSingleObject(info.hProcess, INFINITE);
            let _ = CloseHandle(info.hProcess);
        }
    }
    Ok(())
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
