//! "Follow the window in front": which connected PC's window (a VM or a remote desktop) the user is working in.
//!
//! The app asks [`foreground`] a few times a second and hands the answer to [`match_window`] with the connected
//! PCs. A PC matches when the user linked it to that window (by picking it once), or when the window belongs to a
//! VM or remote-desktop viewer and its title names the PC. Titles are only compared in memory; nothing is logged.

/// The window in front: its process's exe ("vmconnect.exe"), its title, and its process id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Foreground {
    pub pid: u32,
    pub exe: String,
    pub title: String,
}

/// The window the user is working in, if Windows says (none while the lock screen or a secure desktop is up).
pub fn foreground() -> Option<Foreground> {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId};
    // SAFETY: plain queries on a window handle Windows gave us; the buffer and its length describe valid memory.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let mut buf = [0u16; 512];
        let n = GetWindowTextW(hwnd, &mut buf).max(0) as usize;
        Some(Foreground {
            pid,
            exe: crate::audio::process_exe(pid).unwrap_or_default(),
            title: String::from_utf16_lossy(&buf[..n]),
        })
    }
}

/// Programs that show another computer's screen [I]: Hyper-V's Virtual Machine Connection, VMware Workstation,
/// Player and Remote Console, VirtualBox, Remote Desktop Connection, the Windows App / Remote Desktop client, and
/// Citrix Workspace. Their window titles usually carry the VM's or computer's name.
const VIEWERS: [&str; 9] = [
    "vmconnect.exe",
    "vmware.exe",
    "vmplayer.exe",
    "vmrc.exe",
    "virtualboxvm.exe",
    "mstsc.exe",
    "msrdc.exe",
    "wfica32.exe",
    "cdviewer.exe",
];

/// Is `exe` a program that shows a VM or a remote PC?
pub fn is_viewer(exe: &str) -> bool {
    VIEWERS.iter().any(|v| v.eq_ignore_ascii_case(exe))
}

/// A connected PC: its name, and the title of the window the user linked to it, if any.
#[derive(Debug, Clone, Copy)]
pub struct Candidate<'a> {
    pub peer: &'a str,
    pub link: Option<&'a str>,
}

/// Which candidate the window in front belongs to: one linked to this exact title (letter case ignored) first,
/// else, for a VM or remote-desktop viewer, one whose name appears in the title as a whole word.
pub fn match_window(window: &Foreground, candidates: &[Candidate]) -> Option<usize> {
    let title = window.title.trim();
    if title.is_empty() {
        return None;
    }
    if let Some(i) = candidates
        .iter()
        .position(|c| c.link.is_some_and(|l| l.trim().eq_ignore_ascii_case(title)))
    {
        return Some(i);
    }
    if !is_viewer(&window.exe) {
        return None;
    }
    let lower = title.to_lowercase();
    candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| c.peer.chars().count() >= 2 && contains_word(&lower, &c.peer.to_lowercase()))
        // "LAB" and "LAB-2" both appear in "LAB-2 on HOST": the longer name is the one meant.
        .max_by_key(|(_, c)| c.peer.len())
        .map(|(i, _)| i)
}

/// `word` occurs in `text` with no letter, digit, `-` or `_` right before or after it.
fn contains_word(text: &str, word: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || c == '-' || c == '_';
    text.match_indices(word).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + word.len()..].chars().next();
        !before.is_some_and(part) && !after.is_some_and(part)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(exe: &str, title: &str) -> Foreground {
        Foreground {
            pid: 1,
            exe: exe.into(),
            title: title.into(),
        }
    }

    const PCS: [Candidate; 3] = [
        Candidate {
            peer: "LAB",
            link: None,
        },
        Candidate {
            peer: "LAB-2",
            link: None,
        },
        Candidate {
            peer: "DESKTOP-7Q2K",
            link: Some("Work VM on STUDIO-PC - Virtual Machine Connection"),
        },
    ];

    #[test]
    fn a_linked_window_matches_by_its_title() {
        let w = win("vmconnect.exe", "work vm on studio-pc - virtual machine connection");
        assert_eq!(match_window(&w, &PCS), Some(2));
        // Linked windows match in any program, a renamed window does not.
        assert_eq!(
            match_window(
                &win("notepad.exe", "Work VM on STUDIO-PC - Virtual Machine Connection"),
                &PCS
            ),
            Some(2)
        );
        assert_eq!(
            match_window(
                &win("vmconnect.exe", "Other VM on STUDIO-PC - Virtual Machine Connection"),
                &PCS
            ),
            None
        );
    }

    #[test]
    fn a_viewer_matches_by_the_name_in_its_title() {
        assert_eq!(
            match_window(
                &win("vmconnect.exe", "LAB on STUDIO-PC - Virtual Machine Connection"),
                &PCS
            ),
            Some(0)
        );
        assert_eq!(
            match_window(
                &win("VMConnect.exe", "LAB-2 on STUDIO-PC - Virtual Machine Connection"),
                &PCS
            ),
            Some(1)
        );
        assert_eq!(
            match_window(&win("mstsc.exe", "lab - Remote Desktop Connection"), &PCS),
            Some(0)
        );
        assert_eq!(
            match_window(&win("vmware.exe", "LAB-2 - VMware Workstation"), &PCS),
            Some(1)
        );
    }

    #[test]
    fn other_programs_and_partial_names_do_not_match() {
        assert_eq!(match_window(&win("msedge.exe", "LAB results - Edge"), &PCS), None);
        assert_eq!(match_window(&win("vmconnect.exe", "LABEL on STUDIO-PC"), &PCS), None);
        assert_eq!(match_window(&win("vmconnect.exe", "LAB-3 on STUDIO-PC"), &PCS), None);
        assert_eq!(match_window(&win("vmconnect.exe", ""), &PCS), None);
        assert_eq!(
            match_window(&win("vmconnect.exe", "x"), &[Candidate { peer: "X", link: None }]),
            None
        );
    }

    #[test]
    fn reads_the_window_in_front() {
        // A test runner may have no window in front; when there is one, its process id is real.
        if let Some(w) = foreground() {
            assert!(w.pid != 0 || w.title.is_empty());
        }
    }
}
