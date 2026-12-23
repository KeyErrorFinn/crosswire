//! Sent streams: capture, clean-up, and encoding into frames for the connection.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use tokio::sync::mpsc;
use tracing::debug;

use crate::audio::{self, Gauge, Meter};
use crate::camera;
use crate::codec::AudioEncoder;
use crate::video::{self, VideoEncoder};
use crate::voice::Voice;
use crate::wire::StreamKind;

use super::config::{Actions, Mutes, SourceKind, Tuning, VideoSettings};
use super::media::{Guard, Started, StreamSetup};
use super::receive::Counters;

/// Below this the picture falls apart; frames are dropped instead.
const MIN_VIDEO_BPS: u32 = 600_000;

pub(super) fn start_camera(s: StreamSetup) -> Result<Started> {
    let v = s.stream.video;
    let mut running = s.running();
    let encoder = VideoEncoder::new(v.width, v.height, v.fps, v.bitrate_bps)?;
    running.encoder = Some(encoder.kind().to_string());
    running.counters.set_size(v.width, v.height);
    let mut sender = CameraSender {
        out: Outlet {
            index: s.index,
            frames: s.frames.clone(),
            counters: running.counters.clone(),
        },
        encoder,
        size: (v.width, v.height),
        chosen: v,
        bitrate: v.bitrate_bps,
        allowed_bps: s.allowed_bps.clone(),
        keyframe: s.keyframe,
        source_ms: running.source_ms.clone(),
        source_partial: running.source_partial.clone(),
        mutes: s.cfg.mutes.clone(),
        black: Vec::new(),
    };
    let guard: Guard = match s.stream.source {
        SourceKind::TestPattern => Box::new(video::spawn_test_pattern(
            v.width,
            v.height,
            v.fps,
            move |nv12: &[u8]| sender.on_frame(nv12, v.width, v.height, Some(0.0)),
        )),
        _ => {
            let mut converted = Vec::new();
            let mutes = s.cfg.mutes.clone();
            Box::new(camera::spawn_camera(
                s.cfg.devices.slot(StreamKind::Camera, s.stream.device_id.clone()),
                v.width,
                v.height,
                v.fps,
                move |f| {
                    // Everything downstream assumes BT.709 limited range.
                    let nv12 = if video::convert_to_canonical(f.nv12, f.width, f.height, f.color, &mut converted) {
                        &converted[..]
                    } else {
                        f.nv12
                    };
                    sender.on_frame(nv12, f.width, f.height, f.age_ms);
                },
                s.problems.on_warning(),
                s.problems.on_failure("Camera error: "),
                // Camera off lets go of the camera (its light goes out; another connection can use it).
                move || mutes.get(StreamKind::Camera),
            ))
        }
    };
    Ok(Started {
        running,
        rx: None,
        guard: Some(guard),
    })
}

pub(super) fn start_audio(s: StreamSetup) -> Result<Started> {
    let kind = s.stream.kind;
    let mut running = s.running();
    let mut encoder = AudioEncoder::new(s.stream.profile())?;
    running.fixed_ms = encoder.lookahead_ms();
    let mut sender = AudioSender {
        out: Outlet {
            index: s.index,
            frames: s.frames.clone(),
            counters: running.counters.clone(),
        },
        encoder,
        kind,
        meter: running.meter.clone(),
        mutes: s.cfg.mutes.clone(),
        tuning: s.cfg.tuning.clone(),
        actions: s.cfg.actions.clone(),
        voice: (kind == StreamKind::Microphone).then(Voice::new),
        chime: None,
        pcm: Vec::new(),
    };
    let on_frame = move |pcm: &[f32]| sender.on_frame(pcm);
    let guard: Guard = match s.stream.source {
        SourceKind::Tone { freq_hz, amplitude } => Box::new(audio::spawn_tone(freq_hz, amplitude, on_frame)),
        _ => Box::new(audio::spawn_capture(
            s.stream.capture_source(),
            s.cfg.devices.slot(kind, s.stream.device_id.clone()),
            running.source_ms.clone(),
            on_frame,
            s.problems.on_warning(),
            s.problems.on_failure("Audio device error: "),
        )),
    };
    Ok(Started {
        running,
        rx: None,
        guard: Some(guard),
    })
}

/// Hands encoded frames of one stream to the connection and counts them.
struct Outlet {
    index: usize,
    frames: mpsc::Sender<(usize, Vec<u8>)>,
    counters: Arc<Counters>,
}

impl Outlet {
    /// False if the frame was dropped because the connection cannot keep up.
    fn send(&self, data: Vec<u8>) -> bool {
        let len = data.len();
        let sent = self.frames.try_send((self.index, data)).is_ok();
        if sent {
            self.counters.add_packet(len);
        }
        sent
    }
}

struct CameraSender {
    out: Outlet,
    encoder: VideoEncoder,
    /// Picture size the encoder is set up for.
    size: (u32, u32),
    /// The quality the user chose.
    chosen: VideoSettings,
    /// What the encoder was last told.
    bitrate: u32,
    allowed_bps: Arc<AtomicU32>,
    keyframe: Arc<AtomicBool>,
    /// From taking the picture to having it encoded.
    source_ms: Arc<Gauge>,
    /// The camera does not say when it took the picture, so `source_ms` is only the encoding.
    source_partial: Arc<AtomicBool>,
    mutes: Arc<Mutes>,
    /// Picture sent while the camera is off.
    black: Vec<u8>,
}

