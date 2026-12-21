//! Microphone clean-up on the sending side: noise suppression and an automatic level.
//!
//! * Noise suppression is RNNoise (the `nnnoiseless` port): a small neural network that estimates, per
//!   frequency band, how much of each 10 ms frame is speech, and turns the rest down. Fans, keyboards
//!   and hum fade out; the voice stays.
//! * The automatic level follows the loudness of speech (not of pauses) and steers it towards a
//!   comfortable level, slowly upwards and quickly downwards, with a soft limiter so nothing clips.
//!
//! Both work on the 10 ms, 48 kHz frames the capture thread produces. A microphone is mono, so the two
//! channels are mixed and written back as the same signal on both.

use nnnoiseless::DenoiseState;

use crate::codec::{CHANNELS, FRAME_SAMPLES};

/// Speech level the automatic gain aims for (RMS, full scale = 1.0): about -23 dBFS, the loudness of
/// a voice call.
const TARGET_DB: f32 = -23.0;
/// The gain stays within these limits, so a pause or a cough cannot send it to extremes.
const MAX_GAIN_DB: f32 = 18.0;
const MIN_GAIN_DB: f32 = -10.0;
/// How fast the gain may move per 10 ms frame: down quickly (loud speech must not stay too loud),
/// up slowly (so it does not pump between words).
const GAIN_DOWN_DB: f32 = 0.6;
const GAIN_UP_DB: f32 = 0.06;
/// Without noise suppression there is no speech probability; frames louder than this count as speech.
const SPEECH_GATE_DB: f32 = -50.0;

pub struct Voice {
    denoise: Box<DenoiseState<'static>>,
    mono: [f32; FRAME_SAMPLES],
    clean: [f32; FRAME_SAMPLES],
    /// Smoothed speech level in dBFS.
    speech_db: f32,
    gain_db: f32,
}

impl Default for Voice {
    fn default() -> Self {
        Self::new()
    }
}

impl Voice {
    pub fn new() -> Self {
        Self {
            denoise: DenoiseState::new(),
            mono: [0.0; FRAME_SAMPLES],
            clean: [0.0; FRAME_SAMPLES],
            speech_db: TARGET_DB,
            gain_db: 0.0,
        }
    }

    /// Current automatic gain in dB (for tests and diagnostics).
    pub fn gain_db(&self) -> f32 {
        self.gain_db
    }

    /// Clean one 10 ms frame of interleaved stereo samples in place. With both switches off the frame is
    /// left exactly as it was.
    pub fn process(&mut self, pcm: &mut [f32], denoise: bool, auto_level: bool) {
        if (!denoise && !auto_level) || pcm.len() != FRAME_SAMPLES * CHANNELS {
            return;
        }
        // RNNoise expects 16-bit sample values.
        for (m, f) in self.mono.iter_mut().zip(pcm.as_chunks::<CHANNELS>().0) {
            *m = (f[0] + f[1]) * 0.5 * 32768.0;
        }
        let speech = if denoise {
            let vad = self.denoise.process_frame(&mut self.clean, &self.mono);
            vad > 0.6
        } else {
            self.clean = self.mono;
            false
        };
        let rms = (self.clean.iter().map(|s| s * s).sum::<f32>() / FRAME_SAMPLES as f32).sqrt() / 32768.0;
        let db = 20.0 * rms.max(1e-9).log10();
        let mut gain = 1.0;
        if auto_level {
            let speech = if denoise {
                speech && db > -60.0
            } else {
                db > SPEECH_GATE_DB
            };
            if speech {
                // Follow the speech level over about a third of a second.
                self.speech_db += 0.03 * (db - self.speech_db);
                let want = (TARGET_DB - self.speech_db).clamp(MIN_GAIN_DB, MAX_GAIN_DB);
                let step = (want - self.gain_db).clamp(-GAIN_DOWN_DB, GAIN_UP_DB);
                self.gain_db += step;
            }
            // A sudden loud sound is turned down at once, whatever the speech level says.
            let peak = self.clean.iter().fold(0f32, |m, s| m.max(s.abs())) / 32768.0;
            let peak_db = 20.0 * peak.max(1e-9).log10() + self.gain_db;
            if peak_db > -1.0 {
                self.gain_db -= (peak_db + 1.0).min(6.0);
            }
            gain = 10f32.powf(self.gain_db / 20.0);
        }
        for (f, c) in pcm.as_chunks_mut::<CHANNELS>().0.iter_mut().zip(self.clean.iter()) {
            let v = soft_limit(c / 32768.0 * gain);
            f[0] = v;
            f[1] = v;
        }
    }
}

