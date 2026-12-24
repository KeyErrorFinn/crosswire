//! Received streams: from the packets of the peer to the playout buffer (sound) or the picture sink (webcam).

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use tokio::sync::mpsc;
use tracing::debug;

use crate::audio;
use crate::codec::{AudioDecoder, FRAME_SAMPLES, FRAME_VALUES};
use crate::jitter::{JitterMeter, Playout};
use crate::transport::RxPacket;
use crate::video::{VideoDecoder, VideoSink};
use crate::wire::StreamKind;

use super::config::{Mutes, SinkKind, Tuning};
use super::events::{emit, warning, Events, SessionEvent};
use super::media::{Guard, Started, StreamSetup};

#[derive(Default)]
pub(super) struct Counters {
    pub(super) packets: AtomicU64,
    pub(super) bytes: AtomicU64,
    pub(super) lost: AtomicU64,
    /// Video: size of the most recent frame.
    pub(super) width: AtomicU32,
    pub(super) height: AtomicU32,
    /// Video: how long the most recently shown frame spent between arriving and being shown.
    pub(super) delay_ms: AtomicU32,
}

impl Counters {
    pub(super) fn set_size(&self, width: u32, height: u32) {
        self.width.store(width, Ordering::Relaxed);
        self.height.store(height, Ordering::Relaxed);
    }
    pub(super) fn add_packet(&self, bytes: usize) {
        self.packets.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

/// Receiving side of a stream.
pub(super) enum Rx {
    Audio(RxPipeline),
    Video(RxVideo),
}

impl Rx {
    pub(super) fn on_packet(&mut self, p: &RxPacket, c: &Counters) {
        match self {
            Rx::Audio(a) => a.on_packet(p, c),
            Rx::Video(v) => v.on_packet(p, c),
        }
    }
}

/// Play a received webcam: in the app, on the virtual camera, or both.
pub(super) fn start_video(s: StreamSetup) -> Result<Started> {
    let running = s.running();
    let (sink, events) = (s.stream.sink.clone(), s.problems.events.clone());
    let rx = RxVideo::new(
        VideoDecoder::new()?,
        // Built on the video thread so the COM objects of the virtual camera stay on one thread.
        move || make_sink(sink, &events),
        s.problems.on_failure(""),
        running.counters.clone(),
        s.index,
        s.request_keyframe.clone(),
        s.cfg.tuning.clone(),
    );
    Ok(Started {
        running,
        rx: Some(Rx::Video(rx)),
        guard: None,
    })
}

fn make_sink(kind: SinkKind, events: &Events) -> Result<VideoSink> {
    Ok(match kind {
        SinkKind::VideoFile(path) => VideoSink::File { path, written: 0 },
        SinkKind::Preview => preview_sink(events.clone()),
        SinkKind::Device => virtual_camera_sink(events.clone())?,
        SinkKind::DeviceAndPreview => {
            VideoSink::Multi(vec![preview_sink(events.clone()), virtual_camera_sink(events.clone())?])
        }
        SinkKind::Wav(_) => VideoSink::Null,
    })
}

fn preview_sink(events: Events) -> VideoSink {
    VideoSink::Preview {
        emit: Box::new(move |jpeg_base64| {
            let kind = StreamKind::Camera;
            emit(&events, SessionEvent::Preview { kind, jpeg_base64 });
        }),
        last: None,
    }
}

fn virtual_camera_sink(events: Events) -> Result<VideoSink> {
    Ok(VideoSink::Virtual {
        _camera: crate::vcam::VirtualCamera::start(crate::vcam::CAMERA_NAME)?,
        feeder: crate::vcam::Feeder::new(move |message| warning(&events, message)),
    })
}

/// Play received sound or a received microphone on an output device.
pub(super) fn start_audio(s: StreamSetup) -> Result<Started> {
    let kind = s.stream.kind;
    let running = s.running();
    let (playout, meter) = (running.playout.clone(), running.meter.clone());
    let rx = RxPipeline {
        mutes: s.cfg.mutes.clone(),
        tuning: s.cfg.tuning.clone(),
        kind,
        dec: AudioDecoder::new()?,
        playout: playout.clone(),
        last_time: None,
        last_n: FRAME_SAMPLES as u64,
        scratch: vec![0f32; FRAME_VALUES * 6],
    };
    let guard: Guard = match &s.stream.sink {
        SinkKind::Wav(path) => Box::new(audio::spawn_wav_sink(path.clone(), playout, meter)?),
        _ => Box::new(audio::spawn_renderer(
            s.cfg.devices.slot(kind, s.stream.device_id.clone()),
            playout,
            meter,
            running.output_ms.clone(),
            s.problems.on_warning(),
            s.problems.on_failure("Audio device error: "),
        )),
    };
    Ok(Started {
        running,
        rx: Some(Rx::Audio(rx)),
        guard: Some(guard),
    })
}

/// When to show a decoded frame (see [`VideoPacer::plan`]).
#[derive(Debug, PartialEq)]
enum Plan {
    Wait(Duration),
    Late,
}

/// Smooths video presentation: frames are shown at the cadence the camera produced them, as soon as the arrival
/// jitter seen lately allows. The delay is measured from each frame's arrival, not from the frame before it, so
/// whatever a hiccup added (a stall, the phone changing cameras) goes away again within a second or so. That matters
/// beyond the picture: lip sync holds the microphone back to match it.
#[derive(Default)]
struct VideoPacer {
    /// A media time and when it is due.
    base: Option<(u64, Instant)>,
    arrivals: JitterMeter,
    /// Decoding time, in seconds: rises at once, falls slowly.
    decoding: f64,
    smooth: bool,
}

impl VideoPacer {
    /// Jitter that is always allowed for, and the most that is, in seconds.
    const LEAST: f64 = 0.010;
    const MOST: f64 = 0.080;
    /// The same in smooth mode: enough to hide the pauses of a busy Wi-Fi network.
    const SMOOTH: f64 = 0.110;
    /// On top of the jitter and the decoding time.
    const MARGIN: f64 = 0.008;
    /// A schedule this much too late is not corrected gradually but started again.
    const RESTART: f64 = 0.100;

    /// Plan the frame with RTP time `media_time` (90 kHz) that arrived at `arrived` and is decoded `now`.
    fn plan(&mut self, media_time: u64, arrived: Instant, decoding: Duration, now: Instant) -> Plan {
        self.decoding = decoding.as_secs_f64().max(self.decoding * 0.98);
        let lateness = self.arrivals.note(arrived, media_time as f64 / 90_000.0);
        let (lo, hi) = self.arrivals.range().unwrap_or((lateness, lateness));
        let (least, most) = if self.smooth {
            (Self::SMOOTH, Self::SMOOTH)
        } else {
            (Self::LEAST, Self::MOST)
        };
        // Late enough for the latest frames of the last few seconds; an early one has to wait longer.
        let latest = lo + (hi - lo).clamp(least, most);
        let wanted = (latest - lateness).max(0.0) + Self::MARGIN + self.decoding;
        let restart = arrived + Duration::from_secs_f64(wanted);

        let mut due = match self.base {
            Some((t0, base)) if media_time >= t0 => base + Duration::from_micros((media_time - t0) * 100 / 9),
            _ => restart,
        };
        let planned = due.saturating_duration_since(arrived).as_secs_f64();
        let excess = planned - wanted;
        if excess > Self::RESTART {
            due = restart;
        } else if excess > 0.0 {
            due -= Duration::from_secs_f64((excess / 8.0).min(0.008));
        } else {
            due += Duration::from_secs_f64((-excess / 8.0).min(0.004));
        }
        self.base = Some((media_time, due));
        match due.checked_duration_since(now) {
            Some(wait) => Plan::Wait(wait),
            None => Plan::Late,
        }
    }

    /// The late frame just planned is shown at `now`: the following ones keep their distance to it.
    fn shown_late(&mut self, now: Instant) {
        if let Some((_, due)) = &mut self.base {
            *due = now;
        }
    }
}

/// Keeps asking for a keyframe until one is there. The one that was asked for can get lost as well, and without it the
/// picture would stand still for as long as nothing else goes missing.
#[derive(Default)]
struct KeyframeNeed {
    needed: bool,
    asked: Option<Instant>,
}

impl KeyframeNeed {
    /// Long enough for the request, the encoder and a large frame on a slow network.
    const AGAIN: Duration = Duration::from_millis(700);

    /// Call for every frame that arrives; `gap`: something before it is missing. Returns whether to ask now.
    fn on_frame(&mut self, gap: bool, data: &[u8], now: Instant) -> bool {
        self.needed = (self.needed || gap) && !has_keyframe(data);
        let ask = self.needed && self.asked.is_none_or(|t| now.duration_since(t) >= Self::AGAIN);
        if ask {
            self.asked = Some(now);
        }
        ask
    }
}

/// Whether an H.264 frame (Annex B) is one that decoding can start with: it has an IDR slice, NAL unit type 5.
fn has_keyframe(data: &[u8]) -> bool {
    data.windows(4).any(|w| w[..3] == [0, 0, 1] && w[3] & 0x1f == 5)
}

/// Video is decoded on its own thread so a slow decode/preview can never delay audio packets
/// (which share the dispatch task).
///
/// Latency is bounded: when frames are late and newer ones are already waiting (slow decode, a preview
/// that can't keep up, a burst after a Wi-Fi stall) it still decodes every one - H.264 needs them as
/// references - but shows only the newest, so the picture jumps to "now" instead of replaying a backlog. If frames had to be dropped it asks the sender for a keyframe.
pub(super) struct RxVideo {
    tx: std::sync::mpsc::SyncSender<(RxPacket, Instant)>,
    pending: Arc<AtomicUsize>,
    stream: usize,
    pli: mpsc::UnboundedSender<usize>,
    keyframe: KeyframeNeed,
    seen_first: bool,
    /// The decoder was too busy for the last frame.
    dropped: bool,
}

impl RxVideo {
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
        pli: mpsc::UnboundedSender<usize>,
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
                let mut pacer = VideoPacer::default();
                let mut last_shown = Instant::now();
                while let Ok((p, arrived)) = rx.recv() {
                    pacer.smooth = tuning.smooth.load(Ordering::Relaxed);
                    let newer_waiting = pending_thread.fetch_sub(1, Ordering::Relaxed) > 1;
                    let started = Instant::now();
                    match dec.decode(&p.data) {
                        Ok(Some(f)) => {
                            let now = Instant::now();
                            match pacer.plan(p.media_time, arrived, now - started, now) {
                                Plan::Wait(wait) => std::thread::sleep(wait),
                                // Decoded (the next ones refer to it), but not worth showing.
                                Plan::Late if newer_waiting && last_shown.elapsed() < Self::CATCH_UP_SHOW => continue,
                                Plan::Late => pacer.shown_late(now),
                            }
                            c.set_size(f.width, f.height);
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
            keyframe: KeyframeNeed::default(),
            seen_first: false,
            dropped: false,
        }
    }

    fn on_packet(&mut self, p: &RxPacket, c: &Counters) {
        if !p.contiguous {
            c.lost.fetch_add(1, Ordering::Relaxed);
        }
        // Also at the start, wherever the sender is between its keyframes.
        let gap = !p.contiguous || !self.seen_first || self.dropped;
        (self.seen_first, self.dropped) = (true, false);
        if self.keyframe.on_frame(gap, &p.data, Instant::now()) {
            let _ = self.pli.send(self.stream);
        }
        c.bytes.fetch_add(p.data.len() as u64, Ordering::Relaxed);
        self.pending.fetch_add(1, Ordering::Relaxed);
        if self.tx.try_send((p.clone(), Instant::now())).is_err() {
            self.pending.fetch_sub(1, Ordering::Relaxed);
            c.lost.fetch_add(1, Ordering::Relaxed); // decoder busy: drop and resync on a keyframe
            self.dropped = true;
        }
    }
}

pub(super) struct RxPipeline {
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
    /// Longest gap that is made up, in samples per channel (50 ms).
    const CONCEALED: u64 = 5 * FRAME_SAMPLES as u64;

    fn on_packet(&mut self, p: &RxPacket, c: &Counters) {
        let frame = self.last_n.max(1);
        if let Some(last) = self.last_time {
            if p.media_time <= last {
                return; // duplicate / late
            }
            let gap = ((p.media_time - last) / frame).saturating_sub(1);
            if gap > 0 {
                c.lost.fetch_add(gap, Ordering::Relaxed);
                // Conceal short losses, all of them: a phone's packets can hold more than the 10 ms made up at a time.
                // Over long gaps the playout buffer re-syncs, but it must know that time passed.
                let missing = gap * frame;
                if missing <= Self::CONCEALED {
                    for _ in 0..missing / FRAME_SAMPLES as u64 {
                        if self.dec.decode(None, &mut self.scratch).is_ok() {
                            self.playout.lock().unwrap().push(&self.scratch[..FRAME_VALUES]);
                        }
                    }
                } else {
                    self.playout.lock().unwrap().skipped(missing as usize);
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
        c.add_packet(p.data.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lost_keyframe_is_asked_for_again() {
        let key = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 9, 9];
        let other = [0, 0, 0, 1, 0x41, 0x65, 0x65, 0, 0, 2];
        assert!(has_keyframe(&key) && !has_keyframe(&other));

        let (mut need, t0) = (KeyframeNeed::default(), Instant::now());
        let at = |n: u64| t0 + ms(n);
        assert!(!need.on_frame(false, &other, at(0)));
        assert!(need.on_frame(true, &other, at(33)));
        // It does not come, and nothing else goes missing either.
        let asked = (2..60).filter(|i| need.on_frame(false, &other, at(i * 33))).count();
        assert_eq!(asked, 2, "in two seconds");
        assert!(!need.on_frame(true, &key, at(2100)));
        assert!((64..100).all(|i| !need.on_frame(false, &other, at(i * 33))));
    }

    const FRAME: u64 = 3000; // 30 fps at 90 kHz
    const DECODING: Duration = Duration::from_millis(3);

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_lost_phone_packet_is_made_up_completely() {
        let mut enc = opus::Encoder::new(48_000, opus::Channels::Stereo, opus::Application::Audio).unwrap();
        let playout = Arc::new(Mutex::new(Playout::new(Default::default())));
        let mut rx = RxPipeline {
            mutes: Default::default(),
            tuning: Default::default(),
            kind: StreamKind::Microphone,
            dec: AudioDecoder::new().unwrap(),
            playout: playout.clone(),
            last_time: None,
            last_n: 0,
            scratch: vec![0.0; 5760 * 2],
        };
        // Packets of 20 ms, as a phone's browser sends them; the third one is lost.
        for i in [0u64, 1, 3] {
            let p = RxPacket {
                stream: 0,
                data: enc.encode_vec_float(&[0.1; 1920], 1500).unwrap().into(),
                media_time: i * 960,
                contiguous: i != 3,
            };
            rx.on_packet(&p, &Counters::default());
        }
        assert_eq!(playout.lock().unwrap().buffered_frames(), 4 * 960);
    }

    /// Feed frame `i`, arriving `late` after its regular moment. Returns arrival to display.
    fn feed(p: &mut VideoPacer, start: Instant, i: u64, late: Duration) -> Duration {
        let arrived = start + Duration::from_micros(i * FRAME * 100 / 9) + late;
        let now = arrived + DECODING;
        match p.plan(i * FRAME, arrived, DECODING, now) {
            Plan::Wait(wait) => DECODING + wait,
            Plan::Late => {
                p.shown_late(now);
                DECODING
            }
        }
    }

    #[test]
    fn a_steady_picture_is_shown_almost_at_once() {
        let (mut p, start) = (VideoPacer::default(), Instant::now());
        let delay = (0..60).map(|i| feed(&mut p, start, i, ms(0))).last().unwrap();
        assert!(delay < ms(30), "{delay:?}");
        p.smooth = true;
        let delay = (60..240).map(|i| feed(&mut p, start, i, ms(0))).last().unwrap();
        assert!(delay > ms(110) && delay < ms(135), "smooth: {delay:?}");
    }

    #[test]
    fn delay_from_a_hiccup_goes_away() {
        let (mut p, start) = (VideoPacer::default(), Instant::now());
        for i in 0..60 {
            feed(&mut p, start, i, ms(0));
        }
        // A frame 90 ms late moves the schedule; then all is regular again.
        feed(&mut p, start, 60, ms(90));
        let after: Vec<_> = (61..241).map(|i| feed(&mut p, start, i, ms(0))).collect();
        assert!(after[..60].iter().all(|d| *d < ms(130)), "{after:?}");
        assert!(*after.last().unwrap() < ms(30), "{:?} six seconds later", after.last());
    }

    #[test]
    fn a_change_of_camera_does_not_leave_the_picture_late() {
        // The phone sends nothing for 700 ms, and its new camera's clock is a little off, either way.
        for offset in [-150i64, 0, 150, 60_000] {
            let (mut p, start) = (VideoPacer::default(), Instant::now());
            for i in 0..60 {
                feed(&mut p, start, i, ms(0));
            }
            let mut last = Duration::MAX;
            for i in 81..261u64 {
                let arrived = start + Duration::from_micros(i * FRAME * 100 / 9);
                let media = (i * FRAME) as i64 + offset * 90;
                last = match p.plan(media as u64, arrived, DECODING, arrived + DECODING) {
                    Plan::Wait(wait) => DECODING + wait,
                    Plan::Late => {
                        p.shown_late(arrived + DECODING);
                        DECODING
                    }
                };
                assert!(last < ms(230), "offset {offset}: {last:?}");
            }
            assert!(last < ms(35), "offset {offset}: still {last:?}");
        }
    }

    #[test]
    fn uneven_arrival_is_evened_out() {
        let (mut p, start) = (VideoPacer::default(), Instant::now());
        let mut shown = Vec::new();
        for i in 0..300u64 {
            let late = ms(i * 7 % 30);
            let delay = feed(&mut p, start, i, late);
            shown.push(Duration::from_micros(i * FRAME * 100 / 9) + late + delay);
        }
        for w in shown[150..].windows(2) {
            let step = w[1] - w[0];
            assert!(step > ms(28) && step < ms(39), "frames {step:?} apart");
        }
    }
}
