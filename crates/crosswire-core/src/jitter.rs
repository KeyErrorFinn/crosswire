//! Playout buffer: absorbs network jitter and compensates sender/receiver clock drift.
//!
//! Decoded PCM is pushed in by the network side; the audio device callback pulls
//! fixed-size blocks. The buffer keeps its fill level near a target by gently
//! resampling (linear interpolation, at most +/-0.5 % speed change), which is far
//! below the audible threshold but enough to absorb real-world crystal drift
//! (tens to hundreds of ppm) without ever stalling. Sound that piled up (after a stall
//! somewhere) would take half a minute to melt that way and be heard as delay, so it is
//! left out wherever the sound is quiet, and otherwise played up to 1.5 % faster.
//!
//! The target adapts: it is what the device's block, one packet and the jitter actually
//! seen on the network need, plus a small margin, so a steady LAN keeps only about 20 ms
//! buffered while Wi-Fi or a busy VM gets more. An underrun raises it for a while.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::codec::{CHANNELS, SAMPLE_RATE};

#[derive(Debug, Clone, Copy)]
pub struct PlayoutConfig {
    /// Lowest fill level the controller steers towards (the adaptive target never goes below it).
    pub target_ms: u32,
    /// Highest fill level the jitter estimate may raise the target to.
    pub max_target_ms: u32,
    /// Output starts only once this much audio is buffered (initial start; after an underrun the
    /// current target is used).
    pub prebuffer_ms: u32,
    /// Above this fill, the oldest audio is discarded.
    pub max_ms: u32,
}

