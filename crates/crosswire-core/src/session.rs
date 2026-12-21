//! Session orchestration: pairing, WebRTC negotiation, and the audio pipelines.
//!
//! Two entry points mirror the two ways of starting a connection:
//! * [`start_listen`]  shows a PIN and waits for a peer (advertised over mDNS).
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

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use str0m::media::{Direction, MediaKind};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tracing::{debug, info, warn};

use crate::audio::{self, CaptureSource, Flow, Gauge, Meter};
use crate::camera;
use crate::codec::{AudioDecoder, AudioEncoder, Profile, FRAME_SAMPLES, FRAME_VALUES};
use crate::device::DeviceSlot;
use crate::discovery::Discovery;
use crate::jitter::{Playout, PlayoutConfig};
use crate::phone::{self, WsChannel};
use crate::transport::{local_ipv4_addrs, PeerEvent, RtcPeer, RxPacket};
use crate::video::{self, VideoDecoder, VideoEncoder, VideoSink};
use crate::voice::Voice;
use crate::wire::{
    generate_pin, negotiate, our_features, version_newer, Message, Role, SecureChannel, StreamIntent, StreamKind,
    FEATURE_LATENCY, FEATURE_TEST_SOUND, FEATURE_UPDATE, PROTOCOL_VERSION,
};
use base64::Engine as _;

pub const DEFAULT_PORT: u16 = 47800;
const MAX_PIN_FAILURES: u32 = 5;
const MAX_RECONNECT_ATTEMPTS: u32 = 40;
const MUSIC_BITRATE: i32 = 128_000;
/// Lowest bitrate the webcam is turned down to when the network is short of capacity.
const MIN_VIDEO_BPS: u32 = 600_000;
const VOICE_BITRATE: i32 = 48_000;

#[derive(Debug, Clone)]
pub enum SourceKind {
    /// A real device: loopback of an output device (system audio) or an input device (microphone).
    Device,
    /// Synthetic tone, for tests.
    Tone { freq_hz: f64, amplitude: f32 },
    /// Synthetic moving picture (camera streams), for tests.
    TestPattern,
}

#[derive(Debug, Clone)]
pub enum SinkKind {
    /// Play on an output device.
    Device,
    /// Write to a WAV file (tests).
    Wav(PathBuf),
    /// Keep recent video frames in a raw NV12 file (tests); see `video::read_frame_file`.
    VideoFile(PathBuf),
    /// Show the video inside the app: `SessionEvent::Preview` carries small JPEGs.
    Preview,
    /// Windows virtual camera and the in-app preview together.
    DeviceAndPreview,
}

/// Capture/encode settings for a camera stream (the sending side decides).
#[derive(Debug, Clone, Copy)]
pub struct VideoSettings {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            fps: 30,
            bitrate_bps: 5_000_000,
        }
    }
}

/// One stream this device wants to take part in.
#[derive(Debug, Clone)]
pub struct StreamConfig {
    pub kind: StreamKind,
    pub role: Role,
    /// Send: device to capture (output device for system audio, input device for microphone).
    /// Play: output device to play on. `None` = the Windows default of the right kind.
    pub device_id: Option<String>,
    pub source: SourceKind,
    pub sink: SinkKind,
    /// Only used by camera streams.
    pub video: VideoSettings,
    /// Sent sound: Opus bitrate in bits/s (None: 128 kbps). Higher is for music; 510 kbps is Opus' highest.
    pub audio_bitrate: Option<i32>,
}

impl StreamConfig {
    pub fn new(kind: StreamKind, role: Role) -> Self {
        Self {
            kind,
            role,
            device_id: None,
            source: SourceKind::Device,
            sink: SinkKind::Device,
            video: VideoSettings::default(),
            audio_bitrate: None,
        }
    }

    /// Does this stream capture from a physical camera?
    fn uses_camera(&self) -> bool {
        self.kind == StreamKind::Camera && self.role == Role::Send && matches!(self.source, SourceKind::Device)
    }

    /// Does this stream feed the virtual camera?
    fn uses_virtual_camera(&self) -> bool {
        self.kind == StreamKind::Camera
            && self.role == Role::Play
            && matches!(self.sink, SinkKind::Device | SinkKind::DeviceAndPreview)
    }

    fn intent(&self) -> StreamIntent {
        StreamIntent {
            kind: self.kind,
            role: self.role,
        }
    }

    fn profile(&self) -> Profile {
        match self.kind {
            StreamKind::SystemAudio => {
                Profile::Music(self.audio_bitrate.unwrap_or(MUSIC_BITRATE).clamp(32_000, 510_000))
            }
            StreamKind::Microphone => Profile::Voice(VOICE_BITRATE),
            StreamKind::Camera => Profile::Music(MUSIC_BITRATE), // unused: video has its own encoder
        }
    }

    fn capture_source(&self) -> CaptureSource {
        match self.kind {
            StreamKind::SystemAudio => CaptureSource::Loopback,
            StreamKind::Microphone | StreamKind::Camera => CaptureSource::Microphone,
        }
    }

    /// Which kind of device does this stream open (None: synthetic source/sink)?
    fn device_flow(&self) -> Option<Flow> {
        if self.kind == StreamKind::Camera {
            return None;
        }
        match self.role {
            Role::Send => match (&self.source, self.kind) {
                (SourceKind::Device, StreamKind::SystemAudio) => Some(Flow::Output),
                (SourceKind::Device, StreamKind::Microphone) => Some(Flow::Input),
                _ => None,
            },
            Role::Play => match self.sink {
                SinkKind::Device => Some(Flow::Output),
                _ => None,
            },
        }
    }
}

#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub name: String,
    pub streams: Vec<StreamConfig>,
    pub playout: PlayoutConfig,
    pub port: u16,
    pub allow_loopback: bool,
    /// Use this PIN instead of a random one (listening side). Lets tests and a restarted listener keep a pairing.
    pub pin: Option<String>,
    /// Come back after the connection drops (listener: wait for the same PIN again; connector: redial).
    pub reconnect: bool,
    /// Set by [`SessionHandle::abort`]: end without saying goodbye (tests simulate a crash with it).
    crash: Arc<AtomicBool>,
    /// Per stream kind: muted by the user (see [`SessionHandle::set_muted`]). Survives reconnects.
    mutes: Arc<Mutes>,
    /// Per stream kind: the device in use, changeable while streaming (see [`SessionHandle::set_device`]).
    /// Survives reconnects.
    devices: Arc<Devices>,
    /// Live settings (delay mode, microphone clean-up, volume). The app keeps one for its whole run and
    /// hands it to every session, so a change applies at once and to the next session too.
    pub tuning: Arc<Tuning>,
    /// This app's version, told to the peer so it can offer an update.
    pub app_version: Option<String>,
    /// This installation's random id (see `wire::Message::Hello`).
    pub device_id: Option<String>,
    /// An installer of this version the peer may ask for (see [`SessionHandle::request_update`]).
    pub update_file: Option<PathBuf>,
    /// Where an installer received from the peer is saved.
    pub update_dir: PathBuf,
    /// One-off requests from the user (test sound, update), see [`SessionHandle`].
    actions: Arc<Actions>,
}

/// One-off requests from the user to a running session.
#[derive(Debug, Default)]
struct Actions {
    /// Mix a test chime into the sound we send.
    chime: AtomicBool,
    /// Ask the peer to put a test chime into the sound it sends us.
    chime_from_peer: AtomicBool,
    /// Ask the peer for its installer.
    update: AtomicBool,
    /// Wakes the control task for the two requests above.
    notify: tokio::sync::Notify,
}

/// Settings the user can change at any moment; running streams pick them up straight away.
#[derive(Debug)]
pub struct Tuning {
    /// Keep larger buffers for fewer dropouts, at the cost of delay ("Smooth" instead of "Low delay").
    pub smooth: AtomicBool,
    /// Sent microphone: noise suppression (see [`crate::voice`]).
    pub denoise: AtomicBool,
    /// Sent microphone: automatic level.
    pub auto_level: AtomicBool,
    /// A received microphone waits for the received webcam, so the voice matches the lips.
    pub lip_sync: AtomicBool,
    /// Received sound and microphone: volume in percent, per stream kind.
    volume: [AtomicU32; 3],
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            smooth: AtomicBool::new(false),
            denoise: AtomicBool::new(false),
            auto_level: AtomicBool::new(false),
            lip_sync: AtomicBool::new(true),
            volume: std::array::from_fn(|_| AtomicU32::new(100)),
        }
    }
}

impl Tuning {
    /// Volume of a received stream, 0 to 200 percent.
    pub fn set_volume(&self, kind: StreamKind, percent: u32) {
        self.volume[Mutes::slot(kind)].store(percent.min(200), Ordering::Relaxed);
    }
    /// Volume of a received stream as a factor (1.0 = unchanged).
    pub fn volume(&self, kind: StreamKind) -> f32 {
        self.volume[Mutes::slot(kind)].load(Ordering::Relaxed) as f32 / 100.0
    }
}

/// Mute switches, one per stream kind. A muted sent stream carries silence / a black picture (so the
/// other side keeps its timing); a muted played stream is rendered as silence.
#[derive(Debug, Default)]
pub struct Mutes([AtomicBool; 3]);

impl Mutes {
    fn slot(kind: StreamKind) -> usize {
        match kind {
            StreamKind::SystemAudio => 0,
            StreamKind::Microphone => 1,
            StreamKind::Camera => 2,
        }
    }
    pub fn set(&self, kind: StreamKind, muted: bool) {
        self.0[Self::slot(kind)].store(muted, Ordering::Relaxed);
    }
    pub fn get(&self, kind: StreamKind) -> bool {
        self.0[Self::slot(kind)].load(Ordering::Relaxed)
    }
}

/// The device each stream kind uses. A slot is made the first time a stream starts (from its
/// configured device) or when a device is chosen before that, and then kept for the whole session.
#[derive(Debug, Default)]
pub struct Devices(Mutex<[Option<Arc<DeviceSlot>>; 3]>);

impl Devices {
    fn slot(&self, kind: StreamKind, initial: Option<String>) -> Arc<DeviceSlot> {
        self.0.lock().unwrap()[Mutes::slot(kind)]
            .get_or_insert_with(|| DeviceSlot::new(initial))
            .clone()
    }
    fn set(&self, kind: StreamKind, id: Option<String>) {
        let mut slots = self.0.lock().unwrap();
        match &slots[Mutes::slot(kind)] {
            Some(s) => s.set(id),
            None => slots[Mutes::slot(kind)] = Some(DeviceSlot::new(id)),
        }
    }
}

