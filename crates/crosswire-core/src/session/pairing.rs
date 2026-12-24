//! Pairing: proving the PIN or code, agreeing on the streams, and exchanging the WebRTC offer and answer.

use std::net::IpAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use str0m::media::{Direction, MediaKind};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::audio::{self, Flow};
use crate::camera;
use crate::phone::{self, WsChannel};
use crate::transport::RtcPeer;
use crate::wire::{
    negotiate, our_features, version_newer, Message, RecvError, Role, SecureChannel, StreamIntent, StreamKind,
    FEATURE_BITRATE, FEATURE_ENCRYPTED, FEATURE_PHOTO, FEATURE_TEST_SOUND, FEATURE_UPDATE, PROTOCOL_VERSION,
};

use super::config::SessionConfig;
use super::events::SessionEvent;

/// Wrong PINs (or codes) a listener takes before it lets nobody in any more. A PIN has a million possibilities, so
/// this limit is what keeps it from being guessed.
pub(super) const MAX_PIN_FAILURES: u32 = 5;

/// Counts wrong guesses for one listener. Handshakes run side by side, so the count is shared between them and a
/// correct PIN is only accepted while it is below the limit: sending many guesses at once gains nothing.
#[derive(Debug, Default)]
pub(super) struct AttemptLimit(AtomicU32);

impl AttemptLimit {
    /// Count a wrong guess; returns how many there have been.
    fn wrong(&self) -> u32 {
        self.0.fetch_add(1, Ordering::SeqCst) + 1
    }
    pub(super) fn locked(&self) -> bool {
        self.0.load(Ordering::SeqCst) >= MAX_PIN_FAILURES
    }
    /// The right peer got in: forget earlier typing mistakes. A listener that is locked stays locked.
    fn right(&self) {
        let _ = self.0.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
            (n < MAX_PIN_FAILURES).then_some(0)
        });
    }
}

/// The error that ends a listener after too many wrong guesses.
#[derive(Debug)]
pub(super) struct LockedOut {
    pub(super) phone: bool,
}

impl std::fmt::Display for LockedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let what = if self.phone { "code" } else { "PIN" };
        write!(f, "Too many wrong attempts - stop and start again for a new {what}")
    }
}

impl std::error::Error for LockedOut {}

fn kind_label(k: StreamKind) -> &'static str {
    match k {
        StreamKind::SystemAudio => "system audio",
        StreamKind::Microphone => "microphone",
        StreamKind::Camera => "camera",
    }
}

