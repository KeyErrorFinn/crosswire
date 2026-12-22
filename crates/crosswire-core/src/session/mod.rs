//! Session orchestration: pairing, WebRTC negotiation, and the audio and video pipelines.
//!
//! Three entry points mirror the ways of starting a connection:
//! * [`start_listen`]  shows a PIN and waits for a peer (advertised over mDNS).
//! * [`start_phone`]   shows a QR code and waits for the Android app.
//! * [`start_connect`] dials a peer by address + PIN.
//!
//! A session carries any number of *streams* (see [`StreamKind`]) over one pairing. Each side
//! declares, per kind, whether it will send or play it; the streams that run are the kinds on which
//! the two sides chose opposite roles. Typical host/VM setup:
//!
//! | stream       | host (headphones + mic) | VM                        |
//! |--------------|-------------------------|---------------------------|
//! | system audio | play (on headphones)    | send (loopback)           |
//! | microphone   | send (real mic)         | play (into a virtual cable)|
//!
//! Where things are:
//!
//! | module     | what it does                                                             |
//! |------------|--------------------------------------------------------------------------|
//! | `config`   | what a session is asked to do, and the switches that work while it runs  |
//! | `events`   | what it tells the app                                                    |
//! | `pairing`  | hello, stream negotiation, offer/answer; the limit on wrong PINs         |
//! | `listen`   | the waiting side: accepts peers, one session after another               |
//! | `connect`  | the dialling side, with redialling                                       |
//! | `media`    | one connected phase: starts the streams and the tasks around them        |
//! | `send`     | capture, processing and encoding of the streams this side sends          |
//! | `receive`  | decoding and pacing of the streams this side plays                       |
//! | `control`  | the messages exchanged while the media runs                              |
//! | `transfer` | installers and photos that arrive in pieces                              |
//! | `stats`    | levels, rates and delays, twice a second; lip sync                       |
//! | `stop`     | the stop switch                                                          |

mod config;
mod connect;
mod control;
mod events;
mod listen;
mod media;
mod pairing;
mod receive;
mod send;
mod stats;
mod stop;
mod transfer;

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::Result;
use tokio::task::JoinHandle;

use crate::audio::{self, CaptureSource, Gauge};
use crate::codec::FRAME_VALUES;
use crate::device::DeviceSlot;
use crate::phone;
use crate::voice::Voice;
use crate::wire::StreamKind;

pub use config::{
    local_device_name, Devices, Mutes, SessionConfig, SinkKind, SourceKind, StreamConfig, Tuning, VideoSettings,
};
pub use events::{DelayParts, SessionEvent, StatsSnapshot};

use config::Actions;
use events::{emit, Events};
use stop::StopSignal;

pub const DEFAULT_PORT: u16 = 47800;

/// `SessionEvent::Stopped::reason` when too many wrong PINs ended the session.
pub const REASON_LOCKED_OUT: &str = "too_many_attempts";

/// A running session. Dropping the handle does not end it; [`SessionHandle::stop`] does.
pub struct SessionHandle {
    stop: StopSignal,
    task: JoinHandle<()>,
    crash: Arc<AtomicBool>,
    mutes: Arc<Mutes>,
    devices: Arc<Devices>,
    actions: Arc<Actions>,
}

impl SessionHandle {
    pub fn stop(&self) {
        self.stop.stop();
    }
    /// Kill the session without saying goodbye, like a crash or a pulled network cable (used by tests).
    pub fn abort(&self) {
        self.crash.store(true, Ordering::SeqCst);
        self.stop.stop();
    }
    /// Mute or unmute one stream of this session (takes effect immediately, also after a reconnect).
    pub fn set_muted(&self, kind: StreamKind, muted: bool) {
        self.mutes.set(kind, muted);
    }
    /// Use another device for one stream while streaming (`None`: the Windows default / first camera).
    /// The connection is untouched; if the device will not open, the stream keeps the one it had.
    pub fn set_device(&self, kind: StreamKind, device_id: Option<String>) {
        self.devices.set(kind, device_id);
    }
    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }
    /// Play a short chime through the sound stream: into the sound we send, or (if we receive the sound) ask
    /// the peer to put it into what it sends us. Tests the whole path, headphones included.
    pub fn test_sound(&self) {
        self.actions.chime_from_peer.store(true, Ordering::SeqCst);
        self.actions.notify.notify_one();
    }
    /// Ask the peer for its installer (see `SessionEvent::Negotiating::update`). Progress and the result come as
    /// `UpdateProgress` and `UpdateReady` events.
    pub fn request_update(&self) {
        self.actions.update.store(true, Ordering::SeqCst);
        self.actions.notify.notify_one();
    }
    /// Wait for the session task to end.
    pub async fn join(self) {
        let _ = self.task.await;
    }
}

