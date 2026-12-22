//! Received streams: from the packets of the peer to the playout buffer (sound) or the picture sink (webcam).

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use tokio::sync::mpsc;
use tracing::debug;

use crate::audio;
use crate::codec::{AudioDecoder, FRAME_SAMPLES, FRAME_VALUES};
use crate::jitter::Playout;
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
pub(super) struct RxVideo {
    tx: std::sync::mpsc::SyncSender<(RxPacket, Instant)>,
    pending: Arc<AtomicUsize>,
    stream: usize,
    pli: mpsc::UnboundedSender<usize>,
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
        let _ = self.pli.send(self.stream);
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
        c.add_packet(p.data.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