fn describe(intents: &[StreamIntent]) -> String {
    if intents.is_empty() {
        return "nothing".into();
    }
    intents
        .iter()
        .map(|i| {
            format!(
                "{} {}",
                if i.role == Role::Send { "send" } else { "play" },
                kind_label(i.kind)
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn mismatch_message(local: &[StreamIntent], peer: &[StreamIntent]) -> String {
    format!(
        "Nothing to stream: this PC wants to {}, the other PC wants to {}. For each stream one side must send and the other play.",
        describe(local),
        describe(peer)
    )
}

// ---------------------------------------------------------------------------------------------
// Pre-flight
// ---------------------------------------------------------------------------------------------

/// Fail early, with advice, instead of after pairing when a needed device is missing.
pub(super) async fn check_audio_ready(cfg: &SessionConfig) -> Result<()> {
    if cfg.streams.is_empty() {
        bail!("Choose at least one stream (system audio or microphone) first.");
    }
    for s in &cfg.streams {
        if s.uses_camera() {
            let cams = tokio::task::spawn_blocking(camera::list_cameras).await??;
            if cams.is_empty() {
                bail!("No camera found on this PC, but the camera stream needs one.");
            }
            if let Some(id) = &s.device_id {
                if !cams.iter().any(|c| &c.id == id) {
                    bail!("The selected camera is no longer available. Pick another one from the list.");
                }
            }
        }
        if s.uses_virtual_camera() {
            virtual_camera_ready()?;
        }
        let Some(flow) = s.device_flow() else { continue };
        let devices = tokio::task::spawn_blocking(move || audio::list_devices(flow)).await??;
        if devices.is_empty() {
            match flow {
                Flow::Output => bail!(
                    "This PC has no audio output device. Install VB-CABLE (Crosswire can do it: Settings > This PC) \
                     or another virtual audio device, make it the default output in Windows, then try again."
                ),
                Flow::Input => {
                    bail!("This PC has no microphone / audio input device, but the microphone stream needs one.")
                }
            }
        }
        if let Some(id) = &s.device_id {
            if !devices.iter().any(|d| &d.id == id) {
                bail!(
                    "The selected {} device is no longer available. Pick another one from the list.",
                    kind_label(s.kind)
                );
            }
        }
    }
    Ok(())
}

/// The playing side shows the video as a virtual camera; fail early if that isn't installed.
fn virtual_camera_ready() -> Result<()> {
    if crate::vcam::is_installed() {
        Ok(())
    } else {
        bail!("The virtual camera is not installed on this PC. Reinstall Crosswire with its installer, or switch the webcam to preview-only.")
    }
}

pub(super) enum PairFailure {
    /// `count`: how many wrong ones there have been.
    WrongPin {
        count: u32,
    },
    /// The PIN was right, but too many wrong ones came before it.
    LockedOut,
    Rejected(String),
    Other(anyhow::Error),
}

impl From<anyhow::Error> for PairFailure {
    fn from(e: anyhow::Error) -> Self {
        PairFailure::Other(e)
    }
}

impl From<RecvError> for PairFailure {
    fn from(e: RecvError) -> Self {
        PairFailure::Other(e.into())
    }
}

/// The control channel to the peer: TCP between PCs, a WebSocket to a phone.
// One value exists per session, so the size gap between the variants costs nothing worth a Box.
#[allow(clippy::large_enum_variant)]
pub(super) enum Ctrl {
    Tcp(SecureChannel<TcpStream>),
    Ws(WsChannel),
}

impl Ctrl {
    pub(super) async fn send(&mut self, msg: &Message) -> Result<()> {
        match self {
            Ctrl::Tcp(c) => c.send(msg).await,
            Ctrl::Ws(c) => c.send(msg).await,
        }
    }
    pub(super) async fn recv(&mut self) -> std::result::Result<Message, RecvError> {
        match self {
            Ctrl::Tcp(c) => c.recv().await,
            Ctrl::Ws(c) => c.recv().await,
        }
    }
    pub(super) async fn shutdown(&mut self) {
        match self {
            Ctrl::Tcp(c) => c.shutdown().await,
            Ctrl::Ws(c) => c.shutdown().await,
        }
    }
    /// Nobody on the network can read the messages. Always so, except with a phone app up to 1.0.1.
    pub(super) fn is_encrypted(&self) -> bool {
        match self {
            Ctrl::Tcp(_) => true,
            Ctrl::Ws(c) => c.is_encrypted(),
        }
    }
}

/// A peer that proved the PIN or code and agreed on the streams: everything the media phase needs.
pub(super) struct Paired {
    pub(super) ctrl: Ctrl,
    pub(super) rtc: RtcPeer,
    pub(super) active: Vec<StreamIntent>,
    pub(super) peer: PeerHello,
}

/// What the peer said about itself in its hello.
pub(super) struct PeerHello {
    pub(super) name: String,
    /// The extras it listed (see `wire::our_features`).
    features: Vec<String>,
    /// From newer versions of Crosswire only.
    pub(super) version: Option<String>,
    id: Option<String>,
}

impl PeerHello {
    pub(super) fn has(&self, feature: &str) -> bool {
        self.features.iter().any(|f| f == feature)
    }
}

impl Paired {
    pub(super) fn negotiating_event(&self, cfg: &SessionConfig) -> SessionEvent {
        let update = match (self.peer.version.as_deref(), cfg.app_version.as_deref()) {
            (Some(theirs), Some(ours)) if self.peer.has(FEATURE_UPDATE) && version_newer(theirs, ours) => {
                Some(theirs.to_string())
            }
            _ => None,
        };
        SessionEvent::Negotiating {
            peer: self.peer.name.clone(),
            streams: self.active.clone(),
            pairing_code: match &self.ctrl {
                Ctrl::Tcp(c) => Some(c.pairing_code().to_string()),
                Ctrl::Ws(_) => None,
            },
            // Only an id that looks like one of ours (hex) is passed on to the interface.
            peer_id: self
                .peer
                .id
                .clone()
                .filter(|id| (8..=64).contains(&id.len()) && id.chars().all(|c| c.is_ascii_hexdigit())),
            update,
            test_sound: self.peer.has(FEATURE_TEST_SOUND),
        }
    }
}

/// Our hello. `encrypted`: whether the channel is; photos are only taken through one that is.
fn our_hello(cfg: &SessionConfig, streams: Vec<StreamIntent>, encrypted: bool) -> Message {
    let mut features = our_features(cfg.update_file.as_ref().is_some_and(|f| f.is_file()));
    features.retain(|f| encrypted || f != FEATURE_PHOTO);
    Message::Hello {
        version: PROTOCOL_VERSION,
        name: cfg.name.clone(),
        streams,
        features,
        app_version: cfg.app_version.clone(),
        device_id: cfg.device_id.clone(),
    }
}

/// The waiting side of a pairing: hello <-> hello, then the peer's offer is answered. The first message proves the
/// PIN / pairing code.
pub(super) async fn accept(
    stream: TcpStream,
    remote: IpAddr,
    secret: &str,
    phone_mode: bool,
    cfg: &SessionConfig,
    attempts: &AttemptLimit,
) -> std::result::Result<Paired, PairFailure> {
    let mut ctrl = if phone_mode {
        Ctrl::Ws(WsChannel::accept(stream, secret).await?)
    } else {
        Ctrl::Tcp(SecureChannel::establish(stream, secret, true).await?)
    };
    let hello = match ctrl.recv().await {
        Ok(m) => m,
        Err(RecvError::NotAuthentic) => {
            let count = attempts.wrong();
            return Err(PairFailure::WrongPin { count });
        }
        Err(e) => return Err(e.into()),
    };
    if attempts.locked() {
        return Err(PairFailure::LockedOut); // without an answer, so it doesn't learn that the PIN was right
    }
    let Message::Hello {
        version,
        name,
        streams: peer_streams,
        features,
        app_version,
        device_id,
    } = hello
    else {
        return Err(PairFailure::Rejected("expected hello".into()));
    };
    if version != PROTOCOL_VERSION {
        let m = format!("protocol version {version} not supported (ours: {PROTOCOL_VERSION}); update both apps");
        return Err(refuse(&mut ctrl, m).await);
    }
    if !ctrl.is_encrypted() && features.iter().any(|f| f == FEATURE_ENCRYPTED) {
        // Our key did not reach the phone: somebody in between took it out, to read along.
        let m = "The connection to the phone was tampered with. Use a network you trust.";
        return Err(refuse(&mut ctrl, m.into()).await);
    }
    let local = cfg.intents();
    let active = negotiate(&local, &peer_streams);
    if active.is_empty() {
        return Err(refuse(&mut ctrl, mismatch_message(&local, &peer_streams)).await);
    }
    let reply = our_hello(cfg, local, ctrl.is_encrypted());
    ctrl.send(&reply).await?;

    let Message::Offer { sdp, kinds } = ctrl.recv().await? else {
        return Err(PairFailure::Rejected("expected offer".into()));
    };
    let expected: Vec<StreamKind> = active.iter().map(|i| i.kind).collect();
    if kinds != expected {
        return Err(PairFailure::Rejected(format!(
            "stream list mismatch: offer {kinds:?}, expected {expected:?}"
        )));
    }
    let sdp = phone::fix_candidates(&sdp, remote);
    let mut rtc = RtcPeer::new(cfg.allow_loopback).await?;
    let answer = rtc.accept_offer(&sdp, kinds.len())?;
    if features.iter().any(|f| f == FEATURE_BITRATE) {
        rtc.watch_phone_rate(&sdp);
    }
    ctrl.send(&Message::Answer { sdp: answer }).await?;
    attempts.right();
    Ok(Paired {
        ctrl,
        rtc,
        active,
        peer: PeerHello {
            name,
            features,
            version: app_version,
            id: device_id,
        },
    })
}

/// Tell the peer why it is turned away.
async fn refuse(ctrl: &mut Ctrl, message: String) -> PairFailure {
    let _ = ctrl
        .send(&Message::Error {
            message: message.clone(),
        })
        .await;
    PairFailure::Rejected(message)
}

/// The dialling side found that its PIN does not fit (or the other side hung up exactly where it would for that).
#[derive(Debug)]
pub(super) struct PinRefused;

impl std::fmt::Display for PinRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Pairing failed - most likely the PIN is wrong")
    }
}

impl std::error::Error for PinRefused {}

/// How long the other PC gets for each step of the pairing.
const STEP: Duration = Duration::from_secs(10);

/// The dialling side of a pairing.
pub(super) async fn dial(stream: TcpStream, pin: &str, cfg: &SessionConfig) -> Result<Paired> {
    let local = cfg.intents();
    let mut channel = timeout(STEP, SecureChannel::establish(stream, pin, false))
        .await
        .map_err(|_| anyhow!("The other PC accepted the connection but did not answer like Crosswire"))??;
    channel.send(&our_hello(cfg, local.clone(), true)).await?;
    let (active, peer) = match timeout(STEP, channel.recv()).await {
        Ok(Ok(Message::Hello {
            version,
            name,
            streams: peer_streams,
            features,
            app_version,
            device_id,
        })) => {
            if version != PROTOCOL_VERSION {
                bail!("Peer speaks protocol version {version}, we speak {PROTOCOL_VERSION}; update both apps");
            }
            let active = negotiate(&local, &peer_streams);
            if active.is_empty() {
                bail!("{}", mismatch_message(&local, &peer_streams));
            }
            let peer = PeerHello {
                name,
                features,
                version: app_version,
                id: device_id,
            };
            (active, peer)
        }
        Ok(Ok(Message::Error { message })) => bail!("Peer refused: {message}"),
        Ok(Ok(_)) => bail!("Unexpected reply from the other PC"),
        Ok(Err(_)) | Err(_) => return Err(PinRefused.into()),
    };

    let mut rtc = RtcPeer::new(cfg.allow_loopback).await?;
    let lines: Vec<(MediaKind, Direction)> = active.iter().map(media_line).collect();
    let offer = rtc.create_offer(&lines)?;
    let kinds = active.iter().map(|i| i.kind).collect();
    channel.send(&Message::Offer { sdp: offer, kinds }).await?;
    match timeout(STEP, channel.recv()).await {
        Ok(Ok(Message::Answer { sdp })) => rtc.accept_answer(&sdp)?,
        Ok(Ok(Message::Error { message })) => bail!("Peer refused: {message}"),
        Ok(Ok(_)) => bail!("Unexpected reply from the other PC"),
        Ok(Err(e)) => return Err(anyhow::Error::new(e).context("negotiation failed")),
        Err(_) => bail!("Timed out waiting for the peer's answer"),
    }
    Ok(Paired {
        ctrl: Ctrl::Tcp(channel),
        rtc,
        active,
        peer,
    })
}

/// The WebRTC media line for a stream, from our point of view.
fn media_line(i: &StreamIntent) -> (MediaKind, Direction) {
    let kind = match i.kind {
        StreamKind::Camera => MediaKind::Video,
        _ => MediaKind::Audio,
    };
    let direction = match i.role {
        Role::Send => Direction::SendOnly,
        Role::Play => Direction::RecvOnly,
    };
    (kind, direction)
}

#[cfg(test)]
mod tests {
    use super::super::config::StreamConfig;
    use super::*;

    #[test]
    fn mismatch_message_is_readable() {
        let local = [StreamIntent {
            kind: StreamKind::SystemAudio,
            role: Role::Send,
        }];
        let m = mismatch_message(&local, &local);
        assert!(m.contains("send system audio"), "{m}");
        assert!(m.contains("one side must send"), "{m}");
    }

    /// What this PC answers to a phone that sends readable messages: an old app, or a new one whose greeting lost the key.
    async fn answer_to_signed_hello(features: Vec<String>) -> Message {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message as WsMessage;

        const CODE: &str = "ABCDEFGHIJKLMNOP";
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let pc = tokio::spawn(async move {
            let (stream, remote) = listener.accept().await.unwrap();
            let cfg = SessionConfig::new(vec![StreamConfig::new(StreamKind::Microphone, Role::Play)]);
            let _ = accept(stream, remote.ip(), CODE, true, &cfg, &AttemptLimit::default()).await;
        });
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{address}/"))
            .await
            .unwrap();
        let greeting: serde_json::Value =
            serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        let hello = Message::Hello {
            version: PROTOCOL_VERSION,
            name: "phone".into(),
            streams: vec![StreamIntent {
                kind: StreamKind::Microphone,
                role: Role::Send,
            }],
            features,
            app_version: None,
            device_id: None,
        };
        let signed = phone::signed_by_phone(CODE, greeting["challenge"].as_str().unwrap(), 0, &hello);
        ws.send(WsMessage::text(signed)).await.unwrap();
        let answer: serde_json::Value =
            serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        pc.abort();
        serde_json::from_str(answer["m"].as_str().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn an_old_phone_app_gets_in_but_sends_no_photos() {
        let Message::Hello { features, .. } = answer_to_signed_hello(vec![FEATURE_BITRATE.into()]).await else {
            panic!("turned away")
        };
        assert!(features.iter().any(|f| f == FEATURE_BITRATE));
        assert!(!features.iter().any(|f| f == FEATURE_PHOTO));
    }

    #[tokio::test]
    async fn nobody_can_switch_the_encryption_off() {
        let answer = answer_to_signed_hello(vec![FEATURE_ENCRYPTED.into()]).await;
        assert!(matches!(answer, Message::Error { .. }), "{answer:?}");
    }

    #[test]
    fn a_right_pin_forgives_typing_mistakes_but_never_unlocks() {
        let a = AttemptLimit::default();
        for _ in 1..MAX_PIN_FAILURES {
            a.wrong();
        }
        assert!(!a.locked());
        a.right();
        for _ in 1..MAX_PIN_FAILURES {
            a.wrong();
        }
        assert!(!a.locked());
        assert_eq!(a.wrong(), MAX_PIN_FAILURES);
        assert!(a.locked());
        a.right();
        assert!(a.locked());
    }
}