impl SessionConfig {
    pub fn new(streams: Vec<StreamConfig>) -> Self {
        Self {
            name: local_device_name(),
            streams,
            playout: PlayoutConfig::default(),
            port: DEFAULT_PORT,
            allow_loopback: false,
            pin: None,
            reconnect: true,
            crash: Arc::new(AtomicBool::new(false)),
            mutes: Arc::new(Mutes::default()),
            devices: Arc::new(Devices::default()),
            tuning: Arc::new(Tuning::default()),
            app_version: None,
            device_id: None,
            update_file: None,
            update_dir: crate::update::download_dir(),
            actions: Arc::new(Actions::default()),
        }
    }

    fn intents(&self) -> Vec<StreamIntent> {
        self.streams.iter().map(StreamConfig::intent).collect()
    }

    fn stream_for(&self, kind: StreamKind) -> Option<&StreamConfig> {
        self.streams.iter().find(|s| s.kind == kind)
    }
}

fn media_kind(k: StreamKind) -> MediaKind {
    match k {
        StreamKind::Camera => MediaKind::Video,
        _ => MediaKind::Audio,
    }
}

pub fn local_device_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "This PC".to_string())
}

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

/// What the peer last reported for one stream: its capture time (a stream it sends) and its whole delay
/// (a stream it plays), in ms. Indexed by [`Mutes::slot`].
type PeerDelay = (Option<f32>, Option<f32>);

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

type Events = mpsc::UnboundedSender<SessionEvent>;

fn emit(events: &Events, ev: SessionEvent) {
    let _ = events.send(ev);
}

pub struct SessionHandle {
    stop: Arc<watch::Sender<bool>>,
    task: JoinHandle<()>,
    crash: Arc<AtomicBool>,
    mutes: Arc<Mutes>,
    devices: Arc<Devices>,
    actions: Arc<Actions>,
}

