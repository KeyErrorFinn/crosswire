//! Pairing with the Android phone app.
//!
//! The phone's media runs through its own WebView (`RTCPeerConnection`, `getUserMedia`), which cannot
//! open the raw TCP + SPAKE2 channel the PCs use among themselves. So the phone talks to this PC
//! over a WebSocket instead, and the same negotiation messages ([`Message`]) travel through it:
//!
//! 1. The PC shows a QR code holding its address and a random 80-bit *pairing code*.
//! 2. The phone connects; the PC answers with a random challenge nonce.
//! 3. Every further message, in both directions, is `{"m": "<json>", "mac": "<hex>"}` where `mac` is
//!    HMAC-SHA256 over `direction | nonce | sequence number | json`, keyed with the pairing code.
//!
//! Only somebody holding the code can produce a valid message, nothing can be replayed or reordered,
//! and the DTLS fingerprints inside the SDP offer/answer are covered by the MAC, so a bystander on the
//! LAN can neither join nor splice themselves into the media path. The code is long enough that
//! guessing it online (limited to a few tries) or from a recording of the traffic is hopeless.

use std::net::IpAddr;

use anyhow::{anyhow, bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use hmac::{Hmac, KeyInit, Mac};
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

/// Largest message a phone may send. A photo piece is 192 KB, a third more as base64, wrapped in JSON twice; the
/// library's own limit of 64 MB would let anyone on the network make this PC buffer that much before pairing.
const MAX_MESSAGE: usize = 1024 * 1024;

/// The control channel to a phone: authenticated JSON messages over a WebSocket.
pub struct WsChannel {
    ws: WebSocketStream<TcpStream>,
    code: String,
    nonce: String,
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
        ws.send(WsMessage::text(format!(r#"{{"challenge":"{nonce}"}}"#)))
            .await
            .context("send challenge")?;
        Ok(Self {
            ws,
            code: code.to_string(),
            nonce,
            send_seq: 0,
            recv_seq: 0,
        })
    }

    pub async fn send(&mut self, msg: &Message) -> Result<()> {
        let body = serde_json::to_string(msg)?;
        let mac = to_hex(
            &mac_of(&self.code, "c", &self.nonce, self.send_seq, &body)
                .finalize()
                .into_bytes(),
        );
        self.send_seq += 1;
        let env = serde_json::to_string(&Envelope { m: body, mac })?;
        self.ws.send(WsMessage::text(env)).await.context("websocket send")?;
        Ok(())
    }

    pub async fn recv(&mut self) -> std::result::Result<Message, RecvError> {
        loop {
            let frame = match self.ws.next().await {
                Some(Ok(f)) => f,
                Some(Err(e)) => return Err(RecvError::Other(anyhow!("connection closed: {e}"))),
                None => return Err(RecvError::Other(anyhow!("connection closed"))),
            };
            let text = match frame {
                WsMessage::Text(t) => t,
                WsMessage::Close(_) => return Err(RecvError::Other(anyhow!("connection closed"))),
                // Ping/pong are answered by the library; binary frames are not part of the protocol.
                _ => continue,
            };
            let env: Envelope = serde_json::from_str(text.as_str()).map_err(|_| RecvError::NotAuthentic)?;
            let mac = from_hex(&env.mac).ok_or(RecvError::NotAuthentic)?;
            mac_of(&self.code, "p", &self.nonce, self.recv_seq, &env.m)
                .verify_slice(&mac)
                .map_err(|_| RecvError::NotAuthentic)?;
            self.recv_seq += 1;
            return serde_json::from_str(&env.m).map_err(|e| RecvError::Other(anyhow!("bad message: {e}")));
        }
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
            let body = serde_json::to_string(&Message::Bye).ok()?;
            let mac = to_hex(&mac_of(code, "p", &nonce, 0, &body).finalize().into_bytes());
            ws.send(WsMessage::text(serde_json::to_string(&Envelope { m: body, mac }).ok()?))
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