impl Default for PlayoutConfig {
    fn default() -> Self {
        Self {
            target_ms: 12,
            max_target_ms: 90,
            prebuffer_ms: 20,
            max_ms: 150,
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct PlayoutStats {
    pub fill_ms: f32,
    pub underruns: u64,
    pub overruns: u64,
    pub ratio: f32,
    /// The fill level currently aimed for.
    pub target_ms: f32,
    /// Spread of packet arrival times over the last few seconds.
    pub jitter_ms: f32,
}

/// How long each half of the jitter window lasts (the estimate covers the last 2 to 4 s).
const JITTER_BUCKET: Duration = Duration::from_secs(2);
/// Kept on top of the computed need.
const MARGIN_MS: f64 = 3.0;
/// Added to the target by each underrun, fading out over about ten seconds.
const UNDERRUN_BOOST_MS: f64 = 8.0;
/// "Smooth" mode (see [`Playout::set_smooth`]): the lowest target and the margin on top of the measured need.
/// Enough to ride out the pauses of a busy Wi-Fi network or a VM that is short of CPU.
const SMOOTH_FLOOR_MS: f64 = 60.0;
const SMOOTH_MARGIN_MS: f64 = 15.0;
/// More than this above the target is a pile-up, not drift: get rid of it quickly.
const PILE_UP_MS: f64 = 15.0;
/// Samples below this (about -50 dB) can be left out unheard.
const QUIET: f32 = 0.003;
/// Most extra delay [`Playout::set_extra_delay_ms`] accepts.
pub const MAX_EXTRA_MS: f64 = 300.0;
/// Changes of the extra delay larger than this are made at once rather than by the slow drift correction.
const EXTRA_STEP_MS: f64 = 15.0;

/// Arrival-time spread of received media: how late each packet or frame came compared with the
/// sender's media clock, as the range (latest minus earliest) over a sliding window.
#[derive(Debug, Default)]
pub(crate) struct JitterMeter {
    start: Option<Instant>,
    /// Audio pushed so far, in seconds.
    audio_s: f64,
    bucket_start: Option<Instant>,
    cur: Option<(f64, f64)>,
    prev: Option<(f64, f64)>,
}

impl JitterMeter {
    fn on_push(&mut self, now: Instant, frames: usize) {
        let media_s = self.audio_s;
        self.audio_s += frames as f64 / SAMPLE_RATE as f64;
        self.note(now, media_s);
    }

    /// Something with time `media_s` (seconds on the sender's clock) arrived at `now`. Returns how late it is, in
    /// seconds; only differences between these values mean anything.
    pub(crate) fn note(&mut self, now: Instant, media_s: f64) -> f64 {
        let start = *self.start.get_or_insert(now);
        let lateness = now.saturating_duration_since(start).as_secs_f64() - media_s;
        let bucket_start = *self.bucket_start.get_or_insert(now);
        if now.duration_since(bucket_start) >= JITTER_BUCKET {
            self.prev = self.cur.take();
            self.bucket_start = Some(now);
        }
        let (lo, hi) = self.cur.get_or_insert((lateness, lateness));
        *lo = lo.min(lateness);
        *hi = hi.max(lateness);
        lateness
    }

    /// The earliest and latest lateness in the window, in seconds (see [`Self::note`]).
    pub(crate) fn range(&self) -> Option<(f64, f64)> {
        let (lo, hi) = self.cur?;
        Some(match self.prev {
            Some((plo, phi)) => (lo.min(plo), hi.max(phi)),
            None => (lo, hi),
        })
    }

    /// `frames` of the sender's sound never arrived; without this, everything after them would look that much late.
    fn skip(&mut self, frames: usize) {
        self.audio_s += frames as f64 / SAMPLE_RATE as f64;
    }

    fn jitter_ms(&self) -> f64 {
        self.range().map_or(0.0, |(lo, hi)| (hi - lo) * 1000.0)
    }
}

pub struct Playout {
    cfg: PlayoutConfig,
    /// Interleaved stereo frames, stored as [L, R] pairs.
    q: VecDeque<[f32; CHANNELS]>,
    /// Fractional read position into `q` (0..1 after normalisation).
    pos: f64,
    playing: bool,
    /// Smoothed fill level in frames.
    fill_avg: f64,
    ratio: f64,
    underruns: u64,
    overruns: u64,
    jitter: JitterMeter,
    /// Largest block pushed recently (one packet), in frames.
    packet_frames: usize,
    /// Size of the device's last pull, in frames.
    pull_frames: usize,
    /// Extra target after underruns, in ms, and when it was last raised.
    boost_ms: f64,
    boost_at: Option<Instant>,
    /// Target currently aimed for, in frames.
    target: f64,
    /// Trade delay for fewer dropouts (see [`Playout::set_smooth`]).
    smooth: bool,
    /// Held back on purpose on top of what the network needs, in ms (see [`Playout::set_extra_delay_ms`]).
    extra_ms: f64,
}

impl Playout {
    pub fn new(cfg: PlayoutConfig) -> Self {
        let target = Self::ms_to_frames(cfg.prebuffer_ms.max(cfg.target_ms)) as f64;
        Self {
            cfg,
            q: VecDeque::with_capacity(Self::ms_to_frames(cfg.max_ms) + 4096),
            pos: 0.0,
            playing: false,
            fill_avg: target,
            ratio: 1.0,
            underruns: 0,
            overruns: 0,
            jitter: JitterMeter::default(),
            packet_frames: 0,
            pull_frames: 0,
            boost_ms: 0.0,
            boost_at: None,
            target,
            smooth: false,
            extra_ms: 0.0,
        }
    }

    /// Smooth: keep a larger buffer (at least 60 ms) so short network stalls never cut the sound.
    /// Low delay (the default): keep only what the measured jitter needs.
    pub fn set_smooth(&mut self, smooth: bool) {
        self.smooth = smooth;
    }

    /// Hold the audio back by `ms` more than the network needs (lip sync with a slower video stream). A big change
    /// is made at once, by playing a moment of silence or skipping a moment of audio, so the sound doesn't
    /// take seconds to line up; small ones go through the gentle speed correction.
    pub fn set_extra_delay_ms(&mut self, ms: f32) {
        let ms = (ms as f64).clamp(0.0, MAX_EXTRA_MS);
        let diff = ms - self.extra_ms;
        self.extra_ms = ms;
        let frames = (diff.abs() * SAMPLE_RATE as f64 / 1000.0) as usize;
        if diff > EXTRA_STEP_MS && self.playing {
            for _ in 0..frames {
                self.q.push_front([0.0; CHANNELS]);
            }
            self.fill_avg += frames as f64;
        } else if diff < -EXTRA_STEP_MS {
            let drop = frames.min(self.q.len().saturating_sub(2));
            self.q.drain(..drop);
            self.pos = 0.0;
            self.fill_avg -= drop as f64;
        }
        self.update_target(Instant::now());
    }

    /// The extra delay currently held (see [`Playout::set_extra_delay_ms`]).
    pub fn extra_delay_ms(&self) -> f32 {
        self.extra_ms as f32
    }

    fn ms_to_frames(ms: u32) -> usize {
        (SAMPLE_RATE as usize * ms as usize) / 1000
    }

    fn frames_to_ms(frames: f64) -> f64 {
        frames * 1000.0 / SAMPLE_RATE as f64
    }

    /// Frames currently buffered (not counting the fractional position).
    pub fn buffered_frames(&self) -> usize {
        self.q.len()
    }

    /// `frames` samples per channel were lost and are not made up.
    pub fn skipped(&mut self, frames: usize) {
        self.jitter.skip(frames);
    }

    /// Push interleaved stereo f32 samples that arrived now.
    pub fn push(&mut self, samples: &[f32]) {
        self.push_at(samples, Instant::now());
    }

    /// Push interleaved stereo f32 samples that arrived at `now` (lets tests simulate time).
    pub fn push_at(&mut self, samples: &[f32], now: Instant) {
        let frames = samples.len() / CHANNELS;
        self.jitter.on_push(now, frames);
        // A packet's size only shrinks slowly, so one large packet keeps counting for a while.
        self.packet_frames = frames.max(self.packet_frames.saturating_sub(self.packet_frames / 64));
        self.update_target(now);
        for f in samples.as_chunks::<CHANNELS>().0 {
            self.q.push_back([f[0], f[1]]);
        }
        let max = Self::ms_to_frames(self.cfg.max_ms).max(self.target as usize * 2);
        if self.q.len() > max {
            // Too far behind (burst after a network stall): drop oldest, keep the target.
            let drop = self.q.len() - self.target as usize;
            self.q.drain(..drop);
            self.pos = 0.0;
            self.overruns += 1;
        }
    }

    /// What the buffer must hold when the device asks for a block: that block, one packet's
    /// worth (packets and pulls are not in step), the arrival spread seen, and a margin.
    fn update_target(&mut self, now: Instant) {
        if let Some(at) = self.boost_at {
            let faded = now.duration_since(at).as_secs_f64() / 10.0;
            if faded >= 1.0 {
                self.boost_ms = 0.0;
                self.boost_at = None;
            }
        }
        let boost = match self.boost_at {
            Some(at) => self.boost_ms * (1.0 - now.duration_since(at).as_secs_f64() / 10.0).max(0.0),
            None => 0.0,
        };
        let (floor, margin) = if self.smooth {
            (SMOOTH_FLOOR_MS.max(self.cfg.target_ms as f64), SMOOTH_MARGIN_MS)
        } else {
            (self.cfg.target_ms as f64, MARGIN_MS)
        };
        let need_ms = Self::frames_to_ms(self.pull_frames as f64)
            + Self::frames_to_ms(self.packet_frames as f64)
            + self.jitter.jitter_ms()
            + margin
            + boost;
        let ms = need_ms.clamp(floor, (self.cfg.max_target_ms as f64).max(floor + margin)) + self.extra_ms;
        self.target = Self::ms_to_frames(1) as f64 * ms;
    }

    /// Fill `out` (interleaved stereo f32) with audio; pads with silence on underrun.
    pub fn pull(&mut self, out: &mut [f32]) {
        let n_frames = out.len() / CHANNELS;
        self.pull_frames = n_frames;
        let target = self.target;

        if !self.playing {
            // First start: the configured prebuffer; after an underrun: the (raised) target.
            let prebuffer = if self.underruns == 0 {
                Self::ms_to_frames(self.cfg.prebuffer_ms)
            } else {
                target as usize
            };
            if self.q.len() >= prebuffer.max(n_frames + 2) {
                self.playing = true;
                self.fill_avg = self.q.len() as f64;
            } else {
                out.fill(0.0);
                return;
            }
        }

        // Update the smoothed fill and derive the resampling ratio for this block.
        let fill_now = self.q.len() as f64 - self.pos;
        self.fill_avg += 0.05 * (fill_now - self.fill_avg);
        let err_ms = Self::frames_to_ms(self.fill_avg - target);
        // Positive error (too much buffered) => consume faster.
        let fastest = if err_ms > PILE_UP_MS { 0.015 } else { 0.005 };
        let desired = 1.0 + (err_ms * 0.0003).clamp(-0.005, fastest);
        self.ratio += 0.1 * (desired - self.ratio);

        if err_ms > PILE_UP_MS {
            self.skip_quiet(n_frames);
        }

        for i in 0..n_frames {
            let idx = self.pos as usize;
            if idx + 1 >= self.q.len() {
                // Underrun: output silence for the rest, aim higher for a while, and re-buffer.
                for v in &mut out[i * CHANNELS..] {
                    *v = 0.0;
                }
                self.underruns += 1;
                self.playing = false;
                self.pos = 0.0;
                let now = Instant::now();
                let left = match self.boost_at {
                    Some(at) => self.boost_ms * (1.0 - now.duration_since(at).as_secs_f64() / 10.0).max(0.0),
                    None => 0.0,
                };
                self.boost_ms = (left + UNDERRUN_BOOST_MS).min(self.cfg.max_target_ms as f64);
                self.boost_at = Some(now);
                self.update_target(now);
                return;
            }
            let frac = (self.pos - idx as f64) as f32;
            let a = self.q[idx];
            let b = self.q[idx + 1];
            out[i * CHANNELS] = a[0] + (b[0] - a[0]) * frac;
            out[i * CHANNELS + 1] = a[1] + (b[1] - a[1]) * frac;
            self.pos += self.ratio;
        }
        let consumed = self.pos as usize;
        if consumed > 0 {
            self.q.drain(..consumed);
            self.pos -= consumed as f64;
        }
    }

    /// Leave out up to `most` frames of a pile-up if the sound is quiet there.
    fn skip_quiet(&mut self, most: usize) {
        let excess = self.q.len().saturating_sub(self.target as usize + 2);
        let n = most.min(excess);
        // One frame more than is left out, so that both ends of the cut are quiet.
        if n > 0 && self.q.iter().take(n + 1).flatten().all(|v| v.abs() < QUIET) {
            self.q.drain(..n);
            self.fill_avg -= n as f64;
        }
    }

    pub fn stats(&self) -> PlayoutStats {
        PlayoutStats {
            fill_ms: Self::frames_to_ms(self.q.len() as f64 - self.pos) as f32,
            underruns: self.underruns,
            overruns: self.overruns,
            ratio: self.ratio as f32,
            target_ms: Self::frames_to_ms(self.target) as f32,
            jitter_ms: self.jitter.jitter_ms() as f32,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lost_sound_does_not_count_as_late() {
        // 20 ms packets on time, every tenth one missing.
        let run = |told: bool| {
            let mut p = Playout::new(PlayoutConfig::default());
            let start = Instant::now();
            for i in 0..200u64 {
                if i % 10 == 9 {
                    if told {
                        p.skipped(960);
                    }
                } else {
                    p.push_at(&[0.0; 960 * CHANNELS], start + Duration::from_millis(i * 20));
                }
            }
            p.stats().jitter_ms
        };
        assert!(run(true) < 1.0, "{} ms", run(true));
        assert!(
            run(false) > 50.0,
            "the test no longer shows the problem: {} ms",
            run(false)
        );
    }
    use crate::codec::FRAME_VALUES;

    fn ramp_block() -> Vec<f32> {
        vec![0.25; FRAME_VALUES]
    }

    /// A simulated clock: block `n` of 10 ms arrives at `t0 + n * 10 ms (+ late)`.
    struct Sim {
        t0: Instant,
        n: u64,
    }
    impl Sim {
        fn new() -> Self {
            Self {
                t0: Instant::now(),
                n: 0,
            }
        }
        fn push(&mut self, p: &mut Playout, late_ms: u64) {
            p.push_at(&ramp_block(), self.t0 + Duration::from_millis(self.n * 10 + late_ms));
            self.n += 1;
        }
    }

    #[test]
    fn silence_until_prebuffered_then_plays() {
        let mut p = Playout::new(PlayoutConfig::default());
        let mut sim = Sim::new();
        let mut out = vec![1.0; FRAME_VALUES];
        p.pull(&mut out);
        assert!(out.iter().all(|v| *v == 0.0));
        for _ in 0..3 {
            sim.push(&mut p, 0); // 30 ms
        }
        p.pull(&mut out);
        assert!(out.iter().all(|v| (*v - 0.25).abs() < 1e-6));
    }

    #[test]
    fn underrun_is_counted_raises_the_target_and_recovers() {
        let mut p = Playout::new(PlayoutConfig::default());
        let mut sim = Sim::new();
        for _ in 0..4 {
            sim.push(&mut p, 0);
        }
        let mut out = vec![0.0; FRAME_VALUES];
        p.pull(&mut out);
        let before = p.stats().target_ms;
        for _ in 0..10 {
            p.pull(&mut out);
        }
        assert!(p.stats().underruns >= 1);
        assert!(p.stats().target_ms > before, "{:?}", p.stats());
        for _ in 0..6 {
            sim.push(&mut p, 0);
        }
        p.pull(&mut out);
        assert!(out.iter().any(|v| *v != 0.0));
    }

    #[test]
    fn overrun_drops_oldest() {
        let mut p = Playout::new(PlayoutConfig {
            target_ms: 20,
            max_target_ms: 30,
            prebuffer_ms: 20,
            max_ms: 60,
        });
        let mut sim = Sim::new();
        for _ in 0..20 {
            sim.push(&mut p, 0); // 200 ms in total
        }
        assert!(p.stats().overruns >= 1);
        assert!(p.buffered_frames() <= SAMPLE_RATE as usize * 60 / 1000);
    }

    /// Steady 10 ms packets and 10 ms pulls: the buffer settles near 20-25 ms, not the old 30.
    #[test]
    fn steady_network_keeps_little_buffered() {
        let mut p = Playout::new(PlayoutConfig::default());
        let mut sim = Sim::new();
        let mut out = vec![0.0; FRAME_VALUES];
        for _ in 0..2 {
            sim.push(&mut p, 0);
        }
        for _ in 0..3000 {
            sim.push(&mut p, 0);
            p.pull(&mut out);
        }
        let s = p.stats();
        assert_eq!(s.underruns, 0, "{s:?}");
        assert!(s.target_ms < 26.0, "{s:?}");
        assert!(s.fill_ms < 30.0, "{s:?}");
    }

    /// Packets arriving up to 15 ms late: the target grows to cover it and nothing underruns.
    #[test]
    fn jittery_network_gets_a_bigger_buffer() {
        let mut p = Playout::new(PlayoutConfig::default());
        let mut sim = Sim::new();
        let mut out = vec![0.0; FRAME_VALUES];
        for _ in 0..2 {
            sim.push(&mut p, 0);
        }
        for i in 0..3000u64 {
            // Every 7th packet is 15 ms late; the pull schedule stays steady.
            let late = if i % 7 == 3 { 15 } else { 0 };
            sim.push(&mut p, late);
            p.pull(&mut out);
        }
        let s = p.stats();
        assert!(s.jitter_ms >= 14.0, "{s:?}");
        assert!(s.target_ms >= 30.0, "{s:?}");
        assert!(s.underruns <= 2, "{s:?}");
    }

    /// Sound that piled up in a stall must not stay as delay: gone in a moment if there is a pause in the speech,
    /// and within ten seconds even in a steady tone.
    #[test]
    fn a_pile_up_goes_away_quickly() {
        for (level, limit_ms) in [(0.001f32, 300), (0.25, 10_000)] {
            let mut p = Playout::new(PlayoutConfig::default());
            let t0 = Instant::now();
            let block = vec![level; FRAME_VALUES];
            let mut out = vec![0.0; FRAME_VALUES];
            for i in 0..500u64 {
                p.push_at(&block, t0 + Duration::from_millis(i * 10));
                if i >= 2 {
                    p.pull(&mut out);
                }
            }
            // The output stops for 100 ms while packets keep coming.
            for i in 500..510u64 {
                p.push_at(&block, t0 + Duration::from_millis(i * 10));
            }
            assert!(p.stats().fill_ms > 110.0, "{:?}", p.stats());
            for i in 510..510 + limit_ms / 10 {
                p.push_at(&block, t0 + Duration::from_millis(i * 10));
                p.pull(&mut out);
            }
            let s = p.stats();
            assert!(s.fill_ms < s.target_ms + 20.0, "level {level}: {s:?}");
            assert_eq!((s.underruns, s.overruns), (0, 0), "level {level}: {s:?}");
        }
    }

    /// An extra delay (lip sync) is held at once, without an underrun, and released again.
    #[test]
    fn extra_delay_is_added_and_removed_at_once() {
        let mut p = Playout::new(PlayoutConfig::default());
        let mut sim = Sim::new();
        let mut out = vec![0.0; FRAME_VALUES];
        for _ in 0..2 {
            sim.push(&mut p, 0);
        }
        for _ in 0..500 {
            sim.push(&mut p, 0);
            p.pull(&mut out);
        }
        let before = p.stats().fill_ms;
        p.set_extra_delay_ms(80.0);
        let s = p.stats();
        assert!(s.fill_ms >= before + 75.0, "{before} -> {s:?}");
        assert!(s.target_ms >= 80.0, "{s:?}");
        for _ in 0..1000 {
            sim.push(&mut p, 0);
            p.pull(&mut out);
        }
        let s = p.stats();
        assert!(s.fill_ms >= 80.0 && s.fill_ms < 120.0, "{s:?}");
        p.set_extra_delay_ms(0.0);
        assert!(p.stats().fill_ms < 40.0, "{:?}", p.stats());
        for _ in 0..1000 {
            sim.push(&mut p, 0);
            p.pull(&mut out);
        }
        let s = p.stats();
        assert_eq!(s.underruns, 0, "{s:?}");
        assert!(s.fill_ms < 35.0, "{s:?}");
    }

    /// Smooth mode keeps at least 60 ms buffered on the same steady network, and going back to low delay
    /// brings the buffer down again without a dropout.
    #[test]
    fn smooth_mode_keeps_more_and_switches_back() {
        let mut p = Playout::new(PlayoutConfig::default());
        let mut sim = Sim::new();
        let mut out = vec![0.0; FRAME_VALUES];
        p.set_smooth(true);
        for _ in 0..2 {
            sim.push(&mut p, 0);
        }
        for i in 0..6000u64 {
            sim.push(&mut p, 0);
            // The buffer can only grow when more arrives than is played: skip a few pulls, as a
            // device does while the buffer fills up after a switch.
            if i % 10 != 0 || i > 1000 {
                p.pull(&mut out);
            }
        }
        let s = p.stats();
        assert!(s.target_ms >= 60.0, "{s:?}");
        assert!(s.fill_ms >= 50.0, "{s:?}");
        p.set_smooth(false);
        for _ in 0..6000 {
            sim.push(&mut p, 0);
            p.pull(&mut out);
        }
        let s = p.stats();
        assert!(s.target_ms < 26.0, "{s:?}");
        assert!(s.fill_ms < 35.0, "{s:?}");
        assert_eq!(s.underruns, 0, "{s:?}");
    }

    /// Simulate a sender clock 200 ppm faster than the receiver: fill must stay bounded
    /// and no underrun/overrun may occur over a long run.
    #[test]
    fn drift_is_absorbed_without_glitches() {
        let mut p = Playout::new(PlayoutConfig::default());
        let t0 = Instant::now();
        let drift = 1.0002_f64;
        let blocks = 60_000u64; // 10 minutes of 10 ms blocks
        let mut acc = 0.0f64;
        let mut sent = 0u64;
        let mut out = vec![0.0; FRAME_VALUES];
        for _ in 0..3 {
            p.push_at(&ramp_block(), t0);
        }
        for b in 0..blocks {
            acc += drift;
            while acc >= 1.0 {
                sent += 1;
                // The sender's packets arrive on its own (faster) clock.
                let at = t0 + Duration::from_secs_f64(sent as f64 * 0.010 / drift);
                p.push_at(&ramp_block(), at.max(t0 + Duration::from_millis(b * 10)));
                acc -= 1.0;
            }
            p.pull(&mut out);
        }
        let s = p.stats();
        assert_eq!(s.underruns, 0, "{s:?}");
        assert_eq!(s.overruns, 0, "{s:?}");
        assert!(s.fill_ms > 8.0 && s.fill_ms < 80.0, "{s:?}");
    }

    #[test]
    fn drift_other_direction() {
        let mut p = Playout::new(PlayoutConfig::default());
        let t0 = Instant::now();
        let drift = 0.9998_f64;
        let mut acc = 0.0f64;
        let mut sent = 0u64;
        let mut out = vec![0.0; FRAME_VALUES];
        for _ in 0..3 {
            p.push_at(&ramp_block(), t0);
        }
        for b in 0..60_000u64 {
            acc += drift;
            while acc >= 1.0 {
                sent += 1;
                let at = t0 + Duration::from_secs_f64(sent as f64 * 0.010 / drift);
                p.push_at(&ramp_block(), at.max(t0 + Duration::from_millis(b * 10)));
                acc -= 1.0;
            }
            p.pull(&mut out);
        }
        let s = p.stats();
        assert_eq!(s.underruns, 0, "{s:?}");
        assert!(s.fill_ms > 8.0, "{s:?}");
    }
}