impl SessionHandle {
    pub fn stop(&self) {
        let _ = self.stop.send(true);
    }
    /// Kill the session without saying goodbye, like a crash or a pulled network cable (used by tests).
    pub fn abort(&self) {
        self.crash.store(true, Ordering::SeqCst);
        let _ = self.stop.send(true);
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

// ---------------------------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------------------------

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

pub fn start_listen(cfg: SessionConfig, events: Events) -> SessionHandle {
    let (crash, mutes, devices, actions) = (
        cfg.crash.clone(),
        cfg.mutes.clone(),
        cfg.devices.clone(),
        cfg.actions.clone(),
    );
    let (stop_tx, _) = watch::channel(false);
    let stop = Arc::new(stop_tx);
    let s2 = stop.clone();
    let task = tokio::spawn(async move {
        finish(&events, listen_inner(cfg, &events, s2, false).await);
    });
    SessionHandle {
        stop,
        task,
        crash,
        mutes,
        devices,
        actions,
    }
}

/// Wait for the Android phone app (QR code + pairing code instead of a PIN).
pub fn start_phone(mut cfg: SessionConfig, events: Events) -> SessionHandle {
    if cfg.port == DEFAULT_PORT {
        cfg.port = phone::PHONE_PORT;
    }
    let (crash, mutes, devices, actions) = (
        cfg.crash.clone(),
        cfg.mutes.clone(),
        cfg.devices.clone(),
        cfg.actions.clone(),
    );
    let (stop_tx, _) = watch::channel(false);
    let stop = Arc::new(stop_tx);
    let s2 = stop.clone();
    let task = tokio::spawn(async move {
        finish(&events, listen_inner(cfg, &events, s2, true).await);
    });
    SessionHandle {
        stop,
        task,
        crash,
        mutes,
        devices,
        actions,
    }
}

/// `addr` is `host:port`.
pub fn start_connect(cfg: SessionConfig, addr: String, pin: String, events: Events) -> SessionHandle {
    let (crash, mutes, devices, actions) = (
        cfg.crash.clone(),
        cfg.mutes.clone(),
        cfg.devices.clone(),
        cfg.actions.clone(),
    );
    let (stop_tx, _) = watch::channel(false);
    let stop = Arc::new(stop_tx);
    let s2 = stop.clone();
    let task = tokio::spawn(async move {
        finish(&events, connect_inner(cfg, addr, pin, &events, s2).await);
    });
    SessionHandle {
        stop,
        task,
        crash,
        mutes,
        devices,
        actions,
    }
}

fn finish(events: &Events, r: Result<String>) {
    match r {
        Ok(reason) => emit(events, SessionEvent::Stopped { reason }),
        Err(e) => {
            emit(
                events,
                SessionEvent::Error {
                    message: format!("{e:#}"),
                },
            );
            emit(events, SessionEvent::Stopped { reason: "error".into() });
        }
    }
}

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
async fn check_audio_ready(cfg: &SessionConfig) -> Result<()> {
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

// ---------------------------------------------------------------------------------------------
// Listening side
// ---------------------------------------------------------------------------------------------

/// The playing side shows the video as a virtual camera; fail early if that isn't installed.
fn virtual_camera_ready() -> Result<()> {
    if crate::vcam::is_installed() {
        Ok(())
    } else {
        bail!("The virtual camera is not installed on this PC. Reinstall Crosswire with its installer, or switch the webcam to preview-only.")
    }
}

enum PairFailure {
    WrongPin,
    Rejected(String),
    Other(anyhow::Error),
}

/// The control channel to the peer: encrypted TCP between PCs, authenticated WebSocket to a phone.
// One value exists per session, so the size gap between the variants costs nothing worth a Box.
#[allow(clippy::large_enum_variant)]
enum Ctrl {
    Tcp(SecureChannel<TcpStream>),
    Ws(WsChannel),
}

impl Ctrl {
    async fn send(&mut self, msg: &Message) -> Result<()> {
        match self {
            Ctrl::Tcp(c) => c.send(msg).await,
            Ctrl::Ws(c) => c.send(msg).await,
        }
    }
    async fn recv(&mut self) -> Result<Message> {
        match self {
            Ctrl::Tcp(c) => c.recv().await,
            Ctrl::Ws(c) => c.recv().await.map_err(|e| anyhow!("{e}")),
        }
    }
    async fn shutdown(&mut self) {
        match self {
            Ctrl::Tcp(c) => c.shutdown().await,
            Ctrl::Ws(c) => c.shutdown().await,
        }
    }
}

struct Paired {
    ctrl: Ctrl,
    peer: RtcPeer,
    peer_name: String,
    active: Vec<StreamIntent>,
    /// The extras the peer listed in its hello (see `wire::our_features`).
    features: Vec<String>,
    /// From the peer's hello, if it sent them.
    peer_version: Option<String>,
    peer_id: Option<String>,
    /// See [`SecureChannel::pairing_code`] (PC connections only).
    pairing_code: Option<String>,
}

/// The `Negotiating` event for a fresh pairing.
fn negotiating_event(
    cfg: &SessionConfig,
    peer: &str,
    active: &[StreamIntent],
    features: &[String],
    peer_version: Option<&str>,
    peer_id: Option<&str>,
    pairing_code: Option<&str>,
) -> SessionEvent {
    let update = match (peer_version, cfg.app_version.as_deref()) {
        (Some(theirs), Some(ours)) if features.iter().any(|f| f == FEATURE_UPDATE) && version_newer(theirs, ours) => {
            Some(theirs.to_string())
        }
        _ => None,
    };
    SessionEvent::Negotiating {
        peer: peer.to_string(),
        streams: active.to_vec(),
        pairing_code: pairing_code.map(str::to_string),
        // Only an id that looks like one of ours (hex) is passed on to the interface.
        peer_id: peer_id
            .filter(|id| (8..=64).contains(&id.len()) && id.chars().all(|c| c.is_ascii_hexdigit()))
            .map(str::to_string),
        update,
        test_sound: features.iter().any(|f| f == FEATURE_TEST_SOUND),
    }
}

/// Our hello.
fn our_hello(cfg: &SessionConfig, streams: Vec<StreamIntent>) -> Message {
    Message::Hello {
        version: PROTOCOL_VERSION,
        name: cfg.name.clone(),
        streams,
        features: our_features(cfg.update_file.as_ref().is_some_and(|f| f.is_file())),
        app_version: cfg.app_version.clone(),
        device_id: cfg.device_id.clone(),
    }
}

async fn listen_inner(
    cfg: SessionConfig,
    events: &Events,
    stop: Arc<watch::Sender<bool>>,
    phone_mode: bool,
) -> Result<String> {
    check_audio_ready(&cfg).await?;
    let listener = match TcpListener::bind(("0.0.0.0", cfg.port)).await {
        Ok(l) => l,
        Err(e) => {
            warn!("port {} unavailable ({e}), using a random port", cfg.port);
            TcpListener::bind(("0.0.0.0", 0)).await?
        }
    };
    let port = listener.local_addr()?.port();
    // The "PIN" of a phone pairing is the long pairing code.
    let pin = match (&cfg.pin, phone_mode) {
        (Some(p), true) => phone::normalize_code(p),
        (Some(p), false) => p.clone(),
        (None, true) => phone::new_code(),
        (None, false) => generate_pin(),
    };
    let addrs: Vec<String> = local_ipv4_addrs(cfg.allow_loopback)
        .iter()
        .map(|a| a.to_string())
        .collect();

    let mut stop_rx = stop.subscribe();
    let mut failures = 0u32;
    // A connection that proved the PIN/code while another session was still running. It replaces that session.
    let mut replacement: Option<Paired> = None;
    loop {
        let paired = match replacement.take() {
            Some(p) => p,
            None => {
                let mut discovery = None;
                if phone_mode {
                    let url = phone::pairing_url(&addrs, port, &pin, &cfg.name);
                    let qr_svg = phone::qr_svg(&url).unwrap_or_default();
                    emit(
                        events,
                        SessionEvent::PhoneListening {
                            port,
                            code: phone::display_code(&pin),
                            addrs: addrs.clone(),
                            url,
                            qr_svg,
                        },
                    );
                } else {
                    emit(
                        events,
                        SessionEvent::Listening {
                            port,
                            pin: pin.clone(),
                            addrs: addrs.clone(),
                        },
                    );
                    discovery = Discovery::new().ok();
                    if let Some(d) = discovery.as_mut() {
                        if let Err(e) = d.advertise(&cfg.name, port, &cfg.intents()) {
                            warn!("mDNS advertise failed: {e:#}");
                        }
                    }
                }
                // Every incoming connection is handled in its own task, so one that stalls (a half-open
                // connection from a phone that lost Wi-Fi, a port scanner) cannot keep the real peer waiting.
                let mut handshakes: Handshakes = tokio::task::JoinSet::new();
                let paired = loop {
                    tokio::select! {
                        r = listener.accept() => {
                            let (stream, remote) = r?;
                            spawn_handshake(&mut handshakes, stream, remote, &cfg, &pin, phone_mode);
                        }
                        Some(done) = handshakes.join_next(), if !handshakes.is_empty() => {
                            let Ok((remote, result)) = done else { continue };
                            match result {
                                Ok(p) => break p,
                                Err(f) => report_failure(events, remote, f, &mut failures, phone_mode)?,
                            }
                        }
                        _ = stop_rx.changed() => {
                            if *stop_rx.borrow() { return Ok("stopped".into()); }
                        }
                    }
                };
                handshakes.abort_all();
                // One peer at a time: stop advertising while the media runs.
                drop(discovery);
                paired
            }
        };

        let Paired {
            ctrl,
            peer,
            peer_name,
            active,
            features,
            peer_version,
            peer_id,
            pairing_code,
        } = paired;
        emit(
            events,
            negotiating_event(
                &cfg,
                &peer_name,
                &active,
                &features,
                peer_version.as_deref(),
                peer_id.as_deref(),
                pairing_code.as_deref(),
            ),
        );

        // The media phase gets its own stop signal so a newer connection can replace it.
        let media_stop = Arc::new(watch::channel(false).0);
        let forward = {
            let (outer, inner) = (stop.clone(), media_stop.clone());
            let mut rx = outer.subscribe();
            tokio::spawn(async move {
                loop {
                    if *rx.borrow() {
                        let _ = inner.send(true);
                        break;
                    }
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
            })
        };
        let media = run_media(
            &cfg,
            peer,
            ctrl,
            peer_name,
            active,
            features,
            peer_version,
            events,
            media_stop.clone(),
        );
        tokio::pin!(media);
        let mut handshakes: Handshakes = tokio::task::JoinSet::new();
        let end = loop {
            tokio::select! {
                end = &mut media => break end,
                r = listener.accept() => {
                    if let Ok((stream, remote)) = r {
                        spawn_handshake(&mut handshakes, stream, remote, &cfg, &pin, phone_mode);
                    }
                }
                Some(done) = handshakes.join_next(), if !handshakes.is_empty() => {
                    let Ok((remote, result)) = done else { continue };
                    match result {
                        Ok(p) if replacement.is_none() => {
                            // The peer is back (e.g. a phone that lost Wi-Fi) before we noticed the old
                            // connection was dead: the new one wins.
                            emit(events, SessionEvent::Warning { message: format!("{remote} connected again; replacing the previous connection.") });
                            replacement = Some(p);
                            let _ = media_stop.send(true);
                        }
                        Ok(_) => {}
                        Err(f) => report_failure(events, remote, f, &mut failures, phone_mode)?,
                    }
                }
            }
        };
        handshakes.abort_all();
        forward.abort();
        if *stop.borrow() {
            return end.result;
        }
        if replacement.is_some() {
            continue;
        }
        // A phone that says goodbye just left; the PC keeps waiting for it (or another phone) with the
        // same code until the user presses Stop. Between PCs a goodbye ends the session.
        let keep_waiting = if phone_mode {
            cfg.reconnect && !end.fatal
        } else {
            end.should_reconnect(&cfg)
        };
        if !keep_waiting {
            return end.result;
        }
        emit(
            events,
            SessionEvent::Warning {
                message: if phone_mode {
                    "The phone disconnected. Waiting for it to connect again (same code).".into()
                } else {
                    "Connection lost. Waiting for the other PC to reconnect (same PIN).".into()
                },
            },
        );
    }
}

type Handshakes = tokio::task::JoinSet<(SocketAddr, std::result::Result<Paired, PairFailure>)>;

fn spawn_handshake(
    set: &mut Handshakes,
    stream: TcpStream,
    remote: SocketAddr,
    cfg: &SessionConfig,
    pin: &str,
    phone_mode: bool,
) {
    debug!("incoming connection from {remote}");
    let _ = stream.set_nodelay(true);
    let (cfg, pin) = (cfg.clone(), pin.to_string());
    set.spawn(async move {
        let attempt = async {
            if phone_mode {
                accept_phone(stream, remote.ip(), &pin, &cfg).await
            } else {
                accept_pairing(stream, remote.ip(), &pin, &cfg).await
            }
        };
        let result = match timeout(Duration::from_secs(15), attempt).await {
            Ok(r) => r,
            Err(_) => Err(PairFailure::Other(anyhow!("timed out"))),
        };
        (remote, result)
    });
}

/// Tell the user about a failed pairing attempt; too many wrong PINs end the session.
fn report_failure(
    events: &Events,
    remote: SocketAddr,
    f: PairFailure,
    failures: &mut u32,
    phone_mode: bool,
) -> Result<()> {
    match f {
        PairFailure::WrongPin => {
            *failures += 1;
            emit(
                events,
                SessionEvent::Warning {
                    message: format!(
                        "Wrong {} from {remote} ({failures}/{MAX_PIN_FAILURES})",
                        if phone_mode { "pairing code" } else { "PIN" }
                    ),
                },
            );
            if *failures >= MAX_PIN_FAILURES {
                bail!(
                    "Too many wrong attempts - stop and start again for a new {}",
                    if phone_mode { "code" } else { "PIN" }
                );
            }
        }
        PairFailure::Rejected(m) => emit(
            events,
            SessionEvent::Warning {
                message: format!("Rejected {remote}: {m}"),
            },
        ),
        PairFailure::Other(e) => emit(
            events,
            SessionEvent::Warning {
                message: format!("Pairing with {remote} failed: {e:#}"),
            },
        ),
    }
    Ok(())
}

async fn accept_pairing(
    stream: TcpStream,
    remote: IpAddr,
    pin: &str,
    cfg: &SessionConfig,
) -> std::result::Result<Paired, PairFailure> {
    let ctrl = SecureChannel::establish(stream, pin, true)
        .await
        .map_err(PairFailure::Other)?;
    listener_handshake(Ctrl::Tcp(ctrl), remote, cfg).await
}

async fn accept_phone(
    stream: TcpStream,
    remote: IpAddr,
    code: &str,
    cfg: &SessionConfig,
) -> std::result::Result<Paired, PairFailure> {
    let _ = stream.set_nodelay(true);
    let ch = WsChannel::accept(stream, code).await.map_err(PairFailure::Other)?;
    listener_handshake(Ctrl::Ws(ch), remote, cfg).await
}

/// hello <-> hello, then the peer's offer is answered. The first message proves the PIN / pairing code.
async fn listener_handshake(
    mut ctrl: Ctrl,
    remote: IpAddr,
    cfg: &SessionConfig,
) -> std::result::Result<Paired, PairFailure> {
    let hello = ctrl.recv().await.map_err(|_| PairFailure::WrongPin)?;
    let Message::Hello {
        version,
        name,
        streams: peer_streams,
        features,
        app_version: peer_version,
        device_id: peer_id,
    } = hello
    else {
        return Err(PairFailure::Rejected("expected hello".into()));
    };
    if version != PROTOCOL_VERSION {
        let m = format!("protocol version {version} not supported (ours: {PROTOCOL_VERSION}); update both apps");
        let _ = ctrl.send(&Message::Error { message: m.clone() }).await;
        return Err(PairFailure::Rejected(m));
    }
    let local = cfg.intents();
    let active = negotiate(&local, &peer_streams);
    if active.is_empty() {
        let m = mismatch_message(&local, &peer_streams);
        let _ = ctrl.send(&Message::Error { message: m.clone() }).await;
        return Err(PairFailure::Rejected(m));
    }
    ctrl.send(&our_hello(cfg, local)).await.map_err(PairFailure::Other)?;

    let Message::Offer { sdp, kinds } = ctrl.recv().await.map_err(PairFailure::Other)? else {
        return Err(PairFailure::Rejected("expected offer".into()));
    };
    let expected: Vec<StreamKind> = active.iter().map(|i| i.kind).collect();
    if kinds != expected {
        return Err(PairFailure::Rejected(format!(
            "stream list mismatch: offer {kinds:?}, expected {expected:?}"
        )));
    }
    let sdp = phone::fix_candidates(&sdp, remote);
    let mut peer = RtcPeer::new(cfg.allow_loopback).await.map_err(PairFailure::Other)?;
    let answer = peer.accept_offer(&sdp, kinds.len()).map_err(PairFailure::Other)?;
    ctrl.send(&Message::Answer { sdp: answer })
        .await
        .map_err(PairFailure::Other)?;
    let pairing_code = match &ctrl {
        Ctrl::Tcp(c) => Some(c.pairing_code().to_string()),
        Ctrl::Ws(_) => None,
    };
    Ok(Paired {
        ctrl,
        peer,
        peer_name: name,
        active,
        features,
        peer_version,
        peer_id,
        pairing_code,
    })
}

// ---------------------------------------------------------------------------------------------
// Connecting side
// ---------------------------------------------------------------------------------------------

async fn connect_inner(
    cfg: SessionConfig,
    addr: String,
    pin: String,
    events: &Events,
    stop: Arc<watch::Sender<bool>>,
) -> Result<String> {
    let mut ever_connected = false;
    let mut attempt = 0u32;
    loop {
        match connect_once(&cfg, &addr, &pin, events, &stop, attempt > 0).await {
            Ok(Once::Stopped) => return Ok("stopped".into()),
            Ok(Once::Media(end)) => {
                if !end.should_reconnect(&cfg) {
                    return end.result;
                }
                ever_connected = true;
                attempt = 0;
                emit(
                    events,
                    SessionEvent::Warning {
                        message: "Connection lost. Reconnecting...".into(),
                    },
                );
            }
            // The very first attempt reports its problem right away (wrong address, wrong PIN, ...).
            Err(e) if !ever_connected || !cfg.reconnect => return Err(e),
            Err(e) => debug!("reconnect attempt failed: {e:#}"),
        }
        attempt += 1;
        if attempt > MAX_RECONNECT_ATTEMPTS {
            bail!("Could not reconnect to {addr}. Start the connection again.");
        }
        emit(events, SessionEvent::Reconnecting { attempt });
        let mut stop_rx = stop.subscribe();
        let delay = Duration::from_millis((attempt as u64 * 1000).min(5000));
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() { return Ok("stopped".into()); }
            }
        }
        if *stop.subscribe().borrow() {
            return Ok("stopped".into());
        }
    }
}

enum Once {
    Stopped,
    Media(MediaEnd),
}

async fn connect_once(
    cfg: &SessionConfig,
    addr: &str,
    pin: &str,
    events: &Events,
    stop: &Arc<watch::Sender<bool>>,
    reconnecting: bool,
) -> Result<Once> {
    check_audio_ready(cfg).await?;
    if !reconnecting {
        emit(events, SessionEvent::Connecting);
    }
    let mut stop_rx = stop.subscribe();
    let stream = tokio::select! {
        r = timeout(Duration::from_secs(6), TcpStream::connect(addr)) => {
            r.map_err(|_| anyhow!("Could not reach {addr} (timed out). Check the address, and make sure the other PC is showing its PIN. If it is, its firewall is probably blocking the connection: on that PC, press \"Show PIN & wait\" again and allow the Windows permission prompt (or use Fix firewall)."))?
             .with_context(|| format!("Could not connect to {addr}"))?
        }
        _ = stop_rx.changed() => return Ok(Once::Stopped),
    };
    let _ = stream.set_nodelay(true);

    let local = cfg.intents();
    let mut ctrl = SecureChannel::establish(stream, pin, false).await?;
    ctrl.send(&our_hello(cfg, local.clone())).await?;
    let (peer_name, active, features, peer_version, peer_id) = match timeout(Duration::from_secs(10), ctrl.recv()).await
    {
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
            (name, active, features, app_version, device_id)
        }
        Ok(Ok(Message::Error { message })) => bail!("Peer refused: {message}"),
        Ok(Ok(other)) => bail!("Unexpected reply from peer: {other:?}"),
        Ok(Err(_)) | Err(_) => bail!("Pairing failed - most likely the PIN is wrong"),
    };
    emit(
        events,
        negotiating_event(
            cfg,
            &peer_name,
            &active,
            &features,
            peer_version.as_deref(),
            peer_id.as_deref(),
            Some(ctrl.pairing_code()),
        ),
    );

    let mut peer = RtcPeer::new(cfg.allow_loopback).await?;
    let lines: Vec<(MediaKind, Direction)> = active
        .iter()
        .map(|i| {
            (
                media_kind(i.kind),
                if i.role == Role::Send {
                    Direction::SendOnly
                } else {
                    Direction::RecvOnly
                },
            )
        })
        .collect();
    let offer = peer.create_offer(&lines)?;
    ctrl.send(&Message::Offer {
        sdp: offer,
        kinds: active.iter().map(|i| i.kind).collect(),
    })
    .await?;
    match timeout(Duration::from_secs(10), ctrl.recv()).await {
        Ok(Ok(Message::Answer { sdp })) => peer.accept_answer(&sdp)?,
        Ok(Ok(Message::Error { message })) => bail!("Peer refused: {message}"),
        Ok(Ok(other)) => bail!("Unexpected reply from peer: {other:?}"),
        Ok(Err(e)) => return Err(e.context("negotiation failed")),
        Err(_) => bail!("Timed out waiting for the peer's answer"),
    }
    Ok(Once::Media(
        run_media(
            cfg,
            peer,
            Ctrl::Tcp(ctrl),
            peer_name,
            active,
            features,
            peer_version,
            events,
            stop.clone(),
        )
        .await,
    ))
}

// ---------------------------------------------------------------------------------------------
// Media phase (shared)
// ---------------------------------------------------------------------------------------------

/// The test sound: two short notes (about 0.7 s), mixed into the sent sound.
#[derive(Debug, Default)]
struct Chime {
    pos: usize,
}

impl Chime {
    const RATE: f32 = 48_000.0;
    const LEN: usize = 48_000 * 7 / 10;
    /// When the second note starts, in seconds.
    const SECOND: f32 = 0.22;

