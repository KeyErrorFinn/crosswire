//! Things that travel over the control channel in pieces: the installer a PC hands to another one, and photos from
//! the phone. Both are checked piece by piece, with a limit on their size.

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;

use crate::wire::Message;

use super::pairing::Ctrl;

/// Largest installer accepted from a peer.
const MAX_UPDATE_BYTES: u64 = 256 * 1024 * 1024;
/// Largest photo accepted from a phone.
const MAX_PHOTO_BYTES: usize = 48 * 1024 * 1024;
/// Most pieces a photo may come in.
const MAX_PHOTO_PIECES: u32 = 4096;
/// Raw bytes per `UpdateChunk` (base64 makes it a third bigger, well inside the frame limit).
const UPDATE_CHUNK: usize = 96 * 1024;

/// Send our installer to the peer in pieces, then its hash.
pub(super) async fn send_installer(ctrl: &mut Ctrl, path: PathBuf) -> Result<()> {
    let data = tokio::task::spawn_blocking(move || std::fs::read(path)).await??;
    let total = data.len() as u64;
    for (i, piece) in data.chunks(UPDATE_CHUNK).enumerate() {
        ctrl.send(&Message::UpdateChunk {
            offset: (i * UPDATE_CHUNK) as u64,
            total,
            data: BASE64.encode(piece),
        })
        .await?;
    }
    ctrl.send(&Message::UpdateEnd {
        sha256: sha256_hex(&data),
    })
    .await
}

/// The peer's installer while it arrives. Nothing is accepted until [`IncomingUpdate::expect`] was called, which
/// happens when the person asks for the update.
pub(super) struct IncomingUpdate {
    dir: PathBuf,
    version: String,
    data: Option<Vec<u8>>,
    /// Progress is reported in steps of two percent.
    step: u64,
}

impl IncomingUpdate {
    pub(super) fn new(dir: PathBuf, peer_version: Option<&str>) -> Self {
        Self {
            dir,
            version: safe_version(peer_version.unwrap_or_default()),
            data: None,
            step: 0,
        }
    }

    pub(super) fn version(&self) -> &str {
        &self.version
    }

    pub(super) fn is_expected(&self) -> bool {
        self.data.is_some()
    }

    pub(super) fn expect(&mut self) {
        self.data = Some(Vec::new());
        self.step = 0;
    }

    /// Add a piece. Returns the bytes received so far when that is worth reporting; an error drops the update.
    pub(super) fn piece(&mut self, offset: u64, total: u64, data: &str) -> Result<Option<u64>> {
        let Some(mut buf) = self.data.take() else {
            return Ok(None); // not asked for: ignored
        };
        let piece = BASE64.decode(data)?;
        let received = buf.len() as u64;
        if total > MAX_UPDATE_BYTES || offset != received || received + piece.len() as u64 > total {
            bail!("a piece does not fit");
        }
        buf.extend_from_slice(&piece);
        let received = buf.len() as u64;
        self.data = Some(buf);
        let step = received * 50 / total.max(1);
        let report = step != self.step;
        self.step = step;
        Ok(report.then_some(received))
    }

    /// The last piece is here: check the installer against the hash the peer sent and save it. Returns its path, or
    /// `None` if no update was asked for.
    pub(super) async fn finish(&mut self, sha256: &str) -> Option<Result<String>> {
        let data = self.data.take()?;
        Some(save_installer(data, sha256, &self.dir, &self.version).await)
    }
}

async fn save_installer(data: Vec<u8>, sha256: &str, dir: &Path, version: &str) -> Result<String> {
    if !sha256.eq_ignore_ascii_case(&sha256_hex(&data)) {
        bail!("it did not arrive intact");
    }
    let dir = dir.to_path_buf();
    let name = format!(
        "Crosswire_{}_x64-setup.exe",
        if version.is_empty() { "new" } else { version }
    );
    tokio::task::spawn_blocking(move || -> Result<String> {
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(name);
        std::fs::write(&path, data)?;
        Ok(path.display().to_string())
    })
    .await?
}

