//! What a running session tells the app.

use serde::Serialize;
use tokio::sync::mpsc;

use crate::wire::{Role, StreamIntent, StreamKind};

#[derive(Debug, Clone, Serialize)]
pub struct StatsSnapshot {
    pub kind: StreamKind,
    pub role: Role,
    /// Peak level 0..1 since the previous snapshot.
    pub level: f32,
    pub kbps: f32,
    pub packets: u64,
    pub lost: u64,
    pub buffer_ms: f32,
    pub underruns: u64,
    pub overruns: u64,
    /// Video only (0 for audio): frames per second and picture size.
    pub fps: f32,
    pub width: u32,
    pub height: u32,
    /// Estimated delay from capture on one side to the speaker or screen on the other, in ms. A playing
    /// side works it out; a sending side shows what the playing side reported (if it can).
    pub delay_ms: Option<f32>,
    /// What `delay_ms` is made of, as far as it is known here.
    pub delay: DelayParts,
    /// Sent camera: which H.264 encoder runs ("graphics card" or "software").
    pub encoder: Option<String>,
}

/// The parts of a stream's delay, each measured where it happens.
#[derive(Debug, Clone, Default, Serialize)]
pub struct DelayParts {
    /// Capturing and encoding on the sending side (from its capture timestamps / encode time).
    pub sender_ms: Option<f32>,
    /// One way through the network: half the round trip of the ICE keep-alives.
    pub network_ms: Option<f32>,
    /// Audio: the playout buffer. Video: arrival to display (queue, decoding and pacing).
    pub buffer_ms: Option<f32>,
    /// Audio: queued in the output device plus the latency Windows reports for it.
    pub output_ms: Option<f32>,
    /// Some part could not be measured (e.g. a phone or an older Crosswire does not report its side),
    /// so the real delay is somewhat higher than `delay_ms`.
    pub partial: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEvent {
    Listening {
        port: u16,
        pin: String,
        addrs: Vec<String>,
    },
    /// Waiting for the phone app: show `qr_svg` (it encodes `url`) and `code` for typing.
    PhoneListening {
        port: u16,
        code: String,
        addrs: Vec<String>,
        url: String,
        qr_svg: String,
    },
    Connecting,
    /// The connection dropped and we are dialling again (attempt counts from 1).
    Reconnecting {
        attempt: u32,
    },
    /// `streams` are the streams that will run, from our point of view.
    Negotiating {
        peer: String,
        streams: Vec<StreamIntent>,
        /// Six digits both PCs show for this connection (None with a phone).
        pairing_code: Option<String>,
        /// The peer installation's id (None from a phone or an older Crosswire).
        peer_id: Option<String>,
        /// The peer's newer version, if it can hand us its installer.
        update: Option<String>,
        /// The peer puts a test chime into the sound it sends when asked.
        test_sound: bool,
    },
    Streaming {
        peer: String,
    },
    Stats(StatsSnapshot),
    /// A recent video frame as a base64-encoded JPEG, for in-app preview.
    Preview {
        kind: StreamKind,
        jpeg_base64: String,
    },
    /// Receiving the peer's installer: bytes so far of `total`.
    UpdateProgress {
        received: u64,
        total: u64,
    },
    /// The peer's installer arrived intact and is saved at `path`.
    UpdateReady {
        path: String,
        version: String,
    },
    /// A photo from the phone (JPEG). The app saves it and puts it on the clipboard; the bytes are not
    /// passed on to the interface.
    Photo {
        #[serde(skip)]
        jpeg: Vec<u8>,
    },
    /// Non-fatal problem (e.g. a wrong PIN attempt).
    Warning {
        message: String,
    },
    Error {
        message: String,
    },
    Stopped {
        reason: String,
    },
}

pub(super) type Events = mpsc::UnboundedSender<SessionEvent>;

pub(super) fn emit(events: &Events, ev: SessionEvent) {
    let _ = events.send(ev);
}

/// A problem the session survives.
pub(super) fn warning(events: &Events, message: impl Into<String>) {
    let message = message.into();
    emit(events, SessionEvent::Warning { message });
}