    /// Mix the next part of the chime into `pcm` (interleaved stereo).
    fn mix(&mut self, pcm: &mut [f32]) {
        for f in pcm.as_chunks_mut::<2>().0 {
            if self.done() {
                return;
            }
            let t = self.pos as f32 / Self::RATE;
            let (freq, local) = if t < Self::SECOND {
                (880.0, t)
            } else {
                (1318.5, t - Self::SECOND)
            };
            // Quick attack, bell-like decay.
            let env = (local * 400.0).min(1.0) * (-local * 7.0).exp();
            let v = 0.3 * env * (std::f32::consts::TAU * freq * t).sin();
            f[0] = (f[0] + v).clamp(-1.0, 1.0);
            f[1] = (f[1] + v).clamp(-1.0, 1.0);
            self.pos += 1;
        }
    }

    fn done(&self) -> bool {
        self.pos >= Self::LEN
    }
}

/// Largest installer accepted from a peer.
const MAX_UPDATE_BYTES: u64 = 256 * 1024 * 1024;
/// Largest photo accepted from a phone.
const MAX_PHOTO_BYTES: usize = 48 * 1024 * 1024;
/// Raw bytes per `UpdateChunk` (base64 makes it a third bigger, well inside the frame limit).
const UPDATE_CHUNK: usize = 96 * 1024;

/// Smallest lip-sync change worth making (smaller ones would only add clicks).
const LIP_SYNC_STEP_MS: f32 = 10.0;
/// Most the received microphone is held back for lip sync.
const LIP_SYNC_MAX_MS: f32 = 250.0;

/// Extra microphone delay that lines it up with the webcam. `mic_total` already includes
/// `current_extra`, so take that out first.
fn lip_sync_extra(mic_total: f32, cam_total: f32, current_extra: f32) -> f32 {
    (cam_total - (mic_total - current_extra)).clamp(0.0, LIP_SYNC_MAX_MS)
}

/// Only digits and dots of a version, for a file name.
fn safe_version(v: &str) -> String {
    v.chars().filter(|c| c.is_ascii_digit() || *c == '.').take(20).collect()
}

fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// Send our installer to the peer in pieces, then its hash.
async fn send_installer(ctrl: &mut Ctrl, path: PathBuf) -> Result<()> {
    let data = tokio::task::spawn_blocking(move || std::fs::read(path)).await??;
    let total = data.len() as u64;
    for (i, piece) in data.chunks(UPDATE_CHUNK).enumerate() {
        ctrl.send(&Message::UpdateChunk {
            offset: (i * UPDATE_CHUNK) as u64,
            total,
            data: base64::engine::general_purpose::STANDARD.encode(piece),
        })
        .await?;
    }
    ctrl.send(&Message::UpdateEnd {
        sha256: sha256_hex(&data),
    })
    .await
}

/// Check a received installer against the hash the peer sent and save it; returns its path.
async fn save_installer(data: Vec<u8>, sha256: &str, dir: &std::path::Path, version: &str) -> Result<String> {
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

#[derive(Default)]
struct Counters {
    packets: AtomicU64,
    bytes: AtomicU64,
    lost: AtomicU64,
    /// Video: size of the most recent frame.
    width: AtomicU32,
    height: AtomicU32,
    /// Video: how long the most recently shown frame spent between arriving and being shown.
    delay_ms: AtomicU32,
}

/// Receiving side of a stream.
enum Rx {
    Audio(RxPipeline),
    Video(RxVideo),
}

impl Rx {
    fn on_packet(&mut self, p: &RxPacket, c: &Counters) {
        match self {
            Rx::Audio(a) => a.on_packet(p, c),
            Rx::Video(v) => v.on_packet(p, c),
        }
    }
}

/// Video bitrate from the loss the receiver reports: down quickly while packets are lost (a full Wi-Fi
/// link), back up slowly once they are not, never above the quality chosen.
struct RateControl {
    max: u32,
    now: u32,
    last_change: Option<Instant>,
}

impl RateControl {
    /// Loss above this means the link is full.
    const LOSSY: f32 = 0.04;
    /// Loss below this (for a while) means there is room again.
    const CLEAN: f32 = 0.01;

    fn new(max: u32) -> Self {
        Self {
            max,
            now: max,
            last_change: None,
        }
    }

    /// Take one loss reading; returns the bitrate to use.
    fn on_loss(&mut self, fraction: f32, at: Instant) -> u32 {
        let since = self.last_change.map(|t| at.saturating_duration_since(t));
        if fraction > Self::LOSSY && since.is_none_or(|d| d >= Duration::from_millis(900)) {
            self.now = ((self.now as f32 * 0.75) as u32).max(MIN_VIDEO_BPS.min(self.max));
            self.last_change = Some(at);
        } else if fraction < Self::CLEAN && self.now < self.max && since.is_none_or(|d| d >= Duration::from_secs(4)) {
            self.now = ((self.now as f32 * 1.1) as u32).min(self.max);
            self.last_change = Some(at);
        }
        self.now
    }
}

/// Smooths video presentation: frames are shown at `arrival-of-first + delay + (rtp time delta)`.
/// Late frames push the schedule back (growing the delay up to `MAX_DELAY`), and a schedule that has
/// drifted too far ahead is reset.
struct VideoPacer {
    base: Option<(u64, Instant)>,
    /// Delay the schedule aims for ([`Self::TARGET_DELAY`], or [`Self::SMOOTH_DELAY`] in smooth mode).
    target: Duration,
}

impl VideoPacer {
    const TARGET_DELAY: Duration = Duration::from_millis(50);
    /// Smooth mode: enough to hide the pauses of a busy Wi-Fi network.
    const SMOOTH_DELAY: Duration = Duration::from_millis(120);
    const MAX_DELAY: Duration = Duration::from_millis(250);

    fn new() -> Self {
        Self {
            base: None,
            target: Self::TARGET_DELAY,
        }
    }

    /// Low delay or smooth (see [`Tuning::smooth`]); the schedule drifts to the new target by itself.
    fn set_smooth(&mut self, smooth: bool) {
        self.target = if smooth { Self::SMOOTH_DELAY } else { Self::TARGET_DELAY };
    }

    /// Forget the schedule (the next frame is scheduled afresh).
    fn reset(&mut self) {
        self.base = None;
    }

    /// How long to wait before showing the frame with RTP time `media_time` (90 kHz); None = now.
    fn wait_for(&mut self, media_time: u64) -> Option<Duration> {
        let now = Instant::now();
        let target = self.target;
        let (t0, base) = *self.base.get_or_insert((media_time, now + target));
        let offset = Duration::from_micros(media_time.saturating_sub(t0) * 100 / 9);
        let due = base + offset;
        if due <= now {
            // Late: shift the whole schedule so following frames keep their spacing.
            let late = now - due;
            if late > Duration::from_millis(5) {
                self.base = Some((t0, base + late.min(Self::MAX_DELAY)));
            }
            None
        } else if due - now > Self::MAX_DELAY {
            // Far ahead (sender clock jump / long stall): restart the schedule here.
            self.base = Some((media_time, now + target));
            Some(target)
        } else {
            let wait = due - now;
            // Running ahead of the target: let the schedule drift back so a burst of lateness long ago
            // does not leave the picture permanently delayed.
            if wait > target {
                let pull = (wait - target).min(Duration::from_millis(2));
                self.base = Some((t0, base - pull));
            }
            Some(wait)
        }
    }
}

/// Video is decoded on its own thread so a slow decode/preview can never delay audio packets
/// (which share the dispatch task).
///
/// Latency is bounded: when the thread falls behind (slow decode, a preview that can't keep up, a
/// burst after a Wi-Fi stall) it still decodes every queued frame - H.264 needs them as references -
/// but skips pacing and showing all but the newest, so the picture jumps to "now" instead of
/// replaying a backlog. If frames had to be dropped it asks the sender for a keyframe.
struct RxVideo {
    tx: std::sync::mpsc::SyncSender<(RxPacket, Instant)>,
    pending: Arc<AtomicUsize>,
    stream: usize,
    pli: Option<mpsc::UnboundedSender<usize>>,
    last_pli: Option<Instant>,
    seen_first: bool,
}

impl RxVideo {
    /// More frames than this waiting means we are behind: skip showing the older ones.
    const BEHIND: usize = 2;
    /// Frames queued before new ones are dropped (a keyframe is requested then).
    const QUEUE: usize = 12;
    /// Even while catching up, show a frame at least this often.
    const CATCH_UP_SHOW: Duration = Duration::from_millis(100);

    fn new(
        mut dec: VideoDecoder,
        make_sink: impl FnOnce() -> Result<VideoSink> + Send + 'static,
        on_error: impl FnOnce(anyhow::Error) + Send + 'static,
        c: Arc<Counters>,
        stream: usize,
        pli: Option<mpsc::UnboundedSender<usize>>,
        tuning: Arc<Tuning>,
    ) -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel::<(RxPacket, Instant)>(Self::QUEUE);
        let pending = Arc::new(AtomicUsize::new(0));
        let pending_thread = pending.clone();
        std::thread::Builder::new()
            .name("video-decode".into())
            .spawn(move || {
                let mut sink = match make_sink() {
                    Ok(s) => s,
                    Err(e) => {
                        on_error(e);
                        return;
                    }
                };
                let mut pacer = VideoPacer::new();
                let mut last_shown = Instant::now();
                while let Ok((p, arrived)) = rx.recv() {
                    pacer.set_smooth(tuning.smooth.load(Ordering::Relaxed));
                    let behind = pending_thread.fetch_sub(1, Ordering::Relaxed) > Self::BEHIND + 1;
                    match dec.decode(&p.data) {
                        Ok(Some(f)) => {
                            if behind && last_shown.elapsed() < Self::CATCH_UP_SHOW {
                                continue; // decoded (reference kept), but not worth showing
                            }
                            if behind {
                                pacer.reset(); // jump to the present; pace again once caught up
                            } else if let Some(wait) = pacer.wait_for(p.media_time) {
                                // Show frames at the cadence the camera produced them, not as they arrive.
                                std::thread::sleep(wait);
                            }
                            c.width.store(f.width, Ordering::Relaxed);
                            c.height.store(f.height, Ordering::Relaxed);
                            sink.write(&f);
                            c.packets.fetch_add(1, Ordering::Relaxed);
                            c.delay_ms.store(
                                arrived.elapsed().as_millis().min(u32::MAX as u128) as u32,
                                Ordering::Relaxed,
                            );
                            last_shown = Instant::now();
                        }
                        Ok(None) => {}
                        Err(e) => debug!("video decode error: {e}"),
                    }
                }
            })
            .expect("spawn video decode thread");
        Self {
            tx,
            pending,
            stream,
            pli,
            last_pli: None,
            seen_first: false,
        }
    }

    /// Ask the sender for a keyframe (at most about once a second).
    fn request_keyframe(&mut self) {
        let now = Instant::now();
        if self
            .last_pli
            .is_some_and(|t| now.duration_since(t) < Duration::from_secs(1))
        {
            return;
        }
        self.last_pli = Some(now);
        if let Some(pli) = &self.pli {
            let _ = pli.send(self.stream);
        }
    }

    fn on_packet(&mut self, p: &RxPacket, c: &Counters) {
        if !self.seen_first {
            self.seen_first = true;
            self.request_keyframe(); // a clean start regardless of where the sender is in its GOP
        }
        if !p.contiguous {
            c.lost.fetch_add(1, Ordering::Relaxed);
            self.request_keyframe();
        }
        c.bytes.fetch_add(p.data.len() as u64, Ordering::Relaxed);
        self.pending.fetch_add(1, Ordering::Relaxed);
        if self.tx.try_send((p.clone(), Instant::now())).is_err() {
            self.pending.fetch_sub(1, Ordering::Relaxed);
            c.lost.fetch_add(1, Ordering::Relaxed); // decoder busy: drop and resync on a keyframe
            self.request_keyframe();
        }
    }
}

struct RxPipeline {
    mutes: Arc<Mutes>,
    tuning: Arc<Tuning>,
    kind: StreamKind,
    dec: AudioDecoder,
    playout: Arc<Mutex<Playout>>,
    last_time: Option<u64>,
    /// Samples per channel in the previous packet (10 ms from us, usually 20 ms from a phone's browser).
    last_n: u64,
    scratch: Vec<f32>,
}

impl RxPipeline {
    fn on_packet(&mut self, p: &RxPacket, c: &Counters) {
        let frame = self.last_n.max(1);
        if let Some(last) = self.last_time {
            if p.media_time <= last {
                return; // duplicate / late
            }
            let gap = ((p.media_time - last) / frame).saturating_sub(1);
            if gap > 0 {
                c.lost.fetch_add(gap, Ordering::Relaxed);
                // Conceal short losses; for long gaps let the playout buffer re-sync.
                if gap <= 5 {
                    for _ in 0..gap {
                        if self.dec.decode(None, &mut self.scratch).is_ok() {
                            self.playout.lock().unwrap().push(&self.scratch[..FRAME_VALUES]);
                        }
                    }
                }
            }
        }
        self.last_time = Some(p.media_time);
        match self.dec.decode(Some(&p.data), &mut self.scratch) {
            Ok(n) if n > 0 => {
                self.last_n = n as u64;
                let volume = self.tuning.volume(self.kind);
                if self.mutes.get(self.kind) {
                    self.scratch[..n * 2].fill(0.0);
                } else if (volume - 1.0).abs() > 0.005 {
                    for v in &mut self.scratch[..n * 2] {
                        *v = (*v * volume).clamp(-1.0, 1.0);
                    }
                }
                self.playout.lock().unwrap().push(&self.scratch[..n * 2]);
            }
            Ok(_) => {}
            Err(e) => debug!("opus decode error: {e}"),
        }
        c.packets.fetch_add(1, Ordering::Relaxed);
        c.bytes.fetch_add(p.data.len() as u64, Ordering::Relaxed);
    }
}

/// Everything that belongs to one running stream.
struct Running {
    kind: StreamKind,
    role: Role,
    counters: Arc<Counters>,
    meter: Arc<Meter>,
    playout: Arc<Mutex<Playout>>,
    /// Sent streams: capture delay (audio, from WASAPI timestamps) or encode time (video).
    source_ms: Arc<Gauge>,
    /// Sent audio: the encoder's look-ahead, a fixed part of the delay.
    fixed_ms: f32,
    /// Received audio: delay of the output device.
    output_ms: Arc<Gauge>,
    encoder: Option<String>,
}

/// How a media phase ended, so the caller can decide whether to reconnect.
struct MediaEnd {
    result: Result<String>,
    /// The user pressed Stop on this device.
    user_stopped: bool,
    /// The other side said goodbye on purpose.
    peer_said_bye: bool,
    /// A local device failed; coming back would fail the same way.
    fatal: bool,
}

impl MediaEnd {
    fn should_reconnect(&self, cfg: &SessionConfig) -> bool {
        cfg.reconnect && !self.user_stopped && !self.peer_said_bye && !self.fatal
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_media(
    cfg: &SessionConfig,
    peer: RtcPeer,
    ctrl: Ctrl,
    peer_name: String,
    active: Vec<StreamIntent>,
    features: Vec<String>,
    peer_version: Option<String>,
    events: &Events,
    outer_stop: Arc<watch::Sender<bool>>,
) -> MediaEnd {
    // This media phase has its own stop signal; the user's Stop is forwarded into it. That way we can
    // tell "the user stopped" from "the connection ended" and reconnect only in the second case.
    let stop = Arc::new(watch::channel(false).0);
    let fatal = Arc::new(AtomicBool::new(false));
    let peer_bye = Arc::new(AtomicBool::new(false));
    let forward = {
        let (outer, inner) = (outer_stop.clone(), stop.clone());
        let mut rx = outer.subscribe();
        tokio::spawn(async move {
            loop {
                if *rx.borrow() {
                    let _ = inner.send(true);
                    break;
                }
                if rx.changed().await.is_err() {
                    break;
                }
            }
        })
    };
    let result = run_media_inner(
        cfg,
        peer,
        ctrl,
        peer_name,
        active,
        features,
        peer_version,
        events,
        stop,
        fatal.clone(),
        peer_bye.clone(),
    )
    .await;
    forward.abort();
    MediaEnd {
        result,
        user_stopped: *outer_stop.borrow(),
        peer_said_bye: peer_bye.load(Ordering::SeqCst),
        fatal: fatal.load(Ordering::SeqCst),
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_media_inner(
    cfg: &SessionConfig,
    mut peer: RtcPeer,
    mut ctrl: Ctrl,
    peer_name: String,
    active: Vec<StreamIntent>,
    peer_features: Vec<String>,
    peer_version: Option<String>,
    events: &Events,
    stop: Arc<watch::Sender<bool>>,
    fatal: Arc<AtomicBool>,
    peer_bye: Arc<AtomicBool>,
) -> Result<String> {
    let (frames_tx, mut frames_rx) = mpsc::channel::<(usize, Vec<u8>)>(128);
    let (pev_tx, mut pev_rx) = mpsc::unbounded_channel::<PeerEvent>();
    let pli_tx = peer.keyframe_requester();
    let tuning = cfg.tuning.clone();
    // Delay readings go to the peer only if it understands them (an older app would end the session).
    let peer_reads_latency = peer_features.iter().any(|f| f == FEATURE_LATENCY);
    // Round trip to the peer (ICE keep-alives) in microseconds; 0 until measured.
    let rtt_us = Arc::new(AtomicU32::new(0));
    // Per stream kind, what the peer reported: (its capture delay, its whole-path estimate).
    let peer_delay: Arc<Mutex<[PeerDelay; 3]>> = Arc::new(Mutex::new([(None, None); 3]));
    // What the network can carry for video, from the loss the peer reports (bits/s, 0 = no reading yet).
    let video_bps = Arc::new(AtomicU32::new(0));
    // Messages for the peer from the stats task (sent by the control task, which owns the channel).
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Message>();

    // Builds a fresh one-shot error handler for each audio thread.
    let make_fail = {
        let (events, stop, fatal) = (events.clone(), stop.clone(), fatal.clone());
        move || {
            let (events, stop, fatal) = (events.clone(), stop.clone(), fatal.clone());
            move |e: anyhow::Error| {
                emit(
                    &events,
                    SessionEvent::Error {
                        message: format!("Audio device error: {e:#}"),
                    },
                );
                fatal.store(true, Ordering::SeqCst);
                let _ = stop.send(true);
            }
        }
    };

    let make_warn = {
        let events = events.clone();
        move || {
            let events = events.clone();
            move |message: String| emit(&events, SessionEvent::Warning { message })
        }
    };

    // --- audio side, one pipeline per active stream -----------------------------------------
    let mut running: Vec<Running> = Vec::new();
    let mut rx_pipes: Vec<Option<Rx>> = Vec::new();
    // Capture/render threads; dropping them stops and joins each one.
    let mut guards: Vec<Box<dyn std::any::Any + Send>> = Vec::new();
    // Per stream: set to make the video encoder emit a keyframe (peer joined / asked / packet dropped).
    let key_flags: Vec<Arc<AtomicBool>> = active.iter().map(|_| Arc::new(AtomicBool::new(true))).collect();

    for (idx, intent) in active.iter().enumerate() {
        let sc = cfg
            .stream_for(intent.kind)
            .ok_or_else(|| anyhow!("internal: no config for {:?}", intent.kind))?;
        let counters = Arc::new(Counters::default());
        let meter = Arc::new(Meter::default());
        let playout = Arc::new(Mutex::new(Playout::new(cfg.playout)));
        let source_ms = Arc::new(Gauge::default());
        let output_ms = Arc::new(Gauge::default());
        let mut fixed_ms = 0.0;
        let mut encoder_name = None;

        match (intent.role, intent.kind) {
            (Role::Send, StreamKind::Camera) => {
                let v = sc.video;
                let mut enc = VideoEncoder::new(v.width, v.height, v.fps, v.bitrate_bps)?;
                encoder_name = Some(enc.kind().to_string());
                let mut enc_size = (v.width, v.height);
                let (c, tx, key) = (counters.clone(), frames_tx.clone(), key_flags[idx].clone());
                let mutes = cfg.mutes.clone();
                let (encode_ms, allowed_bps) = (source_ms.clone(), video_bps.clone());
                let mut bitrate = v.bitrate_bps;
                let mut black: Vec<u8> = Vec::new();
                let c_size = counters.clone();
                let on_frame = move |nv12: &[u8], width: u32, height: u32| {
                    if (width, height) != enc_size {
                        // The camera gives another size than planned (it cannot film 1080p, or another camera
                        // was chosen): start an encoder for that size, at a bitrate scaled to the picture.
                        let scaled = (v.bitrate_bps as u64 * (width * height) as u64
                            / (v.width * v.height).max(1) as u64) as u32;
                        match VideoEncoder::new(width, height, v.fps, scaled.max(MIN_VIDEO_BPS)) {
                            Ok(e) => {
                                enc = e;
                                enc_size = (width, height);
                                c_size.width.store(width, Ordering::Relaxed);
                                c_size.height.store(height, Ordering::Relaxed);
                            }
                            Err(e) => {
                                debug!("video encoder for {width}x{height}: {e:#}");
                                return;
                            }
                        }
                    }
                    if key.swap(false, Ordering::Relaxed) {
                        enc.request_keyframe();
                    }
                    // Follow what the network can carry: never above the chosen quality, never so low
                    // that the picture falls apart (frames are dropped instead below that).
                    let allowed = allowed_bps.load(Ordering::Relaxed);
                    if allowed > 0 {
                        let want = (allowed as f32 * 0.85) as u32;
                        let top = (v.bitrate_bps as u64 * (enc_size.0 * enc_size.1) as u64
                            / (v.width * v.height).max(1) as u64) as u32;
                        let want = want.clamp(MIN_VIDEO_BPS.min(top), top);
                        // Small changes are not worth disturbing the encoder's rate control for.
                        if want.abs_diff(bitrate) > bitrate / 10 {
                            bitrate = want;
                            enc.set_bitrate(bitrate);
                        }
                    }
                    let started = Instant::now();
                    let frame = if mutes.get(StreamKind::Camera) {
                        // Camera off: a black picture (BT.709 limited range) keeps the stream alive.
                        if black.len() != nv12.len() {
                            let luma = nv12.len() * 2 / 3;
                            black = vec![16u8; luma];
                            black.resize(nv12.len(), 128);
                        }
                        &black[..]
                    } else {
                        nv12
                    };
                    match enc.encode(frame) {
                        Ok(frames) => {
                            for ef in frames {
                                let len = ef.data.len() as u64;
                                if tx.try_send((idx, ef.data)).is_ok() {
                                    c.packets.fetch_add(1, Ordering::Relaxed);
                                    c.bytes.fetch_add(len, Ordering::Relaxed);
                                } else {
                                    key.store(true, Ordering::Relaxed); // we dropped a frame: resync the decoder
                                }
                            }
                        }
                        Err(e) => debug!("video encode error: {e}"),
                    }
                    encode_ms.record(started.elapsed().as_secs_f32() * 1000.0);
                };
                counters.width.store(v.width, Ordering::Relaxed);
                counters.height.store(v.height, Ordering::Relaxed);
                match &sc.source {
                    SourceKind::TestPattern => {
                        let mut on_frame = on_frame;
                        guards.push(Box::new(video::spawn_test_pattern(
                            v.width,
                            v.height,
                            v.fps,
                            move |nv12: &[u8]| on_frame(nv12, v.width, v.height),
                        )));
                    }
                    _ => {
                        let mut on_frame = on_frame;
                        let mut converted = Vec::new();
                        let (w, h) = (v.width, v.height);
                        let (ev_cam, stop_cam, fatal_cam) = (events.clone(), stop.clone(), fatal.clone());
                        let cam_mutes = cfg.mutes.clone();
                        guards.push(Box::new(camera::spawn_camera(
                            cfg.devices.slot(StreamKind::Camera, sc.device_id.clone()),
                            w,
                            h,
                            v.fps,
                            move |f| {
                                // Everything downstream assumes BT.709 limited range.
                                if video::convert_to_canonical(f.nv12, f.width, f.height, f.color, &mut converted) {
                                    on_frame(&converted, f.width, f.height);
                                } else {
                                    on_frame(f.nv12, f.width, f.height);
                                }
                            },
                            make_warn(),
                            move |e| {
                                emit(
                                    &ev_cam,
                                    SessionEvent::Error {
                                        message: format!("Camera error: {e:#}"),
                                    },
                                );
                                fatal_cam.store(true, Ordering::SeqCst);
                                let _ = stop_cam.send(true);
                            },
                            // Camera off lets go of the camera (its light goes out; another connection can use it).
                            move || cam_mutes.get(StreamKind::Camera),
                        )));
                    }
                }
                rx_pipes.push(None);
            }
            (Role::Play, StreamKind::Camera) => {
                let sink_kind = sc.sink.clone();
                let ev = events.clone();
                let preview = move || {
                    let ev = ev.clone();
                    VideoSink::Preview {
                        emit: Box::new(move |jpeg_base64| {
                            emit(
                                &ev,
                                SessionEvent::Preview {
                                    kind: StreamKind::Camera,
                                    jpeg_base64,
                                },
                            )
                        }),
                        last: None,
                    }
                };
                let ev_vcam = events.clone();
                let virtual_sink = move || -> Result<VideoSink> {
                    Ok(VideoSink::Virtual {
                        _camera: crate::vcam::VirtualCamera::start(crate::vcam::CAMERA_NAME)?,
                        feeder: crate::vcam::Feeder::new(move |message| {
                            emit(&ev_vcam, SessionEvent::Warning { message })
                        }),
                    })
                };
                // Built on the video thread so the COM objects of the virtual camera stay on one thread.
                let make_sink = move || -> Result<VideoSink> {
                    Ok(match sink_kind {
                        SinkKind::VideoFile(path) => VideoSink::File { path, written: 0 },
                        SinkKind::Preview => preview(),
                        SinkKind::Device => virtual_sink()?,
                        SinkKind::DeviceAndPreview => VideoSink::Multi(vec![preview(), virtual_sink()?]),
                        SinkKind::Wav(_) => VideoSink::Null,
                    })
                };
                let (ev_err, stop_err, fatal_err) = (events.clone(), stop.clone(), fatal.clone());
                let on_error = move |e: anyhow::Error| {
                    emit(
                        &ev_err,
                        SessionEvent::Error {
                            message: format!("{e:#}"),
                        },
                    );
                    fatal_err.store(true, Ordering::SeqCst);
                    let _ = stop_err.send(true);
                };
                rx_pipes.push(Some(Rx::Video(RxVideo::new(
                    VideoDecoder::new()?,
                    make_sink,
                    on_error,
                    counters.clone(),
                    idx,
                    Some(pli_tx.clone()),
                    tuning.clone(),
                ))));
            }
            (Role::Send, _) => {
                let mut enc = AudioEncoder::new(sc.profile())?;
                fixed_ms = enc.lookahead_ms();
                let (c, m, tx) = (counters.clone(), meter.clone(), frames_tx.clone());
                let (mutes, kind, tuning) = (cfg.mutes.clone(), intent.kind, tuning.clone());
                let mut silence: Vec<f32> = Vec::new();
                // A sent microphone can be cleaned up (noise suppression, automatic level) on the way out.
                let mut voice = (kind == StreamKind::Microphone).then(Voice::new);
                let mut cleaned: Vec<f32> = Vec::new();
                // The sent sound carries the test chime when asked (see `SessionHandle::test_sound`).
                let actions = cfg.actions.clone();
                let mut chime: Option<Chime> = None;
                let mut mixed: Vec<f32> = Vec::new();
                let on_frame = move |pcm: &[f32]| {
                    let (denoise, auto_level) = (
                        tuning.denoise.load(Ordering::Relaxed),
                        tuning.auto_level.load(Ordering::Relaxed),
                    );
                    let pcm = if mutes.get(kind) {
                        silence.resize(pcm.len(), 0.0);
                        &silence[..]
                    } else if let Some(v) = voice.as_mut().filter(|_| denoise || auto_level) {
                        cleaned.clear();
                        cleaned.extend_from_slice(pcm);
                        v.process(&mut cleaned, denoise, auto_level);
                        &cleaned[..]
                    } else {
                        pcm
                    };
                    if kind == StreamKind::SystemAudio && actions.chime.swap(false, Ordering::Relaxed) {
                        chime = Some(Chime::default());
                    }
                    let pcm = match chime.as_mut() {
                        Some(c) => {
                            mixed.clear();
                            mixed.extend_from_slice(pcm);
                            c.mix(&mut mixed);
                            &mixed[..]
                        }
                        None => pcm,
                    };
                    if chime.as_ref().is_some_and(Chime::done) {
                        chime = None;
                    }
                    m.update(pcm);
                    if let Ok(pkt) = enc.encode(pcm) {
                        let len = pkt.len() as u64;
                        if tx.try_send((idx, pkt.to_vec())).is_ok() {
                            c.packets.fetch_add(1, Ordering::Relaxed);
                            c.bytes.fetch_add(len, Ordering::Relaxed);
                        }
                    }
                };
                guards.push(match &sc.source {
                    SourceKind::Tone { freq_hz, amplitude } => {
                        Box::new(audio::spawn_tone(*freq_hz, *amplitude, on_frame))
                    }
                    _ => Box::new(audio::spawn_capture(
                        sc.capture_source(),
                        cfg.devices.slot(intent.kind, sc.device_id.clone()),
                        source_ms.clone(),
                        on_frame,
                        make_warn(),
                        make_fail(),
                    )),
                });
                rx_pipes.push(None);
            }
            (Role::Play, _) => {
                guards.push(match &sc.sink {
                    SinkKind::Wav(path) => {
                        Box::new(audio::spawn_wav_sink(path.clone(), playout.clone(), meter.clone())?)
                    }
                    _ => Box::new(audio::spawn_renderer(
                        cfg.devices.slot(intent.kind, sc.device_id.clone()),
                        playout.clone(),
                        meter.clone(),
                        output_ms.clone(),
                        make_warn(),
                        make_fail(),
                    )),
                });
                rx_pipes.push(Some(Rx::Audio(RxPipeline {
                    mutes: cfg.mutes.clone(),
                    tuning: tuning.clone(),
                    kind: intent.kind,
                    dec: AudioDecoder::new()?,
                    playout: playout.clone(),
                    last_time: None,
                    last_n: FRAME_SAMPLES as u64,
                    scratch: vec![0f32; FRAME_VALUES * 6],
                })));
            }
        }
        running.push(Running {
            kind: intent.kind,
            role: intent.role,
            counters,
            meter,
            playout,
            source_ms,
            fixed_ms,
            output_ms,
            encoder: encoder_name,
        });
    }
    let counters_all: Vec<Arc<Counters>> = running.iter().map(|r| r.counters.clone()).collect();

    // --- control channel: detect peer leaving, send Bye on stop -------------------------------
    let sends_sound = active
        .iter()
        .any(|i| i.kind == StreamKind::SystemAudio && i.role == Role::Send);
    let plays_sound = active
        .iter()
        .any(|i| i.kind == StreamKind::SystemAudio && i.role == Role::Play);
    let peer_has = |f: &str| peer_features.iter().any(|x| x == f);
    let (peer_test_sound, peer_update) = (peer_has(FEATURE_TEST_SOUND), peer_has(FEATURE_UPDATE));
    let ctrl_task = {
        let stop = stop.clone();
        let crash = cfg.crash.clone();
        let mut stop_rx = stop.subscribe();
        let peer_delay = peer_delay.clone();
        let actions = cfg.actions.clone();
        let events = events.clone();
        let (update_file, update_dir) = (cfg.update_file.clone(), cfg.update_dir.clone());
        let peer_version = peer_version.clone();
        tokio::spawn(async move {
            // The peer's installer while it arrives (only after we asked for it).
            let mut incoming: Option<Vec<u8>> = None;
            let mut progress_step = 0u64;
            // A photo from the phone while it arrives: (pieces expected, bytes so far).
            let mut photo: Option<(u32, Vec<u8>)> = None;
            loop {
                tokio::select! {
                    m = ctrl.recv() => match m {
                        Ok(Message::Bye) => { peer_bye.store(true, Ordering::SeqCst); let _ = stop.send(true); break; }
                        Ok(Message::TestSound) => {
                            if sends_sound {
                                actions.chime.store(true, Ordering::Relaxed);
                            }
                        }
                        Ok(Message::UpdateRequest) => {
                            if let Some(path) = update_file.clone() {
                                if send_installer(&mut ctrl, path).await.is_err() {
                                    let _ = stop.send(true);
                                    break;
                                }
                            }
                        }
                        Ok(Message::UpdateChunk { offset, total, data }) => {
                            let Some(buf) = incoming.as_mut() else { continue };
                            let piece = base64::engine::general_purpose::STANDARD.decode(data.as_bytes());
                            match piece {
                                Ok(piece) if total <= MAX_UPDATE_BYTES && offset == buf.len() as u64
                                    && buf.len() as u64 + piece.len() as u64 <= total => {
                                    buf.extend_from_slice(&piece);
                                    let step = buf.len() as u64 * 50 / total.max(1);
                                    if step != progress_step {
                                        progress_step = step;
                                        emit(&events, SessionEvent::UpdateProgress { received: buf.len() as u64, total });
                                    }
                                }
                                _ => {
                                    incoming = None;
                                    emit(&events, SessionEvent::Warning { message: "The update from the other PC arrived damaged. Try again.".into() });
                                }
                            }
                        }
                        Ok(Message::UpdateEnd { sha256 }) => {
                            let Some(buf) = incoming.take() else { continue };
                            let version = safe_version(peer_version.as_deref().unwrap_or_default());
                            match save_installer(buf, &sha256, &update_dir, &version).await {
                                Ok(path) => emit(&events, SessionEvent::UpdateReady { path, version }),
                                Err(e) => emit(&events, SessionEvent::Warning { message: format!("The update could not be saved: {e:#}") }),
                            }
                        }
                        Ok(Message::PhotoChunk { index, count, data }) => {
                            if index == 0 {
                                photo = Some((count, Vec::new()));
                            }
                            let piece = base64::engine::general_purpose::STANDARD.decode(data.as_bytes());
                            let ok = match (photo.as_mut(), piece) {
                                (Some((n, buf)), Ok(piece)) if *n == count && count <= 4096 && index < count
                                    && buf.len() + piece.len() <= MAX_PHOTO_BYTES => {
                                    buf.extend_from_slice(&piece);
                                    true
                                }
                                _ => false,
                            };
                            if !ok {
                                photo = None;
                            } else if index + 1 == count {
                                if let Some((_, jpeg)) = photo.take() {
                                    emit(&events, SessionEvent::Photo { jpeg });
                                }
                            }
                        }
                        Ok(Message::Latency { kind, capture_ms, total_ms }) => {
                            let mut d = peer_delay.lock().unwrap();
                            let slot = &mut d[Mutes::slot(kind)];
                            // Each reading carries one of the two; keep the other one.
                            slot.0 = capture_ms.or(slot.0);
                            slot.1 = total_ms.or(slot.1);
                        }
                        Err(_) => { let _ = stop.send(true); break; }
                        Ok(_) => {}
                    },
                    Some(m) = out_rx.recv() => {
                        if ctrl.send(&m).await.is_err() {
                            let _ = stop.send(true);
                            break;
                        }
                    }
                    _ = actions.notify.notified() => {
                        if actions.chime_from_peer.swap(false, Ordering::SeqCst) {
                            if sends_sound {
                                actions.chime.store(true, Ordering::Relaxed);
                            } else if plays_sound && peer_test_sound {
                                if ctrl.send(&Message::TestSound).await.is_err() {
                                    let _ = stop.send(true);
                                    break;
                                }
                            } else if plays_sound {
                                emit(&events, SessionEvent::Warning { message: "The other side's Crosswire is too old to send a test sound.".into() });
                            }
                        }
                        if actions.update.swap(false, Ordering::SeqCst) && peer_update && incoming.is_none() {
                            incoming = Some(Vec::new());
                            progress_step = 0;
                            if ctrl.send(&Message::UpdateRequest).await.is_err() {
                                let _ = stop.send(true);
                                break;
                            }
                        }
                    }
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow() {
                            if !crash.load(Ordering::SeqCst) {
                                let _ = ctrl.send(&Message::Bye).await;
                                // The connection may have ended because the peer is leaving, and its goodbye can
                                // still be on the way (or here, unread: `select!` picks among ready branches at
                                // random). Listen for it briefly, so a Stop on the other side is not taken for a
                                // dropped connection that this side would wait to reconnect.
                                let until = tokio::time::Instant::now() + Duration::from_millis(500);
                                while let Ok(m) = tokio::time::timeout_at(until, ctrl.recv()).await {
                                    match m {
                                        Ok(Message::Bye) => {
                                            peer_bye.store(true, Ordering::SeqCst);
                                            break;
                                        }
                                        Ok(_) => {}
                                        Err(_) => break,
                                    }
                                }
                            }
                            ctrl.shutdown().await;
                            break;
                        }
                    }
                }
            }
        })
    };

    // --- peer event dispatch (connection state + incoming audio) ------------------------------
    let dispatch_task = {
        let (events, stop) = (events.clone(), stop.clone());
        let peer_name = peer_name.clone();
        let key_flags = key_flags.clone();
        let (rtt_us, video_bps) = (rtt_us.clone(), video_bps.clone());
        // The sent webcam (if any) follows the loss the peer reports.
        let video_stream = active
            .iter()
            .position(|i| i.kind == StreamKind::Camera && i.role == Role::Send);
        let mut rate_control = video_stream
            .and_then(|_| cfg.stream_for(StreamKind::Camera))
            .map(|sc| RateControl::new(sc.video.bitrate_bps));
        tokio::spawn(async move {
            while let Some(ev) = pev_rx.recv().await {
                match ev {
                    PeerEvent::Connected => {
                        info!("media connected to {peer_name}");
                        // Frames sent before the connection came up were dropped: start video with a keyframe.
                        for k in &key_flags {
                            k.store(true, Ordering::Relaxed);
                        }
                        emit(
                            &events,
                            SessionEvent::Streaming {
                                peer: peer_name.clone(),
                            },
                        );
                    }
                    PeerEvent::Disconnected => {
                        emit(
                            &events,
                            SessionEvent::Warning {
                                message: "Connection to peer lost".into(),
                            },
                        );
                        let _ = stop.send(true);
                    }
                    PeerEvent::Packet(p) => {
                        if let Some(Some(rx)) = rx_pipes.get_mut(p.stream) {
                            rx.on_packet(&p, &counters_all[p.stream]);
                        }
                    }
                    PeerEvent::KeyframeRequest { stream } => {
                        if let Some(k) = key_flags.get(stream) {
                            k.store(true, Ordering::Relaxed);
                        }
                    }
                    PeerEvent::RoundTrip(rtt) => {
                        rtt_us.store(rtt.as_micros().clamp(1, u32::MAX as u128) as u32, Ordering::Relaxed);
                    }
                    PeerEvent::SendLoss { stream, fraction } => {
                        if let Some(rate) = rate_control.as_mut().filter(|_| Some(stream) == video_stream) {
                            video_bps.store(rate.on_loss(fraction, Instant::now()), Ordering::Relaxed);
                        }
                    }
                }
            }
        })
    };

    // --- stats ------------------------------------------------------------------------------
    let stats_task = {
        let events = events.clone();
        let tuning = tuning.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_millis(500));
            let mut last_bytes = vec![0u64; running.len()];
            let mut last_packets = vec![0u64; running.len()];
            let mut ticks = 0u64;
            loop {
                tick.tick().await;
                ticks += 1;
                let smooth = tuning.smooth.load(Ordering::Relaxed);
                let rtt = rtt_us.load(Ordering::Relaxed);
                let network_ms = (rtt > 0).then(|| rtt as f32 / 2000.0);
                let reported = *peer_delay.lock().unwrap();
                // Received microphone and webcam delays, for lip sync below.
                let (mut mic_total, mut cam_total) = (None, None);
                for (i, r) in running.iter().enumerate() {
                    let bytes = r.counters.bytes.load(Ordering::Relaxed);
                    let kbps = (bytes - last_bytes[i]) as f32 * 8.0 / 0.5 / 1000.0;
                    last_bytes[i] = bytes;
                    let packets = r.counters.packets.load(Ordering::Relaxed);
                    let fps = if r.kind == StreamKind::Camera {
                        (packets - last_packets[i]) as f32 / 0.5
                    } else {
                        0.0
                    };
                    last_packets[i] = packets;
                    let ps = {
                        let mut p = r.playout.lock().unwrap();
                        p.set_smooth(smooth);
                        p.stats()
                    };
                    let buffer_ms = match (r.role, r.kind) {
                        // Video: measured arrival-to-display delay (there is no playout buffer).
                        (Role::Play, StreamKind::Camera) => r.counters.delay_ms.load(Ordering::Relaxed) as f32,
                        (Role::Play, _) => ps.fill_ms,
                        _ => 0.0,
                    };
                    let (peer_capture, peer_total) = reported[Mutes::slot(r.kind)];
                    let (delay_ms, delay) = match r.role {
                        Role::Send => {
                            let sender_ms = r.source_ms.get().map(|ms| ms + r.fixed_ms);
                            (
                                peer_total,
                                DelayParts {
                                    sender_ms,
                                    network_ms,
                                    ..Default::default()
                                },
                            )
                        }
                        Role::Play => {
                            let output_ms = if r.kind == StreamKind::Camera {
                                None
                            } else {
                                r.output_ms.get()
                            };
                            let parts = DelayParts {
                                sender_ms: peer_capture,
                                network_ms,
                                buffer_ms: Some(buffer_ms),
                                output_ms,
                                partial: peer_capture.is_none()
                                    || network_ms.is_none()
                                    || (r.kind != StreamKind::Camera && output_ms.is_none()),
                            };
                            let total = parts.sender_ms.unwrap_or(0.0)
                                + parts.network_ms.unwrap_or(0.0)
                                + buffer_ms
                                + parts.output_ms.unwrap_or(0.0);
                            if packets > 0 {
                                match r.kind {
                                    StreamKind::Microphone => mic_total = Some(total),
                                    StreamKind::Camera => cam_total = Some(total),
                                    StreamKind::SystemAudio => {}
                                }
                            }
                            ((packets > 0).then_some(total), parts)
                        }
                    };
                    // About once a second, tell the peer our side of each stream.
                    if peer_reads_latency && ticks.is_multiple_of(2) {
                        let msg = match r.role {
                            Role::Send => delay.sender_ms.map(|ms| Message::Latency {
                                kind: r.kind,
                                capture_ms: Some(ms),
                                total_ms: None,
                            }),
                            Role::Play => delay_ms.map(|ms| Message::Latency {
                                kind: r.kind,
                                capture_ms: None,
                                total_ms: Some(ms),
                            }),
                        };
                        if let Some(m) = msg {
                            let _ = out_tx.send(m);
                        }
                    }
                    emit(
                        &events,
                        SessionEvent::Stats(StatsSnapshot {
                            kind: r.kind,
                            role: r.role,
                            level: r.meter.take(),
                            kbps,
                            packets,
                            lost: r.counters.lost.load(Ordering::Relaxed),
                            buffer_ms,
                            underruns: ps.underruns,
                            overruns: ps.overruns,
                            fps,
                            width: r.counters.width.load(Ordering::Relaxed),
                            height: r.counters.height.load(Ordering::Relaxed),
                            delay_ms,
                            delay,
                            encoder: r.encoder.clone(),
                        }),
                    );
                }
                // Lip sync: hold the received microphone back until it matches the received webcam.
                if let Some(mic) = running
                    .iter()
                    .find(|r| r.role == Role::Play && r.kind == StreamKind::Microphone)
                {
                    let mut p = mic.playout.lock().unwrap();
                    let current = p.extra_delay_ms();
                    let want = match (tuning.lip_sync.load(Ordering::Relaxed), mic_total, cam_total) {
                        (true, Some(mic), Some(cam)) => {
                            let target = lip_sync_extra(mic, cam, current);
                            // Move a third of the way each tick so one noisy reading does not jump.
                            current + (target - current) / 3.0
                        }
                        _ => 0.0,
                    };
                    if (want - current).abs() >= LIP_SYNC_STEP_MS || (want == 0.0 && current != 0.0) {
                        p.set_extra_delay_ms(want);
                    }
                }
            }
        })
    };