/// Show a PIN and wait for another PC.
pub fn start_listen(cfg: SessionConfig, events: Events) -> SessionHandle {
    spawn_session(cfg, events, |cfg, events, stop| async move {
        listen::run(cfg, &events, stop, false).await
    })
}

/// Wait for the Android phone app (QR code + pairing code instead of a PIN).
pub fn start_phone(mut cfg: SessionConfig, events: Events) -> SessionHandle {
    if cfg.port == DEFAULT_PORT {
        cfg.port = phone::PHONE_PORT;
    }
    spawn_session(cfg, events, |cfg, events, stop| async move {
        listen::run(cfg, &events, stop, true).await
    })
}

/// Connect to a PC that shows a PIN. `addr` is `host:port`.
pub fn start_connect(cfg: SessionConfig, addr: String, pin: String, events: Events) -> SessionHandle {
    spawn_session(cfg, events, |cfg, events, stop| async move {
        connect::run(cfg, addr, pin, &events, stop).await
    })
}

/// Run a session's body as a task and report how it ended.
fn spawn_session<F, Fut>(cfg: SessionConfig, events: Events, body: F) -> SessionHandle
where
    F: FnOnce(SessionConfig, Events, StopSignal) -> Fut,
    Fut: Future<Output = Result<String>> + Send + 'static,
{
    let stop = StopSignal::new();
    let (crash, mutes, devices, actions) = (
        cfg.crash.clone(),
        cfg.mutes.clone(),
        cfg.devices.clone(),
        cfg.actions.clone(),
    );
    let run = body(cfg, events.clone(), stop.clone());
    let task = tokio::spawn(async move { report_end(&events, run.await) });
    SessionHandle {
        stop,
        task,
        crash,
        mutes,
        devices,
        actions,
    }
}

fn report_end(events: &Events, result: Result<String>) {
    let reason = match result {
        Ok(reason) => reason,
        Err(e) => {
            emit(
                events,
                SessionEvent::Error {
                    message: format!("{e:#}"),
                },
            );
            if e.is::<pairing::LockedOut>() {
                REASON_LOCKED_OUT.into()
            } else {
                "error".into()
            }
        }
    };
    emit(events, SessionEvent::Stopped { reason });
}

/// A running microphone test (see [`start_mic_test`]); dropping it stops the microphone.
pub struct MicTest {
    _capture: audio::AudioThread,
}

/// Record a microphone with the current clean-up settings and report its peak level (0..1) about twenty
/// times a second, without connecting to anything: lets the user check the microphone, and hear nothing
/// back, before a session. `on_problem` gets warnings and a failure to open the device.
pub fn start_mic_test(
    device_id: Option<String>,
    tuning: Arc<Tuning>,
    on_level: impl Fn(f32) + Send + 'static,
    on_problem: impl Fn(String) + Send + Sync + 'static,
) -> MicTest {
    let mut voice = Voice::new();
    let mut cleaned = vec![0f32; FRAME_VALUES];
    let mut peak = 0f32;
    let mut frames = 0u32;
    let on_problem = Arc::new(on_problem);
    let warn = on_problem.clone();
    let capture = audio::spawn_capture(
        CaptureSource::Microphone,
        DeviceSlot::new(device_id),
        Arc::new(Gauge::default()),
        move |pcm: &[f32]| {
            let (denoise, auto_level) = (
                tuning.denoise.load(Ordering::Relaxed),
                tuning.auto_level.load(Ordering::Relaxed),
            );
            cleaned.copy_from_slice(pcm);
            voice.process(&mut cleaned, denoise, auto_level);
            peak = cleaned.iter().fold(peak, |m, v| m.max(v.abs()));
            frames += 1;
            if frames.is_multiple_of(5) {
                on_level(peak);
                peak = 0.0;
            }
        },
        move |m| warn(m),
        move |e| on_problem(format!("Could not open the microphone: {e:#}")),
    );
    MicTest { _capture: capture }
}
