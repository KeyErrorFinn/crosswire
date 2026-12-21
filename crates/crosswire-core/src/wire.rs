//! Signaling wire protocol: PIN-authenticated, encrypted TCP control channel.
//!
//! 1. Both sides run a symmetric SPAKE2 exchange keyed by the PIN shown on the listening device.
//!    A passive eavesdropper or an active attacker without the PIN learns nothing usable, and
//!    each connection allows exactly one PIN guess (the listener enforces an attempt limit).
//! 2. The resulting 32-byte key protects every further message with ChaCha20-Poly1305
//!    (direction-separated nonces). A wrong PIN shows up as a decryption failure on the first
//!    message, which doubles as key confirmation.
//! 3. WebRTC offers/answers travel inside this channel, so the DTLS fingerprints in the SDP are
//!    authenticated by the PIN: nobody on the LAN can splice themselves into the media path.

use anyhow::{anyhow, bail, Context, Result};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use serde::{Deserialize, Serialize};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const PROTOCOL_VERSION: u32 = 3;
const MAX_FRAME: usize = 256 * 1024;
const SPAKE_ID: &[u8] = b"crosswire/v1";

/// What a peer does with audio in this session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Captures this PC's audio output and sends it.
    Send,
    /// Receives audio and plays it on a local output device (e.g. headphones).
    Play,
}

impl Role {
    pub fn opposite(self) -> Role {
        match self {
            Role::Send => Role::Play,
            Role::Play => Role::Send,
        }
    }
}

/// The kinds of audio stream a session can carry. Declaration order is the m-line order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamKind {
    /// What an output device is playing (headphones), captured via loopback / played on an output.
    SystemAudio,
    /// A microphone, captured from an input device / played into an output (e.g. a virtual cable).
    Microphone,
    /// A webcam, captured on the sending PC and shown on the playing PC as a virtual camera.
    Camera,
}

/// "On this device I will `role` this stream kind."
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamIntent {
    pub kind: StreamKind,
    pub role: Role,
}

/// Streams that will actually run: kinds both sides declared with opposite roles, in m-line order.
/// The result is from the *local* point of view (`role` is what we do).
pub fn negotiate(local: &[StreamIntent], peer: &[StreamIntent]) -> Vec<StreamIntent> {
    let mut out: Vec<StreamIntent> = local
        .iter()
        .filter(|l| peer.iter().any(|p| p.kind == l.kind && p.role == l.role.opposite()))
        .copied()
        .collect();
    out.sort_by_key(|i| i.kind);
    out.dedup_by_key(|i| i.kind);
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    Hello {
        version: u32,
        name: String,
        streams: Vec<StreamIntent>,
        /// Optional extras this side understands (see [`FEATURE_LATENCY`]). Older apps and the phone page
        /// leave it out, and they ignore it when we send it, so it needs no new protocol version.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        features: Vec<String>,
    },
    /// `kinds` lists the streams in m-line order so the answering side can map them.
    Offer {
        sdp: String,
        kinds: Vec<StreamKind>,
    },
    Answer {
        sdp: String,
    },
    Error {
        message: String,
    },
    Bye,
    /// Delay readings for one stream, about once a second (only sent to a peer that listed
    /// [`FEATURE_LATENCY`]). The sending side reports how long its capture and encoding take; the
    /// playing side reports the whole delay it worked out, so both ends can show it.
    Latency {
        kind: StreamKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capture_ms: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total_ms: Option<f32>,
    },
}

/// In `Hello.features`: this side sends and understands [`Message::Latency`].
pub const FEATURE_LATENCY: &str = "latency";

/// The extras this build understands, for `Hello.features`.
pub fn our_features() -> Vec<String> {
    vec![FEATURE_LATENCY.to_string()]
}

pub struct SecureChannel<S> {
    io: S,
    cipher: ChaCha20Poly1305,
    /// 0 for the listening side, 1 for the connecting side; keeps nonces of both directions disjoint.
    dir: u8,
    send_ctr: u64,
    recv_ctr: u64,
    /// Bytes read but not yet a whole frame. [`SecureChannel::recv`] keeps them here so it can be cancelled (in a
    /// `select!`) between reads without losing part of a frame.
    rbuf: Vec<u8>,
}

fn nonce(dir: u8, ctr: u64) -> Nonce {
    let mut n = [0u8; 12];
    n[0] = dir;
    n[4..].copy_from_slice(&ctr.to_be_bytes());
    Nonce::from(n)
}

async fn write_frame<S: AsyncWrite + Unpin>(io: &mut S, data: &[u8]) -> Result<()> {
    if data.len() > MAX_FRAME {
        bail!("frame too large");
    }
    io.write_all(&(data.len() as u32).to_be_bytes()).await?;
    io.write_all(data).await?;
    io.flush().await?;
    Ok(())
}

