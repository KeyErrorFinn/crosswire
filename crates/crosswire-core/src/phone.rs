//! Pairing with the Android phone app.
//!
//! The phone's media runs through its own WebView (`RTCPeerConnection`, `getUserMedia`), which cannot
//! open the raw TCP + SPAKE2 channel the PCs use among themselves. So the phone talks to this PC
//! over a WebSocket instead, and the same negotiation messages ([`Message`]) travel through it:
//!
//! 1. The PC shows a QR code holding its address and a random 80-bit *pairing code*.
//! 2. The phone connects; the PC answers with `{"challenge": "<nonce>", "key": "<base64>"}`: a random nonce and the
//!    public half of a P-256 key made for this connection.
//! 3. The phone makes such a key too. Both work out the shared secret (ECDH) and from it, with the pairing code as the
//!    salt, one AES-256-GCM key per direction ([`session_keys`]).
//! 4. Every further message, in both directions, is one binary frame of encrypted JSON. Its nonce is the number of the
//!    message, which both sides count. The phone's first frame starts with its public key (65 bytes).
//!
//! Only somebody holding the code can produce or read a message, nothing can be replayed or reordered, and the DTLS
//! fingerprints inside the SDP offer/answer are protected with the rest, so a bystander on the LAN can neither join nor
//! splice themselves into the media path. The code is long enough that guessing it online (limited to a few tries) or
//! from a recording of the traffic is hopeless, and because of the keys made for each connection, a recording stays
//! unreadable even for somebody who learns the code later.
//!
//! Phone apps up to 1.0.1 don't know `key`. They send text frames, `{"m": "<json>", "mac": "<hex>"}`, where `mac` is
//! HMAC-SHA256 over `direction | nonce | sequence number | json`, keyed with the pairing code: nobody can change those,
//! but they can be read. This PC still talks to them, but takes no photos that way. A phone app that can encrypt says so
//! in its hello ([`FEATURE_ENCRYPTED`](crate::wire::FEATURE_ENCRYPTED)), so nobody can take `key` out of the greeting
//! unnoticed to make it fall back to this.

use std::net::IpAddr;

use aes_gcm::aead::Aead;
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{anyhow, bail, Context, Result};
use base64::prelude::{Engine as _, BASE64_STANDARD};
use futures_util::{SinkExt, StreamExt};
use hmac::{Hmac, KeyInit, Mac};
use p256::ecdh::{EphemeralSecret, SharedSecret};
use p256::elliptic_curve::Generate;
use p256::{PublicKey, Sec1Point};
use rand::RngExt;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::WebSocketStream;

use crate::wire::{Message, RecvError};

pub const PHONE_PORT: u16 = 47801;
const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// A fresh pairing code: 16 base32 characters (80 bits), shown as `ABCD-EFGH-IJKL-MNOP`.
pub fn new_code() -> String {
    let mut rng = rand::rng();
    (0..16)
        .map(|_| ALPHABET[rng.random_range(0..32usize)] as char)
        .collect()
}

/// Group a code for display.
pub fn display_code(code: &str) -> String {
    code.as_bytes()
        .chunks(4)
        .map(|c| std::str::from_utf8(c).unwrap_or(""))
        .collect::<Vec<_>>()
        .join("-")
}