impl CameraSender {
    fn on_frame(&mut self, nv12: &[u8], width: u32, height: u32, age_ms: Option<f32>) {
        if (width, height) != self.size {
            if let Err(e) = self.resize(width, height) {
                debug!("video encoder for {width}x{height}: {e:#}");
                return;
            }
        }
        if self.keyframe.swap(false, Ordering::Relaxed) {
            self.encoder.request_keyframe();
        }
        self.follow_network();
        let started = Instant::now();
        let picture = if self.mutes.get(StreamKind::Camera) {
            // Camera off: a black picture (BT.709 limited range) keeps the stream alive.
            if self.black.len() != nv12.len() {
                self.black.clear();
                self.black.resize(nv12.len() * 2 / 3, 16);
                self.black.resize(nv12.len(), 128);
            }
            &self.black[..]
        } else {
            nv12
        };
        match self.encoder.encode(picture) {
            Ok(frames) => {
                for f in frames {
                    if !self.out.send(f.data) {
                        self.keyframe.store(true, Ordering::Relaxed); // resync the decoder
                    }
                }
            }
            Err(e) => debug!("video encode error: {e}"),
        }
        self.source_partial.store(age_ms.is_none(), Ordering::Relaxed);
        self.source_ms
            .record(age_ms.unwrap_or(0.0) + started.elapsed().as_secs_f32() * 1000.0);
    }

    /// The camera gives another size than planned (it cannot film 1080p, or another camera was chosen): start an
    /// encoder for that size.
    fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        let bitrate = self.top_bitrate((width, height)).max(MIN_VIDEO_BPS);
        self.encoder = VideoEncoder::new(width, height, self.chosen.fps, bitrate)?;
        self.size = (width, height);
        self.bitrate = bitrate;
        self.out.counters.set_size(width, height);
        Ok(())
    }

    /// The chosen bitrate, scaled to a picture size.
    fn top_bitrate(&self, (width, height): (u32, u32)) -> u32 {
        let pixels = |w: u32, h: u32| w as u64 * h as u64;
        let chosen = pixels(self.chosen.width, self.chosen.height).max(1);
        (self.chosen.bitrate_bps as u64 * pixels(width, height) / chosen) as u32
    }

    /// Follow what the network can carry: never above the chosen quality, never below [`MIN_VIDEO_BPS`].
    fn follow_network(&mut self) {
        let allowed = self.allowed_bps.load(Ordering::Relaxed);
        if allowed == 0 {
            return;
        }
        let top = self.top_bitrate(self.size);
        let want = ((allowed as f32 * 0.85) as u32).clamp(MIN_VIDEO_BPS.min(top), top);
        // Small changes are not worth disturbing the encoder's rate control for.
        if want.abs_diff(self.bitrate) > self.bitrate / 10 {
            self.bitrate = want;
            self.encoder.set_bitrate(want);
        }
    }
}

struct AudioSender {
    out: Outlet,
    encoder: AudioEncoder,
    kind: StreamKind,
    meter: Arc<Meter>,
    mutes: Arc<Mutes>,
    tuning: Arc<Tuning>,
    actions: Arc<Actions>,
    /// Noise suppression and automatic level, for a microphone.
    voice: Option<Voice>,
    /// The test sound while it plays (see `SessionHandle::test_sound`).
    chime: Option<Chime>,
    /// The frame being prepared.
    pcm: Vec<f32>,
}

impl AudioSender {
    fn on_frame(&mut self, captured: &[f32]) {
        self.pcm.clear();
        self.pcm.extend_from_slice(captured);
        if self.mutes.get(self.kind) {
            self.pcm.fill(0.0);
        } else if let Some(voice) = &mut self.voice {
            let denoise = self.tuning.denoise.load(Ordering::Relaxed);
            let auto_level = self.tuning.auto_level.load(Ordering::Relaxed);
            if denoise || auto_level {
                voice.process(&mut self.pcm, denoise, auto_level);
            }
        }
        if self.kind == StreamKind::SystemAudio && self.actions.chime.swap(false, Ordering::Relaxed) {
            self.chime = Some(Chime::default());
        }
        if let Some(chime) = &mut self.chime {
            chime.mix(&mut self.pcm);
            if chime.done() {
                self.chime = None;
            }
        }
        self.meter.update(&self.pcm);
        if let Ok(packet) = self.encoder.encode(&self.pcm) {
            // A packet that does not fit in the queue is lost; the receiver conceals it.
            self.out.send(packet.to_vec());
        }
    }
}

/// Video bitrate from the loss the receiver reports: down quickly while packets are lost (a full Wi-Fi
/// link), back up slowly once they are not, never above the quality chosen.
pub(super) struct RateControl {
    max: u32,
    now: u32,
    last_change: Option<Instant>,
}

impl RateControl {
    /// Loss above this means the link is full.
    const LOSSY: f32 = 0.04;
    /// Loss below this (for a while) means there is room again.
    const CLEAN: f32 = 0.01;

    pub(super) fn new(max: u32) -> Self {
        Self {
            max,
            now: max,
            last_change: None,
        }
    }

    /// Take one loss reading; returns the bitrate to use.
    pub(super) fn on_loss(&mut self, fraction: f32, at: Instant) -> u32 {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::FRAME_VALUES;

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
}