    // --- drive the connection until it ends -------------------------------------------------
    let mut stop_rx = stop.subscribe();
    let result = peer.run(&mut frames_rx, &pev_tx, &mut stop_rx).await;
    let _ = stop.send(true);
    drop(pev_tx);
    let _ = timeout(Duration::from_secs(2), ctrl_task).await;
    stats_task.abort();
    dispatch_task.abort();
    drop(guards);
    result.map(|_| "session ended".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_flow_per_stream() {
        let mut s = StreamConfig::new(StreamKind::SystemAudio, Role::Send);
        assert_eq!(s.device_flow(), Some(Flow::Output)); // loopback of an output device
        s.source = SourceKind::Tone {
            freq_hz: 440.0,
            amplitude: 0.1,
        };
        assert_eq!(s.device_flow(), None);

        let m = StreamConfig::new(StreamKind::Microphone, Role::Send);
        assert_eq!(m.device_flow(), Some(Flow::Input));

        let mut p = StreamConfig::new(StreamKind::Microphone, Role::Play);
        assert_eq!(p.device_flow(), Some(Flow::Output)); // e.g. into a virtual cable
        p.sink = SinkKind::Wav("x.wav".into());
        assert_eq!(p.device_flow(), None);
    }

    #[test]
    fn pacer_delay_does_not_ratchet_up_forever() {
        let mut p = VideoPacer::new();
        p.wait_for(0);
        // Push the schedule well past the target (as a run of late frames would).
        p.base = p.base.map(|(t, b)| (t, b + Duration::from_millis(200)));
        // Frames now arrive exactly on the camera's cadence; the excess delay must melt away.
        let start = Instant::now();
        let mut last = Duration::MAX;
        for i in 1..=120u64 {
            let due = Duration::from_micros(i * 3000 * 100 / 9);
            if let Some(sleep) = start
                .checked_add(due)
                .and_then(|d| d.checked_duration_since(Instant::now()))
            {
                std::thread::sleep(sleep);
            }
            last = p.wait_for(i * 3000).unwrap_or_default();
        }
        assert!(last < Duration::from_millis(90), "still {last:?} behind after 4 s");
    }

    #[test]
    fn pacer_smooths_bursts_and_recovers_from_lateness() {
        let mut p = VideoPacer::new();
        // First frame is scheduled at the target delay.
        let w0 = p.wait_for(0).unwrap();
        assert!(
            w0 >= Duration::from_millis(40) && w0 <= Duration::from_millis(50),
            "{w0:?}"
        );
        // A burst: frames 33 ms apart in RTP time arriving back to back are spaced out.
        let w1 = p.wait_for(3000).unwrap(); // +33.3 ms
        let w2 = p.wait_for(6000).unwrap(); // +66.6 ms
        assert!(w2 > w1 + Duration::from_millis(25), "{w1:?} {w2:?}");
        // A frame whose time is far in the past of the schedule is shown immediately.
        std::thread::sleep(Duration::from_millis(200));
        assert!(p.wait_for(9000).is_none());
        // A big forward jump of the sender clock restarts the schedule instead of waiting seconds.
        let w = p.wait_for(90_000 * 30).unwrap();
        assert!(w <= Duration::from_millis(250), "{w:?}");
    }

    #[test]
    fn video_bitrate_backs_off_on_loss_and_recovers() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut r = RateControl::new(5_000_000);
        assert_eq!(r.on_loss(0.0, at(0)), 5_000_000);
        // A lossy link: down by a quarter per second, never below the floor.
        assert_eq!(r.on_loss(0.10, at(1)), 3_750_000);
        assert_eq!(r.on_loss(0.10, at(2)), 2_812_500);
        for s in 3..30 {
            r.on_loss(0.2, at(s));
        }
        assert_eq!(r.now, MIN_VIDEO_BPS);
        // Clean again: back up in small steps, every four seconds, up to the chosen rate and no further.
        let mut s = 30;
        let mut last = r.now;
        while r.now < 5_000_000 && s < 400 {
            s += 1;
            let now = r.on_loss(0.0, at(s));
            assert!(now <= (last as f32 * 1.1) as u32 + 1);
            last = now;
        }
        assert_eq!(r.now, 5_000_000);
        assert!(s > 60, "recovered too fast ({s} s)");
    }