/// A photo from the phone while it arrives.
#[derive(Default)]
pub(super) struct IncomingPhoto {
    /// Pieces announced, pieces received, and the bytes so far.
    part: Option<(u32, u32, Vec<u8>)>,
}

impl IncomingPhoto {
    /// Add a piece; returns the whole photo with the last one. A piece that does not fit drops the photo.
    pub(super) fn piece(&mut self, index: u32, count: u32, data: &str) -> Option<Vec<u8>> {
        let (announced, next, mut buf) = if index == 0 {
            (count, 0, Vec::new())
        } else {
            self.part.take()?
        };
        let piece = BASE64.decode(data).ok()?;
        let fits = count == announced
            && index == next
            && index < count
            && count <= MAX_PHOTO_PIECES
            && buf.len() + piece.len() <= MAX_PHOTO_BYTES;
        if !fits {
            self.part = None;
            return None;
        }
        buf.extend_from_slice(&piece);
        if index + 1 == count {
            self.part = None;
            return Some(buf);
        }
        self.part = Some((count, index + 1, buf));
        None
    }
}

/// Only digits and dots of a version, for a file name.
fn safe_version(v: &str) -> String {
    v.chars().filter(|c| c.is_ascii_digit() || *c == '.').take(20).collect()
}

fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_pieces_must_be_asked_for_and_fit() {
        let mut u = IncomingUpdate::new(PathBuf::new(), Some("0.7.0"));
        let piece = BASE64.encode([1u8; 10]);
        assert!(matches!(u.piece(0, 20, &piece), Ok(None)));
        assert!(!u.is_expected(), "nothing is kept that was not asked for");

        u.expect();
        assert_eq!(u.piece(0, 20, &piece).unwrap(), Some(10));
        assert!(u.piece(5, 20, &piece).is_err(), "wrong place");
        assert!(!u.is_expected(), "a damaged update is dropped");

        u.expect();
        assert!(u.piece(0, 5, &piece).is_err(), "more than announced");
        u.expect();
        assert!(u.piece(0, MAX_UPDATE_BYTES + 1, &piece).is_err(), "too large");
        u.expect();
        assert!(u.piece(0, 20, "not base64!").is_err());
    }

    #[test]
    fn photo_pieces_come_in_order() {
        let (a, b) = (BASE64.encode(b"one "), BASE64.encode(b"two"));
        let mut p = IncomingPhoto::default();
        assert!(p.piece(0, 2, &a).is_none());
        assert_eq!(p.piece(1, 2, &b).as_deref(), Some(&b"one two"[..]));
        // Out of order, repeated, or never started.
        assert!(p.piece(1, 2, &b).is_none());
        assert!(p.piece(0, 3, &a).is_none());
        assert!(p.piece(2, 3, &b).is_none());
        assert!(p.piece(1, 3, &b).is_none(), "the photo was dropped");
        assert!(p.piece(0, 0, &a).is_none());
        // A single piece is a whole photo.
        assert_eq!(p.piece(0, 1, &a).as_deref(), Some(&b"one "[..]));
    }

    #[test]
    fn safe_version_keeps_only_digits_and_dots() {
        assert_eq!(safe_version("0.6.0"), "0.6.0");
        assert_eq!(safe_version("..\\evil/0.6"), "..0.6");
        assert_eq!(safe_version(""), "");
    }

    #[tokio::test]
    async fn received_installer_is_checked_before_saving() {
        let dir = std::env::temp_dir().join(format!("crosswire-update-test-{}", std::process::id()));
        let data = b"MZ pretend installer".to_vec();
        let good = sha256_hex(&data);
        let path = save_installer(data.clone(), &good, &dir, "0.6.0").await.unwrap();
        assert!(path.ends_with("Crosswire_0.6.0_x64-setup.exe"), "{path}");
        assert_eq!(std::fs::read(&path).unwrap(), data);
        let bad = save_installer(data, &"0".repeat(64), &dir, "0.6.1").await;
        assert!(bad.is_err());
        assert!(!dir.join("Crosswire_0.6.1_x64-setup.exe").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
