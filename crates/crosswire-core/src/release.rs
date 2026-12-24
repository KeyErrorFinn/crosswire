//! Is there a newer Crosswire? Asks GitHub's public release API for the newest release.
//!
//! This is the app's only call to the internet. It runs when Crosswire starts, unless that is switched off in Settings,
//! and when the person presses "Check now". It is one plain HTTPS GET without an identifier or a body. Nothing is
//! downloaded: the person opens the release page and gets the installer there.

use std::ffi::c_void;
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use windows::core::{w, PCWSTR};
use windows::Win32::Networking::WinHttp::*;

use crate::elevate::{system_dir, Launch};

/// The pages the person is sent to. Fixed here, so that no answer from outside decides what is opened.
const PAGE: &str = "https://github.com/KeyErrorFinn/crosswire/releases/latest";
const WEBSITE: &str = env!("CARGO_PKG_HOMEPAGE");
/// An answer longer than this is not one we read.
const MAX_ANSWER: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Newest {
    /// The newest release, without the leading `v`.
    pub version: String,
    /// It is newer than the running app.
    pub newer: bool,
}

/// Ask GitHub for the newest release. Blocks for up to some seconds.
pub fn check() -> Result<Newest> {
    let body = get().context("Could not reach GitHub to look for a newer version")?;
    read_answer(&body, env!("CARGO_PKG_VERSION")).ok_or_else(|| anyhow!("GitHub's answer was not a Crosswire release"))
}

/// Open the newest release's page in the browser.
pub fn open_page() -> Result<()> {
    open(PAGE)
}

/// Open Crosswire's website in the browser.
pub fn open_website() -> Result<()> {
    open(WEBSITE)
}

fn open(page: &'static str) -> Result<()> {
    Launch {
        file: Path::new(page),
        args: "",
        folder: &system_dir(),
        as_admin: false,
        show_window: true,
    }
    .start()
    .map_err(|e| anyhow!("Could not open the browser: {e}"))
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

/// `1.2.3` or `v1.2.3` as numbers. Anything else, a pre-release suffix included, is not a version we compare.
fn parse_version(text: &str) -> Option<[u32; 3]> {
    let mut parts = text.strip_prefix('v').unwrap_or(text).split('.');
    let mut next = || parts.next()?.parse().ok();
    let version = [next()?, next()?, next()?];
    parts.next().is_none().then_some(version)
}

fn read_answer(body: &[u8], running: &str) -> Option<Newest> {
    let release: Release = serde_json::from_slice(body).ok()?;
    if release.draft || release.prerelease {
        return None;
    }
    let newest = parse_version(&release.tag_name)?;
    let [a, b, c] = newest;
    Some(Newest {
        version: format!("{a}.{b}.{c}"),
        newer: newest > parse_version(running)?,
    })
}

/// Closes a WinHTTP handle.
struct Handle(*mut c_void);

impl Handle {
    fn new(h: *mut c_void) -> Result<Self> {
        if h.is_null() {
            return Err(windows::core::Error::from_thread().into());
        }
        Ok(Self(h))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle came from WinHTTP and is closed once.
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

/// Windows' own HTTP client, so the system's proxy settings and certificates apply.
fn get() -> Result<Vec<u8>> {
    // SAFETY: every handle and buffer outlives the calls that use it; handles are dropped in reverse order.
    unsafe {
        // GitHub wants a user agent. It names the app and nothing about the person or the PC.
        let session = Handle::new(WinHttpOpen(
            w!("Crosswire"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ))?;
        WinHttpSetTimeouts(session.0, 5000, 5000, 5000, 5000)?;
        let host = w!("api.github.com");
        let connection = Handle::new(WinHttpConnect(session.0, host, INTERNET_DEFAULT_HTTPS_PORT, 0))?;
        let request = Handle::new(WinHttpOpenRequest(
            connection.0,
            w!("GET"),
            w!("/repos/KeyErrorFinn/crosswire/releases/latest"),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        let headers: Vec<u16> = "Accept: application/vnd.github+json".encode_utf16().collect();
        WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())?;
        let (mut status, mut size) = (0u32, size_of::<u32>() as u32);
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut size,
            std::ptr::null_mut(),
        )?;
        if status != 200 {
            bail!("it answered with status {status}");
        }
        let mut body = Vec::new();
        let mut part = [0u8; 8192];
        loop {
            let mut read = 0u32;
            WinHttpReadData(
                request.0,
                part.as_mut_ptr() as *mut c_void,
                part.len() as u32,
                &mut read,
            )?;
            if read == 0 {
                return Ok(body);
            }
            body.extend_from_slice(&part[..read as usize]);
            if body.len() > MAX_ANSWER {
                bail!("its answer is too long");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(tag: &str, prerelease: bool) -> Vec<u8> {
        format!(r#"{{"tag_name":"{tag}","draft":false,"prerelease":{prerelease},"assets":[]}}"#).into_bytes()
    }

    #[test]
    fn the_website_is_set() {
        // It comes from `homepage` in Cargo.toml; without one, Windows would open a folder instead of the browser.
        assert!(WEBSITE.starts_with("https://"), "{WEBSITE:?}");
    }

    #[test]
    fn versions_compare_as_numbers() {
        let newer = |tag, running| read_answer(&answer(tag, false), running).unwrap().newer;
        assert!(newer("v0.10.0", "0.9.9"));
        assert!(newer("v0.6.4", "0.6.3"));
        assert!(!newer("v0.6.3", "0.6.3"));
        assert!(!newer("v0.6.2", "0.6.3"));
    }

    #[test]
    fn only_a_finished_release_counts() {
        assert_eq!(read_answer(&answer("v9.0.0", true), "0.6.3"), None);
        assert_eq!(read_answer(&answer("v9.0.0-rc1", false), "0.6.3"), None);
        assert_eq!(read_answer(&answer("<b>9</b>", false), "0.6.3"), None);
        assert_eq!(read_answer(b"not json", "0.6.3"), None);
    }

    #[test]
    #[ignore = "asks GitHub"]
    fn github_answers() {
        println!("{:?}", check().unwrap());
    }
}
