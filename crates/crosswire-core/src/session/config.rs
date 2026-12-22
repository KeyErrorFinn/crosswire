//! What a session is asked to do: its streams, its settings, and the switches that can change while it runs.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use crate::audio::{CaptureSource, Flow};
use crate::codec::Profile;
use crate::device::DeviceSlot;
use crate::jitter::PlayoutConfig;
use crate::wire::{Role, StreamIntent, StreamKind};

use super::DEFAULT_PORT;

const MUSIC_BITRATE: i32 = 128_000;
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
    pub(super) fn uses_camera(&self) -> bool {
        self.kind == StreamKind::Camera && self.role == Role::Send && matches!(self.source, SourceKind::Device)
    }

    /// Does this stream feed the virtual camera?
    pub(super) fn uses_virtual_camera(&self) -> bool {
        self.kind == StreamKind::Camera
            && self.role == Role::Play
            && matches!(self.sink, SinkKind::Device | SinkKind::DeviceAndPreview)
    }

    pub(super) fn intent(&self) -> StreamIntent {
        StreamIntent {
            kind: self.kind,
            role: self.role,
        }
    }

    pub(super) fn profile(&self) -> Profile {
        match self.kind {
            StreamKind::SystemAudio => {
                Profile::Music(self.audio_bitrate.unwrap_or(MUSIC_BITRATE).clamp(32_000, 510_000))
            }
            StreamKind::Microphone => Profile::Voice(VOICE_BITRATE),
            StreamKind::Camera => Profile::Music(MUSIC_BITRATE), // unused: video has its own encoder
        }
    }

    pub(super) fn capture_source(&self) -> CaptureSource {
        match self.kind {
            StreamKind::SystemAudio => CaptureSource::Loopback,
            StreamKind::Microphone | StreamKind::Camera => CaptureSource::Microphone,
        }
    }

    /// Which kind of device does this stream open (None: synthetic source/sink)?
    pub(super) fn device_flow(&self) -> Option<Flow> {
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
    pub(super) crash: Arc<AtomicBool>,
    /// Per stream kind: muted by the user (see [`SessionHandle::set_muted`]). Survives reconnects.
    pub(super) mutes: Arc<Mutes>,
    /// Per stream kind: the device in use, changeable while streaming (see [`SessionHandle::set_device`]).
    /// Survives reconnects.
    pub(super) devices: Arc<Devices>,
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
    pub(super) actions: Arc<Actions>,
}

/// One-off requests from the user to a running session.
#[derive(Debug, Default)]
pub(super) struct Actions {
    /// Mix a test chime into the sound we send.
    pub(super) chime: AtomicBool,
    /// Ask the peer to put a test chime into the sound it sends us.
    pub(super) chime_from_peer: AtomicBool,
    /// Ask the peer for its installer.
    pub(super) update: AtomicBool,
    /// Wakes the control task for the two requests above.
    pub(super) notify: tokio::sync::Notify,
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
    pub(super) fn slot(kind: StreamKind) -> usize {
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
    pub(super) fn slot(&self, kind: StreamKind, initial: Option<String>) -> Arc<DeviceSlot> {
        self.0.lock().unwrap()[Mutes::slot(kind)]
            .get_or_insert_with(|| DeviceSlot::new(initial))
            .clone()
    }
    pub(super) fn set(&self, kind: StreamKind, id: Option<String>) {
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

    pub(super) fn intents(&self) -> Vec<StreamIntent> {
        self.streams.iter().map(StreamConfig::intent).collect()
    }

    pub(super) fn stream_for(&self, kind: StreamKind) -> Option<&StreamConfig> {
        self.streams.iter().find(|s| s.kind == kind)
    }
}

pub fn local_device_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "This PC".to_string())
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
}