async fn read_frame<S: AsyncRead + Unpin>(io: &mut S) -> Result<Vec<u8>> {
    let mut len = [0u8; 4];
    io.read_exact(&mut len).await.context("connection closed")?;
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_FRAME {
        bail!("peer sent an oversized frame");
    }
    let mut buf = vec![0u8; len];
    io.read_exact(&mut buf).await.context("connection closed")?;
    Ok(buf)
}

impl<S: AsyncRead + AsyncWrite + Unpin> SecureChannel<S> {
    /// Run the PIN-based key exchange. `is_listener` must be true on exactly one side.
    pub async fn establish(mut io: S, pin: &str, is_listener: bool) -> Result<Self> {
        let (state, outbound) =
            Spake2::<Ed25519Group>::start_symmetric(&Password::new(pin.as_bytes()), &Identity::new(SPAKE_ID));
        // Both directions are small; writing first on both sides cannot deadlock.
        write_frame(&mut io, &outbound).await?;
        let inbound = read_frame(&mut io).await?;
        let key = state.finish(&inbound).map_err(|e| anyhow!("pairing failed: {e:?}"))?;
        let cipher = ChaCha20Poly1305::new_from_slice(&key).map_err(|_| anyhow!("bad key length {}", key.len()))?;
        Ok(Self {
            io,
            cipher,
            dir: if is_listener { 0 } else { 1 },
            send_ctr: 0,
            recv_ctr: 0,
            rbuf: Vec::new(),
        })
    }

    pub async fn send(&mut self, msg: &Message) -> Result<()> {
        let plain = serde_json::to_vec(msg)?;
        let ct = self
            .cipher
            .encrypt(&nonce(self.dir, self.send_ctr), plain.as_slice())
            .map_err(|_| anyhow!("encrypt failed"))?;
        self.send_ctr += 1;
        write_frame(&mut self.io, &ct).await
    }

    /// Receive and authenticate one message. A wrong PIN fails here.
    /// Cancel-safe: if the future is dropped before it returns, no bytes are lost and the next call carries on.
    pub async fn recv(&mut self) -> Result<Message> {
        let ct = self.next_frame().await?;
        let plain = self
            .cipher
            .decrypt(&nonce(self.dir ^ 1, self.recv_ctr), ct.as_slice())
            .map_err(|_| anyhow!("wrong PIN or corrupted message"))?;
        self.recv_ctr += 1;
        Ok(serde_json::from_slice(&plain)?)
    }

    /// The next length-prefixed frame. Only `read` (which takes nothing from the stream unless it completes) is
    /// awaited, and the buffer changes only after it completes, so dropping this future is harmless.
    async fn next_frame(&mut self) -> Result<Vec<u8>> {
        loop {
            if self.rbuf.len() >= 4 {
                let len = u32::from_be_bytes([self.rbuf[0], self.rbuf[1], self.rbuf[2], self.rbuf[3]]) as usize;
                if len > MAX_FRAME {
                    bail!("peer sent an oversized frame");
                }
                if self.rbuf.len() >= 4 + len {
                    let frame = self.rbuf[4..4 + len].to_vec();
                    self.rbuf.drain(..4 + len);
                    return Ok(frame);
                }
            }
            let mut chunk = [0u8; 4096];
            let n = self.io.read(&mut chunk).await.context("connection closed")?;
            if n == 0 {
                bail!("connection closed");
            }
            self.rbuf.extend_from_slice(&chunk[..n]);
        }
    }

    /// Split into an independent writer/reader pair is not needed yet; expose the raw
    /// stream closing for graceful shutdown.
    pub async fn shutdown(&mut self) {
        let _ = self.io.shutdown().await;
    }
}