/// Accept what a person might type: lower case, dashes, spaces.
pub fn normalize_code(code: &str) -> String {
    code.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// What the QR code contains. The phone app parses this.
pub fn pairing_url(addrs: &[String], port: u16, code: &str, name: &str) -> String {
    format!(
        "crosswire://pair?h={}&p={}&c={}&n={}",
        addrs.join(","),
        port,
        code,
        url_escape(name)
    )
}

fn url_escape(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The pairing URL as an SVG QR code.
pub fn qr_svg(data: &str) -> Result<String> {
    let code = qrcode::QrCode::new(data.as_bytes()).map_err(|e| anyhow!("qr code: {e}"))?;
    Ok(code
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(220, 220)
        .quiet_zone(true)
        .dark_color(qrcode::render::svg::Color("#000000"))
        .light_color(qrcode::render::svg::Color("#ffffff"))
        .build())
}

type HmacSha256 = Hmac<Sha256>;

fn mac_of(code: &str, dir: &str, nonce: &str, seq: u64, body: &str) -> HmacSha256 {
    let mut m = HmacSha256::new_from_slice(code.as_bytes()).expect("hmac accepts any key length");
    m.update(format!("{dir}|{nonce}|{seq}|").as_bytes());
    m.update(body.as_bytes());
    m
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    m: String,
    mac: String,
}

/// A P-256 public key as it travels: SEC1, uncompressed.
const PUBLIC_KEY: usize = 65;

fn public_bytes(secret: &EphemeralSecret) -> [u8; PUBLIC_KEY] {
    let mut out = [0u8; PUBLIC_KEY];
    out.copy_from_slice(Sec1Point::from(secret.public_key()).as_bytes());
    out
}

/// The keys of one connection: phone to PC, then PC to phone. HKDF-SHA256 over the shared secret, salted with the
/// pairing code and bound to everything both sides have seen of the greeting. `startEncryption` in phone-web/app.js does
/// the same.
fn session_keys(
    shared: &SharedSecret,
    code: &str,
    nonce: &str,
    pc_key: &[u8],
    phone_key: &[u8],
) -> (Aes256Gcm, Aes256Gcm) {
    let info = [b"crosswire phone 1|", nonce.as_bytes(), b"|", pc_key, phone_key].concat();
    let mut keys = [0u8; 64];
    shared
        .extract::<Sha256>(Some(code.as_bytes()))
        .expand(&info, &mut keys)
        .expect("HKDF gives up to 255 blocks");
    let key = |bytes| Aes256Gcm::new_from_slice(bytes).expect("half of 64 bytes is a 256-bit key");
    (key(&keys[..32]), key(&keys[32..]))
}

/// Each direction has its own key, so the number of the message is unique under it.
fn gcm_nonce(seq: u64) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[4..].copy_from_slice(&seq.to_be_bytes());
    n
}

fn seal(key: &Aes256Gcm, seq: u64, plain: &[u8]) -> Result<Vec<u8>> {
    key.encrypt(&Nonce::from(gcm_nonce(seq)), plain)
        .map_err(|_| anyhow!("encrypt failed"))
}

fn open(key: &Aes256Gcm, seq: u64, sealed: &[u8]) -> std::result::Result<Vec<u8>, RecvError> {
    key.decrypt(&Nonce::from(gcm_nonce(seq)), sealed)
        .map_err(|_| RecvError::NotAuthentic)
}

/// How the messages of one connection are protected. The phone's first one decides.
// One value exists per connection, so the size gap between the variants costs nothing worth a Box.
#[allow(clippy::large_enum_variant)]
enum Protection {
    Undecided(EphemeralSecret),
    /// A phone app up to 1.0.1: readable, but nobody can change it.
    Signed,
    Encrypted {
        from_phone: Aes256Gcm,
        to_phone: Aes256Gcm,
    },
}

/// A message as a phone app up to 1.0.1 sends it.
#[cfg(test)]
pub(crate) fn signed_by_phone(code: &str, nonce: &str, seq: u64, msg: &Message) -> String {
    let m = serde_json::to_string(msg).unwrap();
    let mac = to_hex(&mac_of(code, "p", nonce, seq, &m).finalize().into_bytes());
    serde_json::to_string(&Envelope { m, mac }).unwrap()
}

/// Largest message a phone may send. A photo piece is 192 KB, a third more as base64, wrapped in JSON; the
/// library's own limit of 64 MB would let anyone on the network make this PC buffer that much before pairing.
const MAX_MESSAGE: usize = 1024 * 1024;

/// The control channel to a phone: encrypted JSON messages over a WebSocket.
pub struct WsChannel {
    ws: WebSocketStream<TcpStream>,
    code: String,
    nonce: String,
    protection: Protection,
    send_seq: u64,
    recv_seq: u64,
}

impl WsChannel {
    /// Upgrade `stream` to a WebSocket and send the challenge. `code` is the normalised pairing code.
    pub async fn accept(stream: TcpStream, code: &str) -> Result<Self> {
        let limits = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE))
            .max_frame_size(Some(MAX_MESSAGE));
        let mut ws = tokio_tungstenite::accept_async_with_config(stream, Some(limits))
            .await
            .context("websocket upgrade")?;
        let mut raw = [0u8; 16];
        rand::rng().fill(&mut raw);
        let nonce = to_hex(&raw);
        let secret = EphemeralSecret::try_generate().map_err(|e| anyhow!("random numbers: {e}"))?;
        let key = BASE64_STANDARD.encode(public_bytes(&secret));
        ws.send(WsMessage::text(format!(r#"{{"challenge":"{nonce}","key":"{key}"}}"#)))
            .await
            .context("send challenge")?;
        Ok(Self {
            ws,
            code: code.to_string(),
            nonce,
            protection: Protection::Undecided(secret),
            send_seq: 0,
            recv_seq: 0,
        })
    }

    /// The phone encrypts what it sends, and gets everything encrypted. Known after its first message.
    pub fn is_encrypted(&self) -> bool {
        matches!(self.protection, Protection::Encrypted { .. })
    }

    pub async fn send(&mut self, msg: &Message) -> Result<()> {
        let body = serde_json::to_string(msg)?;
        let frame = match &self.protection {
            Protection::Encrypted { to_phone, .. } => {
                WsMessage::binary(seal(to_phone, self.send_seq, body.as_bytes())?)
            }
            Protection::Signed => {
                let mac = to_hex(
                    &mac_of(&self.code, "c", &self.nonce, self.send_seq, &body)
                        .finalize()
                        .into_bytes(),
                );
                WsMessage::text(serde_json::to_string(&Envelope { m: body, mac })?)
            }
            Protection::Undecided(_) => bail!("the phone speaks first"),
        };
        self.send_seq += 1;
        self.ws.send(frame).await.context("websocket send")?;
        Ok(())
    }

    pub async fn recv(&mut self) -> std::result::Result<Message, RecvError> {
        loop {
            let frame = match self.ws.next().await {
                Some(Ok(f)) => f,
                Some(Err(e)) => return Err(RecvError::Other(anyhow!("connection closed: {e}"))),
                None => return Err(RecvError::Other(anyhow!("connection closed"))),
            };
            let body = match frame {
                WsMessage::Text(t) => self.read_signed(t.as_str())?,
                WsMessage::Binary(b) => self.read_encrypted(&b)?,
                WsMessage::Close(_) => return Err(RecvError::Other(anyhow!("connection closed"))),
                _ => continue, // ping and pong are answered by the library
            };
            self.recv_seq += 1;
            return serde_json::from_slice(&body).map_err(|e| RecvError::Other(anyhow!("bad message: {e}")));
        }
    }

    fn read_signed(&mut self, text: &str) -> std::result::Result<Vec<u8>, RecvError> {
        if self.is_encrypted() {
            return Err(RecvError::NotAuthentic); // no way back to readable messages
        }
        let env: Envelope = serde_json::from_str(text).map_err(|_| RecvError::NotAuthentic)?;
        let mac = from_hex(&env.mac).ok_or(RecvError::NotAuthentic)?;
        mac_of(&self.code, "p", &self.nonce, self.recv_seq, &env.m)
            .verify_slice(&mac)
            .map_err(|_| RecvError::NotAuthentic)?;
        self.protection = Protection::Signed;
        Ok(env.m.into_bytes())
    }

    fn read_encrypted(&mut self, frame: &[u8]) -> std::result::Result<Vec<u8>, RecvError> {
        let secret = match &self.protection {
            Protection::Encrypted { from_phone, .. } => return open(from_phone, self.recv_seq, frame),
            Protection::Signed => return Err(RecvError::NotAuthentic),
            Protection::Undecided(secret) => secret,
        };
        let (phone_key, sealed) = frame.split_at_checked(PUBLIC_KEY).ok_or(RecvError::NotAuthentic)?;
        // Refuses what is not a point on the curve.
        let phone = PublicKey::from_sec1_bytes(phone_key).map_err(|_| RecvError::NotAuthentic)?;
        let shared = secret.diffie_hellman(&phone);
        let (from_phone, to_phone) = session_keys(&shared, &self.code, &self.nonce, &public_bytes(secret), phone_key);
        let body = open(&from_phone, self.recv_seq, sealed)?;
        self.protection = Protection::Encrypted { from_phone, to_phone };
        Ok(body)
    }

    pub async fn shutdown(&mut self) {
        let _ = self.ws.close(None).await;
    }
}

/// Browsers hide their LAN address behind `<random>.local` names that this side cannot resolve.
/// Replace such candidate addresses with the address the phone is really connecting from (the port is
/// kept), and drop TCP candidates, which the transport does not use.
pub fn fix_candidates(sdp: &str, remote: IpAddr) -> String {
    let mut out = String::with_capacity(sdp.len());
    for line in sdp.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let ending = &line[trimmed.len()..];
        if let Some(rest) = trimmed.strip_prefix("a=candidate:") {
            let mut f: Vec<&str> = rest.split(' ').collect();
            if f.len() >= 8 {
                if f[2].eq_ignore_ascii_case("tcp") {
                    continue;
                }
                if f[4].ends_with(".local") {
                    let ip = remote.to_string();
                    f[4] = &ip;
                    out.push_str("a=candidate:");
                    out.push_str(&f.join(" "));
                    out.push_str(ending);
                    continue;
                }
            }
        }
        out.push_str(line);
    }
    if !out.ends_with('\n') && sdp.ends_with('\n') {
        out.push_str("\r\n");
    }
    out
}

/// Check a pairing code the user typed or scanned.
pub fn validate_code(code: &str) -> Result<()> {
    let c = normalize_code(code);
    if c.len() != 16 || !c.bytes().all(|b| ALPHABET.contains(&b)) {
        bail!("The pairing code has 16 letters and digits (e.g. ABCD-EFGH-IJKL-MNOP).");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_have_the_right_shape() {
        for _ in 0..50 {
            let c = new_code();
            assert_eq!(c.len(), 16);
            assert!(validate_code(&c).is_ok());
            let shown = display_code(&c);
            assert_eq!(shown.len(), 19);
            assert_eq!(normalize_code(&shown.to_lowercase()), c);
        }
        assert!(validate_code("ABC").is_err());
        assert!(validate_code("ABCD-EFGH-IJKL-MNO1").is_err()); // 1 is not in the alphabet
    }

    #[test]
    fn mdns_candidates_get_the_real_address() {
        let sdp = "v=0\r\na=candidate:1 1 udp 2113937151 3f2a9c1e-aaaa.local 54321 typ host generation 0\r\n\
                   a=candidate:2 1 tcp 1518280447 10.0.0.5 9 typ host tcptype active\r\n\
                   a=candidate:3 1 udp 2113937151 192.168.1.9 50000 typ host\r\na=end-of-candidates\r\n";
        let fixed = fix_candidates(sdp, "192.168.1.9".parse().unwrap());
        assert!(
            fixed.contains("a=candidate:1 1 udp 2113937151 192.168.1.9 54321 typ host generation 0\r\n"),
            "{fixed}"
        );
        assert!(!fixed.contains("tcp"), "{fixed}");
        assert!(fixed.contains("a=candidate:3 1 udp 2113937151 192.168.1.9 50000 typ host\r\n"));
        assert!(fixed.ends_with("a=end-of-candidates\r\n"));
    }

    #[test]
    fn qr_code_renders() {
        let url = pairing_url(
            &["192.168.1.5".into(), "10.0.0.7".into()],
            47801,
            "ABCDEFGHIJKLMNOP",
            "STUDIO PC",
        );
        assert!(url.contains("n=STUDIO%20PC"));
        let svg = qr_svg(&url).unwrap();
        assert!(
            svg.starts_with("<?xml") || svg.contains("<svg"),
            "{}",
            &svg[..60.min(svg.len())]
        );
    }

    /// An unpaired device cannot make this PC buffer a huge message.
    #[tokio::test]
    async fn oversized_messages_are_refused() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let sender = tokio::spawn(async move {
            let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}/"))
                .await
                .unwrap();
            let _ = ws.send(WsMessage::text("x".repeat(MAX_MESSAGE + 1))).await;
        });
        let (s, _) = listener.accept().await.unwrap();
        let mut ch = WsChannel::accept(s, "ABCDEFGHIJKLMNOP").await.unwrap();
        assert!(matches!(ch.recv().await, Err(RecvError::Other(_))));
        drop(ch);
        let _ = sender.await;
    }

    const CODE: &str = "ABCDEFGHIJKLMNOP";

    /// The phone's end of an encrypted connection (what phone-web/app.js does), up to the greeting.
    struct Phone {
        ws: WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>,
        mine: [u8; PUBLIC_KEY],
        to_pc: Aes256Gcm,
        from_pc: Aes256Gcm,
    }

    impl Phone {
        async fn dial(port: u16, code: &str) -> Phone {
            let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}/"))
                .await
                .unwrap();
            let greeting = ws.next().await.unwrap().unwrap().into_text().unwrap();
            let v: serde_json::Value = serde_json::from_str(greeting.as_str()).unwrap();
            let pc_key = BASE64_STANDARD.decode(v["key"].as_str().unwrap()).unwrap();
            let secret = EphemeralSecret::try_generate().unwrap();
            let mine = public_bytes(&secret);
            let shared = secret.diffie_hellman(&PublicKey::from_sec1_bytes(&pc_key).unwrap());
            let (to_pc, from_pc) = session_keys(&shared, code, v["challenge"].as_str().unwrap(), &pc_key, &mine);
            Phone {
                ws,
                mine,
                to_pc,
                from_pc,
            }
        }

        fn frame(&self, seq: u64, msg: &Message) -> Vec<u8> {
            let sealed = seal(&self.to_pc, seq, &serde_json::to_vec(msg).unwrap()).unwrap();
            if seq == 0 {
                [&self.mine[..], &sealed].concat()
            } else {
                sealed
            }
        }

        async fn say(&mut self, frame: Vec<u8>) {
            self.ws.send(WsMessage::binary(frame)).await.unwrap();
        }
    }

    /// A PC and a phone that dialled it, neither of which has said anything yet.
    async fn greeted(phone_code: &str) -> (WsChannel, Phone) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept = async {
            WsChannel::accept(listener.accept().await.unwrap().0, CODE)
                .await
                .unwrap()
        };
        tokio::join!(accept, Phone::dial(port, phone_code))
    }

    #[tokio::test]
    async fn encrypted_messages_go_both_ways() {
        let (mut pc, mut phone) = greeted(CODE).await;
        assert!(!pc.is_encrypted());
        assert!(pc.send(&Message::Bye).await.is_err(), "the phone speaks first");
        for seq in 0..3 {
            phone.say(phone.frame(seq, &Message::TestSound)).await;
            assert!(matches!(pc.recv().await, Ok(Message::TestSound)), "message {seq}");
        }
        assert!(pc.is_encrypted());
        for seq in 0..3 {
            pc.send(&Message::UpdateRequest).await.unwrap();
            let WsMessage::Binary(sealed) = phone.ws.next().await.unwrap().unwrap() else {
                panic!("readable")
            };
            let plain = open(&phone.from_pc, seq, &sealed).unwrap();
            assert!(String::from_utf8(plain).unwrap().contains("update_request"));
        }
    }

    #[tokio::test]
    async fn encrypted_messages_need_the_code_and_their_place() {
        async fn refused(mut pc: WsChannel) {
            let got = pc.recv().await;
            assert!(matches!(got, Err(RecvError::NotAuthentic)), "{got:?}");
        }
        // Another code.
        let (pc, mut phone) = greeted("ZZZZZZZZZZZZZZZZ").await;
        phone.say(phone.frame(0, &Message::Bye)).await;
        refused(pc).await;
        // One flipped bit; a key that is no point on the curve; nothing but a key; next to nothing.
        for spoil in [
            |f: &mut Vec<u8>| f[PUBLIC_KEY + 3] ^= 1,
            |f: &mut Vec<u8>| f[1..PUBLIC_KEY].fill(7),
            |f: &mut Vec<u8>| f.truncate(PUBLIC_KEY),
            |f: &mut Vec<u8>| f.truncate(3),
        ] {
            let (pc, mut phone) = greeted(CODE).await;
            let mut frame = phone.frame(0, &Message::Bye);
            spoil(&mut frame);
            phone.say(frame).await;
            refused(pc).await;
        }
        // The same message again, and one that skips a number.
        for next in [1, 3] {
            let (mut pc, mut phone) = greeted(CODE).await;
            phone.say(phone.frame(0, &Message::TestSound)).await;
            assert!(pc.recv().await.is_ok());
            let sent = phone.frame(1, &Message::TestSound);
            phone.say(sent.clone()).await;
            assert!(pc.recv().await.is_ok());
            phone
                .say(if next == 1 {
                    sent
                } else {
                    phone.frame(next, &Message::TestSound)
                })
                .await;
            refused(pc).await;
        }
    }

    /// Once encrypted, always encrypted: a correctly signed readable message does not get through any more.
    #[tokio::test]
    async fn encryption_cannot_be_left() {
        let (mut pc, mut phone) = greeted(CODE).await;
        phone.say(phone.frame(0, &Message::TestSound)).await;
        assert!(pc.recv().await.is_ok());
        let signed = signed_by_phone(CODE, &pc.nonce, 1, &Message::Bye);
        phone.ws.send(WsMessage::text(signed)).await.unwrap();
        assert!(matches!(pc.recv().await, Err(RecvError::NotAuthentic)));
    }

    /// Phone apps up to 1.0.1.
    #[tokio::test]
    async fn authenticated_roundtrip_and_wrong_code() {
        use tokio::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        // A tiny phone: connects, reads the challenge, sends a hello MACed with `code`.
        async fn phone(port: u16, code: &str) -> Option<String> {
            let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}/"))
                .await
                .ok()?;
            let WsMessage::Text(t) = ws.next().await?.ok()? else {
                return None;
            };
            let v: serde_json::Value = serde_json::from_str(t.as_str()).ok()?;
            let nonce = v["challenge"].as_str()?.to_string();
            ws.send(WsMessage::text(signed_by_phone(code, &nonce, 0, &Message::Bye)))
                .await
                .ok()?;
            // Expect a reply from the PC (only sent for the right code in this test).
            let WsMessage::Text(r) = ws.next().await?.ok()? else {
                return None;
            };
            let env: Envelope = serde_json::from_str(r.as_str()).ok()?;
            let ok = mac_of(code, "c", &nonce, 0, &env.m)
                .verify_slice(&from_hex(&env.mac)?)
                .is_ok();
            ok.then_some(env.m)
        }

        for (phone_code, should_work) in [("ABCDEFGHIJKLMNOP", true), ("ZZZZZZZZZZZZZZZZ", false)] {
            let p = tokio::spawn(async move { phone(port, phone_code).await });
            let (s, _) = listener.accept().await.unwrap();
            let mut ch = WsChannel::accept(s, "ABCDEFGHIJKLMNOP").await.unwrap();
            let got = ch.recv().await;
            if should_work {
                assert!(matches!(got, Ok(Message::Bye)), "{got:?}");
                ch.send(&Message::Hello {
                    version: 3,
                    name: "pc".into(),
                    streams: vec![],
                    features: vec![],
                    app_version: None,
                    device_id: None,
                })
                .await
                .unwrap();
                assert!(p.await.unwrap().unwrap().contains("hello"));
            } else {
                assert!(matches!(got, Err(RecvError::NotAuthentic)), "{got:?}");
                ch.shutdown().await;
                assert!(p.await.unwrap().is_none());
            }
        }
    }
}
