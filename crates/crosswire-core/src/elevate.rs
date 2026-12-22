//! Starting other programs through the Windows shell, mostly as administrator (one permission prompt).
//!
//! Windows' own tools are always started by their full path. A bare name would also be looked for next to the running
//! program and in the current folder, where somebody could have put another program of that name.

use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, WAIT_OBJECT_0};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};

#[derive(Debug)]
pub enum LaunchError {
    /// The person said no to Windows' permission prompt.
    Declined,
    TimedOut,
    Failed(windows::core::Error),
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LaunchError::Declined => write!(f, "Windows' permission prompt was declined"),
            LaunchError::TimedOut => write!(f, "it took too long"),
            LaunchError::Failed(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for LaunchError {}

/// A program to start.
pub struct Launch<'a> {
    pub file: &'a Path,
    pub args: &'a str,
    /// Folder it starts in.
    pub folder: &'a Path,
    /// Ask for administrator rights. (An installer asks by itself.)
    pub as_admin: bool,
    pub show_window: bool,
}

impl Launch<'_> {
    /// Start it and leave it to itself.
    pub fn start(&self) -> Result<(), LaunchError> {
        self.execute().map(drop)
    }

    /// Start it, wait for it to end (`None`: as long as it takes) and return its exit code. `None` if Windows started
    /// it without telling us its process.
    pub fn run(&self, limit: Option<Duration>) -> Result<Option<u32>, LaunchError> {
        let Some(process) = self.execute()? else {
            return Ok(None);
        };
        let limit = limit.map_or(INFINITE, |d| d.as_millis().min(INFINITE as u128 - 1) as u32);
        let mut code = 1u32;
        // SAFETY: the handle is valid until `process` is dropped.
        unsafe {
            if WaitForSingleObject(process.0, limit) != WAIT_OBJECT_0 {
                return Err(LaunchError::TimedOut);
            }
            GetExitCodeProcess(process.0, &mut code).map_err(LaunchError::Failed)?;
        }
        Ok(Some(code))
    }

    fn execute(&self) -> Result<Option<Process>, LaunchError> {
        let file = HSTRING::from(self.file.as_os_str());
        let args = HSTRING::from(self.args);
        let folder = HSTRING::from(self.folder.as_os_str());
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: if self.as_admin { w!("runas") } else { w!("open") },
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            lpDirectory: PCWSTR(folder.as_ptr()),
            nShow: if self.show_window { SW_SHOWNORMAL.0 } else { SW_HIDE.0 },
            ..Default::default()
        };
        // SAFETY: the strings outlive the call.
        unsafe { ShellExecuteExW(&mut info) }.map_err(|e| {
            if e.code() == ERROR_CANCELLED.to_hresult() {
                LaunchError::Declined
            } else {
                LaunchError::Failed(e)
            }
        })?;
        Ok((!info.hProcess.is_invalid()).then_some(Process(info.hProcess)))
    }
}

struct Process(windows::Win32::Foundation::HANDLE);

impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: ShellExecuteExW handed us this handle to close.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// `C:\Windows\System32`.
pub fn system_dir() -> PathBuf {
    let mut buf = [0u16; 260];
    // SAFETY: the length goes along with the buffer.
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    if n == 0 || n > buf.len() {
        return PathBuf::from(r"C:\Windows\System32");
    }
    PathBuf::from(String::from_utf16_lossy(&buf[..n]))
}

/// One of Windows' command-line tools (like `reg.exe`), by its full path and without a console window.
pub fn system_tool(name: &str) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let dir = system_dir();
    let mut cmd = std::process::Command::new(dir.join(name));
    cmd.current_dir(dir).creation_flags(CREATE_NO_WINDOW);
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_tools_are_found_by_full_path() {
        for tool in ["reg.exe", "icacls.exe", "netsh.exe", "cmd.exe"] {
            assert!(system_dir().join(tool).is_file(), "{tool}");
        }
        assert!(system_tool("cmd.exe")
            .args(["/c", "exit 0"])
            .status()
            .unwrap()
            .success());
    }

    #[test]
    fn a_program_is_run_and_its_exit_code_comes_back() {
        let dir = system_dir();
        let cmd = dir.join("cmd.exe");
        let launch = Launch {
            file: &cmd,
            args: "/c exit 7",
            folder: &dir,
            as_admin: false,
            show_window: false,
        };
        assert_eq!(launch.run(Some(Duration::from_secs(20))).unwrap(), Some(7));
    }
}