/// Unchanged below 0.8, then bent smoothly so the output never passes 1.0.
fn soft_limit(x: f32) -> f32 {
    const KNEE: f32 = 0.8;
    let a = x.abs();
    if a <= KNEE {
        x
    } else {
        let over = (a - KNEE) / (1.0 - KNEE);
        (KNEE + (1.0 - KNEE) * over.tanh()).copysign(x)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::FRAME_VALUES;

    fn rms(pcm: &[f32]) -> f32 {
        (pcm.iter().map(|s| s * s).sum::<f32>() / pcm.len() as f32).sqrt()
    }

    /// A deterministic noise source (no rand dependency in tests).
    struct Noise(u32);
    impl Noise {
        fn next(&mut self) -> f32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (self.0 >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
        }
    }

    #[test]
    fn off_leaves_the_frame_untouched() {
        let mut v = Voice::new();
        let mut pcm: Vec<f32> = (0..FRAME_VALUES).map(|i| (i as f32 * 0.01).sin() * 0.3).collect();
        let before = pcm.clone();
        v.process(&mut pcm, false, false);
        assert_eq!(pcm, before);
    }

    #[test]
    fn suppresses_steady_noise() {
        let mut v = Voice::new();
        let mut noise = Noise(7);
        let mut last = 0.0;
        let mut input = 0.0;
        for _ in 0..300 {
            let mut pcm: Vec<f32> = (0..FRAME_VALUES / 2)
                .flat_map(|_| {
                    let s = noise.next() * 0.05;
                    [s, s]
                })
                .collect();
            input = rms(&pcm);
            v.process(&mut pcm, true, false);
            last = rms(&pcm);
        }
        // Three seconds of hiss: RNNoise turns it down by about 10 dB (white noise is the hardest case; a fan
        // or hum, with its energy in a few bands, goes down further).
        assert!(last < input * 0.4, "noise {input} -> {last}");
    }

    #[test]
    fn auto_level_raises_a_quiet_voice_and_tames_a_loud_one() {
        let tone = |amp: f32, n: usize| -> Vec<f32> {
            (0..FRAME_SAMPLES)
                .flat_map(|i| {
                    let s = ((n * FRAME_SAMPLES + i) as f32 * 220.0 * std::f32::consts::TAU / 48_000.0).sin() * amp;
                    [s, s]
                })
                .collect()
        };
        // Quiet (-40 dBFS): the gain climbs towards its limit and the result is louder.
        let mut v = Voice::new();
        let mut out = 0.0;
        for n in 0..1500 {
            let mut pcm = tone(0.014, n);
            v.process(&mut pcm, false, true);
            out = rms(&pcm);
        }
        assert!(v.gain_db() > 12.0, "gain {}", v.gain_db());
        assert!(out > 0.014 * 0.707 * 3.0, "{out}");
        // Loud (near full scale): turned down, and never above 1.0.
        let mut v = Voice::new();
        for n in 0..500 {
            let mut pcm = tone(0.99, n);
            v.process(&mut pcm, false, true);
            assert!(pcm.iter().all(|s| s.abs() <= 1.0));
        }
        assert!(v.gain_db() < -5.0, "gain {}", v.gain_db());
    }

    #[test]
    fn limiter_is_transparent_below_the_knee() {
        assert_eq!(soft_limit(0.5), 0.5);
        assert_eq!(soft_limit(-0.79), -0.79);
        assert!(soft_limit(3.0) <= 1.0 && soft_limit(3.0) > 0.95);
        assert!(soft_limit(-3.0) >= -1.0);
        assert!(soft_limit(0.9) < 0.9 && soft_limit(0.9) > 0.85);
    }
}
