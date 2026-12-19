//! Playout buffer: absorbs network jitter and compensates sender/receiver clock drift.
//!
//! Decoded PCM is pushed in by the network side; the audio device callback pulls
//! fixed-size blocks. The buffer keeps its fill level near a target by gently
//! resampling (linear interpolation, at most +/-0.5 % speed change), which is far
//! below the audible threshold but enough to absorb real-world crystal drift
//! (tens to hundreds of ppm) without ever stalling.

use std::collections::VecDeque;

use crate::codec::{CHANNELS, SAMPLE_RATE};

#[derive(Debug, Clone, Copy)]
pub struct PlayoutConfig {
    /// Fill level the controller steers towards.
    pub target_ms: u32,
    /// Output starts only once this much audio is buffered (initial / after underrun).
    pub prebuffer_ms: u32,
    /// Above this fill, the oldest audio is discarded.
    pub max_ms: u32,
}

impl Default for PlayoutConfig {
    fn default() -> Self {
        Self {
            target_ms: 30,
            prebuffer_ms: 30,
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
}

impl Playout {
    pub fn new(cfg: PlayoutConfig) -> Self {
        let target = Self::ms_to_frames(cfg.target_ms) as f64;
        Self {
            cfg,
            q: VecDeque::with_capacity(Self::ms_to_frames(cfg.max_ms) + 4096),
            pos: 0.0,
            playing: false,
            fill_avg: target,
            ratio: 1.0,
            underruns: 0,
            overruns: 0,
        }
    }

    fn ms_to_frames(ms: u32) -> usize {
        (SAMPLE_RATE as usize * ms as usize) / 1000
    }

    /// Frames currently buffered (not counting the fractional position).
    pub fn buffered_frames(&self) -> usize {
        self.q.len()
    }

    /// Push interleaved stereo f32 samples.
    pub fn push(&mut self, samples: &[f32]) {
        for f in samples.as_chunks::<CHANNELS>().0 {
            self.q.push_back([f[0], f[1]]);
        }
        let max = Self::ms_to_frames(self.cfg.max_ms);
        if self.q.len() > max {
            // Too far behind (burst after a network stall): drop oldest, keep the target.
            let keep = Self::ms_to_frames(self.cfg.target_ms);
            let drop = self.q.len() - keep;
            self.q.drain(..drop);
            self.pos = 0.0;
            self.overruns += 1;
        }
    }

    /// Fill `out` (interleaved stereo f32) with audio; pads with silence on underrun.
    pub fn pull(&mut self, out: &mut [f32]) {
        let n_frames = out.len() / CHANNELS;
        let prebuffer = Self::ms_to_frames(self.cfg.prebuffer_ms);
        let target = Self::ms_to_frames(self.cfg.target_ms) as f64;

        if !self.playing {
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
        let err_ms = (self.fill_avg - target) * 1000.0 / SAMPLE_RATE as f64;
        // Positive error (too much buffered) => consume faster.
        let desired = 1.0 + (err_ms * 0.0003).clamp(-0.005, 0.005);
        self.ratio += 0.1 * (desired - self.ratio);

        for i in 0..n_frames {
            let idx = self.pos as usize;
            if idx + 1 >= self.q.len() {
                // Underrun: output silence for the rest and re-buffer.
                for v in &mut out[i * CHANNELS..] {
                    *v = 0.0;
                }
                self.underruns += 1;
                self.playing = false;
                self.pos = 0.0;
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

    pub fn stats(&self) -> PlayoutStats {
        PlayoutStats {
            fill_ms: (self.q.len() as f64 - self.pos) as f32 * 1000.0 / SAMPLE_RATE as f32,
            underruns: self.underruns,
            overruns: self.overruns,
            ratio: self.ratio as f32,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::FRAME_VALUES;

    fn ramp_block() -> Vec<f32> {
        vec![0.25; FRAME_VALUES]
    }

    #[test]
    fn silence_until_prebuffered_then_plays() {
        let mut p = Playout::new(PlayoutConfig::default());
        let mut out = vec![1.0; FRAME_VALUES];
        p.pull(&mut out);
        assert!(out.iter().all(|v| *v == 0.0));
        for _ in 0..4 {
            p.push(&ramp_block()); // 40 ms
        }
        p.pull(&mut out);
        assert!(out.iter().all(|v| (*v - 0.25).abs() < 1e-6));
    }

    #[test]
    fn underrun_is_counted_and_recovers() {
        let mut p = Playout::new(PlayoutConfig::default());
        for _ in 0..4 {
            p.push(&ramp_block());
        }
        let mut out = vec![0.0; FRAME_VALUES];
        for _ in 0..10 {
            p.pull(&mut out);
        }
        assert!(p.stats().underruns >= 1);
        for _ in 0..4 {
            p.push(&ramp_block());
        }
        p.pull(&mut out);
        assert!(out.iter().any(|v| *v != 0.0));
    }

    #[test]
    fn overrun_drops_oldest() {
        let mut p = Playout::new(PlayoutConfig {
            target_ms: 20,
            prebuffer_ms: 20,
            max_ms: 60,
        });
        for _ in 0..20 {
            p.push(&ramp_block()); // 200 ms in total
        }
        assert!(p.stats().overruns >= 1);
        assert!(p.buffered_frames() <= SAMPLE_RATE as usize * 60 / 1000);
    }

    /// Simulate a sender clock 200 ppm faster than the receiver: fill must stay bounded
    /// and no underrun/overrun may occur over a long run.
    #[test]
    fn drift_is_absorbed_without_glitches() {
        let mut p = Playout::new(PlayoutConfig::default());
        let drift = 1.0002_f64;
        let blocks = 60_000; // 10 minutes of 10 ms blocks
        let mut acc = 0.0f64;
        let mut out = vec![0.0; FRAME_VALUES];
        for _ in 0..4 {
            p.push(&ramp_block());
        }
        for _ in 0..blocks {
            acc += drift;
            while acc >= 1.0 {
                p.push(&ramp_block());
                acc -= 1.0;
            }
            p.pull(&mut out);
        }
        let s = p.stats();
        assert_eq!(s.underruns, 0, "{s:?}");
        assert_eq!(s.overruns, 0, "{s:?}");
        assert!(s.fill_ms > 10.0 && s.fill_ms < 80.0, "{s:?}");
    }

    #[test]
    fn drift_other_direction() {
        let mut p = Playout::new(PlayoutConfig::default());
        let drift = 0.9998_f64;
        let mut acc = 0.0f64;
        let mut out = vec![0.0; FRAME_VALUES];
        for _ in 0..4 {
            p.push(&ramp_block());
        }
        for _ in 0..60_000 {
            acc += drift;
            while acc >= 1.0 {
                p.push(&ramp_block());
                acc -= 1.0;
            }
            p.pull(&mut out);
        }
        let s = p.stats();
        assert_eq!(s.underruns, 0, "{s:?}");
        assert!(s.fill_ms > 10.0, "{s:?}");
    }
}