    #[test]
    fn mismatch_message_is_readable() {
        let local = [StreamIntent {
            kind: StreamKind::SystemAudio,
            role: Role::Send,
        }];
        let peer = [StreamIntent {
            kind: StreamKind::SystemAudio,
            role: Role::Send,
        }];
        let m = mismatch_message(&local, &peer);
        assert!(m.contains("send system audio"), "{m}");
        assert!(m.contains("one side must send"), "{m}");
    }

    #[test]
    fn chime_is_short_audible_and_ends() {
        let mut c = Chime::default();
        let mut peak = 0.0f32;
        let mut frames = 0;
        while !c.done() {
            let mut pcm = vec![0.0f32; FRAME_VALUES];
            c.mix(&mut pcm);
            peak = pcm.iter().fold(peak, |m, v| m.max(v.abs()));
            frames += 1;
        }
        assert!(peak > 0.1 && peak <= 0.3, "peak {peak}");
        // About 0.7 s of 10 ms frames.
        assert!((69..=71).contains(&frames), "{frames} frames");
        // Once done it leaves the sound alone.
        let mut pcm = vec![0.25f32; FRAME_VALUES];
        c.mix(&mut pcm);
        assert!(pcm.iter().all(|v| *v == 0.25));
    }

    #[test]
    fn lip_sync_matches_the_webcam_within_limits() {
        // Mic 80 ms, webcam 200 ms: hold the mic back 120 ms.
        assert_eq!(lip_sync_extra(80.0, 200.0, 0.0), 120.0);
        // Already held back 120 ms (mic now reads 200 ms): stay there.
        assert_eq!(lip_sync_extra(200.0, 200.0, 120.0), 120.0);
        // Webcam faster than the mic: nothing to do (audio can't be sped up).
        assert_eq!(lip_sync_extra(150.0, 60.0, 0.0), 0.0);
        // Never more than the limit.
        assert_eq!(lip_sync_extra(0.0, 2_000.0, 0.0), LIP_SYNC_MAX_MS);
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
