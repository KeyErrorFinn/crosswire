//! Opus encode/decode wrappers with a fixed stream format.
//!
//! Stream format for Phase 1 (system audio / headphones): 48 kHz, stereo,
//! 10 ms frames, f32 interleaved PCM inside the process.

use anyhow::{Context, Result};
use opus::{Application, Bitrate, Channels, Decoder, Encoder, Signal};

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
/// Samples per channel in one 10 ms frame.
pub const FRAME_SAMPLES: usize = 480;
/// Interleaved f32 values in one frame.
pub const FRAME_VALUES: usize = FRAME_SAMPLES * CHANNELS;
pub const FRAME_DURATION_MS: u64 = 10;

/// Upper bound for one encoded Opus packet (RFC 6716 recommends 1275 for a 20 ms frame).
const MAX_PACKET: usize = 1500;

pub struct AudioEncoder {
    enc: Encoder,
    out: Vec<u8>,
}

/// Encoder tuning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// System audio / music: full bandwidth, e.g. 128 kbps.
    Music(i32),
    /// Microphone speech, e.g. 64 kbps.
    Voice(i32),
}

impl AudioEncoder {
    pub fn new(profile: Profile) -> Result<Self> {
        let (signal, bitrate) = match profile {
            Profile::Music(b) => (Signal::Music, b),
            Profile::Voice(b) => (Signal::Voice, b),
        };
        // The low-delay mode looks 2.5 ms ahead instead of 6.5. What it leaves out is Opus' speech coder, which is for
        // bitrates far below ours.
        let mut enc =
            Encoder::new(SAMPLE_RATE, Channels::Stereo, Application::LowDelay).context("create opus encoder")?;
        enc.set_bitrate(Bitrate::Bits(bitrate))?;
        enc.set_vbr(true)?;
        enc.set_vbr_constraint(true)?;
        enc.set_signal(signal)?;
        enc.set_complexity(8)?;
        enc.set_inband_fec(false)?;
        enc.set_packet_loss_perc(0)?;
        Ok(Self {
            enc,
            out: vec![0u8; MAX_PACKET],
        })
    }

    /// How far ahead of the output the encoder looks (part of the delay it adds besides the frame itself).
    pub fn lookahead_ms(&mut self) -> f32 {
        self.enc
            .get_lookahead()
            .map(|s| s as f32 * 1000.0 / SAMPLE_RATE as f32)
            .unwrap_or(0.0)
    }

    /// Encode exactly one 10 ms frame (`FRAME_VALUES` interleaved f32 samples).
    pub fn encode(&mut self, pcm: &[f32]) -> Result<&[u8]> {
        anyhow::ensure!(
            pcm.len() == FRAME_VALUES,
            "expected {FRAME_VALUES} samples, got {}",
            pcm.len()
        );
        let n = self.enc.encode_float(pcm, &mut self.out)?;
        Ok(&self.out[..n])
    }
}

pub struct AudioDecoder {
    dec: Decoder,
}

impl AudioDecoder {
    pub fn new() -> Result<Self> {
        Ok(Self {
            dec: Decoder::new(SAMPLE_RATE, Channels::Stereo).context("create opus decoder")?,
        })
    }

    /// Decode one packet into `out` (must hold `FRAME_VALUES` or more).
    /// Returns samples per channel produced. `None` runs packet-loss concealment
    /// for one 10 ms frame.
    pub fn decode(&mut self, packet: Option<&[u8]>, out: &mut [f32]) -> Result<usize> {
        let n = match packet {
            Some(p) => self.dec.decode_float(p, out, false)?,
            None => {
                let want = FRAME_VALUES.min(out.len());
                self.dec.decode_float(&[], &mut out[..want], false)?
            }
        };
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn sine_frame(phase: &mut f64, freq: f64, amp: f32) -> Vec<f32> {
        let mut v = Vec::with_capacity(FRAME_VALUES);
        for _ in 0..FRAME_SAMPLES {
            let s = (*phase * std::f64::consts::TAU).sin() as f32 * amp;
            v.push(s);
            v.push(s);
            *phase += freq / SAMPLE_RATE as f64;
            if *phase >= 1.0 {
                *phase -= 1.0;
            }
        }
        v
    }

    #[test]
    fn roundtrip_preserves_energy_and_size() {
        let mut enc = AudioEncoder::new(Profile::Music(128_000)).unwrap();
        let mut dec = AudioDecoder::new().unwrap();
        let mut phase = 0.0;
        let mut out = vec![0f32; FRAME_VALUES];
        let mut rms_out = 0.0f64;
        let mut count = 0;
        for i in 0..100 {
            let pcm = sine_frame(&mut phase, 1000.0, 0.5);
            let pkt = enc.encode(&pcm).unwrap().to_vec();
            assert!(pkt.len() < 600, "packet too big: {}", pkt.len());
            let n = dec.decode(Some(&pkt), &mut out).unwrap();
            assert_eq!(n, FRAME_SAMPLES);
            if i >= 20 {
                rms_out += out.iter().map(|x| (*x as f64).powi(2)).sum::<f64>();
                count += out.len();
            }
        }
        let rms = (rms_out / count as f64).sqrt();
        // 0.5 amplitude sine => RMS ~0.354
        assert!((rms - 0.354).abs() < 0.05, "rms {rms}");
    }

    #[test]
    fn plc_produces_a_frame() {
        let mut enc = AudioEncoder::new(Profile::Music(128_000)).unwrap();
        let mut dec = AudioDecoder::new().unwrap();
        let mut phase = 0.0;
        let mut out = vec![0f32; FRAME_VALUES];
        for _ in 0..10 {
            let pcm = sine_frame(&mut phase, 440.0, 0.5);
            let pkt = enc.encode(&pcm).unwrap().to_vec();
            dec.decode(Some(&pkt), &mut out).unwrap();
        }
        let n = dec.decode(None, &mut out).unwrap();
        assert_eq!(n, FRAME_SAMPLES);
    }
}