/// Random numeric PIN, e.g. "482913".
pub fn generate_pin() -> String {
    use rand::RngExt;
    let n: u32 = rand::rng().random_range(0..1_000_000);
    format!("{n:06}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    #[tokio::test]
    async fn matching_pin_roundtrip() {
        let (a, b) = duplex(4096);
        let (l, c) = tokio::join!(
            SecureChannel::establish(a, "123456", true),
            SecureChannel::establish(b, "123456", false)
        );
        let (mut l, mut c) = (l.unwrap(), c.unwrap());
        let streams = vec![StreamIntent {
            kind: StreamKind::SystemAudio,
            role: Role::Send,
        }];
        c.send(&Message::Hello {
            version: 2,
            name: "vm".into(),
            streams: streams.clone(),
            features: our_features(),
        })
        .await
        .unwrap();
        match l.recv().await.unwrap() {
            Message::Hello { streams: got, name, .. } => {
                assert_eq!(got, streams);
                assert_eq!(name, "vm");
            }
            m => panic!("unexpected {m:?}"),
        }
        l.send(&Message::Answer { sdp: "x".into() }).await.unwrap();
        assert!(matches!(c.recv().await.unwrap(), Message::Answer { .. }));
    }

    #[tokio::test]
    async fn wrong_pin_fails_on_first_message() {
        let (a, b) = duplex(4096);
        let (l, c) = tokio::join!(
            SecureChannel::establish(a, "123456", true),
            SecureChannel::establish(b, "654321", false)
        );
        let (mut l, mut c) = (l.unwrap(), c.unwrap()); // SPAKE2 itself completes...
        c.send(&Message::Bye).await.unwrap();
        assert!(l.recv().await.is_err()); // ...but nothing decrypts
    }

    // The session's control loop waits for a message and for its own outgoing ones in one `select!`, so a
    // receive can be dropped halfway through a frame; the rest must still arrive as one message.
    #[tokio::test]
    async fn a_cancelled_receive_loses_nothing() {
        let (a, b) = duplex(4096);
        let (l, c) = tokio::join!(
            SecureChannel::establish(a, "222222", true),
            SecureChannel::establish(b, "222222", false)
        );
        let (mut l, mut c) = (l.unwrap(), c.unwrap());
        let plain = serde_json::to_vec(&Message::Bye).unwrap();
        let ct = c.cipher.encrypt(&nonce(c.dir, c.send_ctr), plain.as_slice()).unwrap();
        let mut frame = (ct.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(&ct);
        c.io.write_all(&frame[..6]).await.unwrap();
        let cut = tokio::time::timeout(std::time::Duration::from_millis(50), l.recv()).await;
        assert!(cut.is_err(), "a half frame must not be a message");
        c.io.write_all(&frame[6..]).await.unwrap();
        assert!(matches!(l.recv().await.unwrap(), Message::Bye));
    }

    #[tokio::test]
    async fn tampering_and_replay_are_rejected() {
        let (a, b) = duplex(4096);
        let (l, c) = tokio::join!(
            SecureChannel::establish(a, "111111", true),
            SecureChannel::establish(b, "111111", false)
        );
        let (mut l, mut c) = (l.unwrap(), c.unwrap());
        // A message encrypted for the wrong counter is not accepted.
        c.send_ctr = 5;
        c.send(&Message::Bye).await.unwrap();
        assert!(l.recv().await.is_err());
    }

    /// A hello from an app that predates `features` (or from the phone page) still parses, and ours parses
    /// in a reader that does not know the field.
    #[test]
    fn hello_features_are_optional_both_ways() {
        let old = r#"{"type":"hello","version":3,"name":"STUDIO-PC","streams":[]}"#;
        match serde_json::from_str::<Message>(old).unwrap() {
            Message::Hello { features, .. } => assert!(features.is_empty()),
            m => panic!("unexpected {m:?}"),
        }
        #[derive(Deserialize)]
        #[serde(tag = "type", rename_all = "snake_case")]
        #[allow(dead_code)]
        enum OldMessage {
            Hello {
                version: u32,
                name: String,
                streams: Vec<StreamIntent>,
            },
        }
        let ours = serde_json::to_string(&Message::Hello {
            version: PROTOCOL_VERSION,
            name: "STUDIO-PC".into(),
            streams: vec![],
            features: our_features(),
        })
        .unwrap();
        assert!(ours.contains("\"latency\""), "{ours}");
        assert!(serde_json::from_str::<OldMessage>(&ours).is_ok());
    }

    fn intent(kind: StreamKind, role: Role) -> StreamIntent {
        StreamIntent { kind, role }
    }

    #[test]
    fn negotiate_pairs_opposite_roles_per_kind() {
        use StreamKind::*;
        // VM: sends system audio, plays the mic. Host: plays system audio, sends the mic.
        let vm = [intent(Microphone, Role::Play), intent(SystemAudio, Role::Send)];
        let host = [intent(SystemAudio, Role::Play), intent(Microphone, Role::Send)];
        let on_vm = negotiate(&vm, &host);
        let on_host = negotiate(&host, &vm);
        assert_eq!(
            on_vm,
            vec![intent(SystemAudio, Role::Send), intent(Microphone, Role::Play)]
        );
        assert_eq!(
            on_host,
            vec![intent(SystemAudio, Role::Play), intent(Microphone, Role::Send)]
        );
        // Both sides derive the same kind order (m-line order).
        assert_eq!(
            on_vm.iter().map(|i| i.kind).collect::<Vec<_>>(),
            on_host.iter().map(|i| i.kind).collect::<Vec<_>>()
        );
    }

    #[test]
    fn negotiate_drops_conflicts_and_unmatched() {
        use StreamKind::*;
        let a = [intent(SystemAudio, Role::Send), intent(Microphone, Role::Send)];
        let b = [intent(SystemAudio, Role::Send)]; // both send system audio: conflict
        assert!(negotiate(&a, &b).is_empty());
        let c = [intent(Microphone, Role::Play)];
        assert_eq!(negotiate(&a, &c), vec![intent(Microphone, Role::Send)]);
    }

    #[test]
    fn pin_format() {
        for _ in 0..100 {
            let p = generate_pin();
            assert_eq!(p.len(), 6);
            assert!(p.chars().all(|c| c.is_ascii_digit()));
        }
    }
}
