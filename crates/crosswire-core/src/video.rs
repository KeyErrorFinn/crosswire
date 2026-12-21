//! H.264 encode/decode for the webcam stream: the graphics card's encoder when there is one (see `hwenc`),
//! OpenH264 in software otherwise, and OpenH264 for decoding.
//!
//! Frames enter as NV12 (what the camera reader produces) and leave as NV12 again, so both ends
//! of the pipeline deal with a single raw format. Access units are Annex-B, which is what the
//! WebRTC packetizer in `str0m` expects.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use openh264::decoder::Decoder;
use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, RateControlMode};
use openh264::formats::{YUVSlices, YUVSource};

/// RTP clock rate for video (fixed by the RTP/H.264 spec).
pub const VIDEO_CLOCK_HZ: u32 = 90_000;

/// Which YCbCr matrix a frame uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Matrix {
    Bt601,
    Bt709,
}

/// How the numbers in an NV12 frame map to colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorInfo {
    pub matrix: Matrix,
    /// true: 0..255 (JPEG-style "full range"); false: 16..235 luma / 16..240 chroma ("limited").
    pub full_range: bool,
}

/// Everything in this program (H.264 stream, preview, virtual camera) uses BT.709 limited range,
/// which is what HD video and the apps reading cameras assume. Sources in another format are
/// converted once, at capture.
pub const CANONICAL: ColorInfo = ColorInfo {
    matrix: Matrix::Bt709,
    full_range: false,
};

impl ColorInfo {
    /// What to assume when a camera does not say: HD is 709, SD is 601, both limited range.
    pub fn assumed_for(height: u32) -> Self {
        ColorInfo {
            matrix: if height >= 720 { Matrix::Bt709 } else { Matrix::Bt601 },
            full_range: false,
        }
    }
}

fn kr_kb(m: Matrix) -> (f32, f32) {
    match m {
        Matrix::Bt601 => (0.299, 0.114),
        Matrix::Bt709 => (0.2126, 0.0722),
    }
}

/// Convert an NV12 frame from `from` to [`CANONICAL`] (matrix and range). Returns `false` and leaves
/// `out` untouched when no conversion is needed.
pub fn convert_to_canonical(src: &[u8], width: u32, height: u32, from: ColorInfo, out: &mut Vec<u8>) -> bool {
    if from == CANONICAL {
        return false;
    }
    let (w, h) = (width as usize, height as usize);
    out.resize(w * h * 3 / 2, 0);
    let (skr, skb) = kr_kb(from.matrix);
    let (dkr, dkb) = kr_kb(CANONICAL.matrix);
    let (skg, dkg) = (1.0 - skr - skb, 1.0 - dkr - dkb);
    let (y_off, y_scale, c_scale) = if from.full_range {
        (0.0, 255.0, 255.0)
    } else {
        (16.0, 219.0, 224.0)
    };
    for by in 0..h / 2 {
        for bx in 0..w / 2 {
            let ci = w * h + by * w + bx * 2;
            let cb = (src[ci] as f32 - 128.0) / c_scale;
            let cr = (src[ci + 1] as f32 - 128.0) / c_scale;
            let (mut cb_sum, mut cr_sum) = (0f32, 0f32);
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let i = (by * 2 + dy) * w + bx * 2 + dx;
                let yn = (src[i] as f32 - y_off) / y_scale;
                let r = yn + 2.0 * (1.0 - skr) * cr;
                let b = yn + 2.0 * (1.0 - skb) * cb;
                let g = (yn - skr * r - skb * b) / skg;
                let (r, g, b) = (r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0));
                let y2 = dkr * r + dkg * g + dkb * b;
                out[i] = (16.0 + 219.0 * y2).round().clamp(16.0, 235.0) as u8;
                cb_sum += (b - y2) / (2.0 * (1.0 - dkb));
                cr_sum += (r - y2) / (2.0 * (1.0 - dkr));
            }
            out[ci] = (128.0 + 224.0 * cb_sum / 4.0).round().clamp(16.0, 240.0) as u8;
            out[ci + 1] = (128.0 + 224.0 * cr_sum / 4.0).round().clamp(16.0, 240.0) as u8;
        }
    }
    true
}

/// Raw frame size for NV12: full-resolution luma plus half-resolution interleaved chroma.
pub fn nv12_len(width: u32, height: u32) -> usize {
    (width * height * 3 / 2) as usize
}

/// H.264 encoder for the sent webcam: the graphics card's encoder when there is one (less CPU, steadier
/// frame times, room for 1080p), otherwise OpenH264 in software. Both make constrained-baseline Annex-B.
pub struct VideoEncoder {
    backend: Backend,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
}

enum Backend {
    Hardware(crate::hwenc::HwEncoder),
    // Boxed: OpenH264's encoder state is large, the hardware one is a few COM pointers.
    Software(Box<SoftwareEncoder>),
}

pub struct EncodedFrame {
    /// Annex-B access unit.
    pub data: Vec<u8>,
    pub keyframe: bool,
}

impl VideoEncoder {
    /// `width` and `height` must be even. Uses the graphics card if it can (set the environment variable
    /// `CROSSWIRE_SOFTWARE_VIDEO=1` to always use the software encoder).
    pub fn new(width: u32, height: u32, fps: u32, bitrate_bps: u32) -> Result<Self> {
        if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            bail!("video size must be even, got {width}x{height}");
        }
        let hardware = if std::env::var_os("CROSSWIRE_SOFTWARE_VIDEO").is_some() {
            None
        } else {
            match crate::hwenc::HwEncoder::new(width, height, fps, bitrate_bps) {
                Ok(e) => {
                    tracing::info!("video encoder: {}", e.name());
                    Some(e)
                }
                Err(e) => {
                    tracing::info!("no hardware video encoder ({e:#}); using the software one");
                    None
                }
            }
        };
        let backend = match hardware {
            Some(h) => Backend::Hardware(h),
            None => Backend::Software(Box::new(SoftwareEncoder::new(width, height, fps, bitrate_bps)?)),
        };
        Ok(Self {
            backend,
            width,
            height,
            fps,
            bitrate: bitrate_bps,
        })
    }

    /// Always the software encoder (tests, and the fallback when the graphics card fails).
    pub fn software(width: u32, height: u32, fps: u32, bitrate_bps: u32) -> Result<Self> {
        Ok(Self {
            backend: Backend::Software(Box::new(SoftwareEncoder::new(width, height, fps, bitrate_bps)?)),
            width,
            height,
            fps,
            bitrate: bitrate_bps,
        })
    }

    /// Where the encoding runs, for the interface: "graphics card" or "software".
    pub fn kind(&self) -> &'static str {
        match self.backend {
            Backend::Hardware(_) => "graphics card",
            Backend::Software(_) => "software",
        }
    }

    /// Ask for a keyframe on the next `encode` (new viewer, packet loss reported).
    pub fn request_keyframe(&mut self) {
        match &mut self.backend {
            Backend::Hardware(h) => h.request_keyframe(),
            Backend::Software(s) => s.enc.force_intra_frame(),
        }
    }

    /// Change the bitrate while running.
    pub fn set_bitrate(&mut self, bps: u32) {
        self.bitrate = bps;
        match &mut self.backend {
            Backend::Hardware(h) => h.set_bitrate(bps),
            Backend::Software(s) => s.set_bitrate(bps),
        }
    }

    /// Encode one NV12 frame; returns the access units that are ready (normally one, none when the frame
    /// was skipped to keep the bitrate).
    pub fn encode(&mut self, nv12: &[u8]) -> Result<Vec<EncodedFrame>> {
        match &mut self.backend {
            Backend::Software(s) => Ok(s.encode(nv12)?.into_iter().collect()),
            Backend::Hardware(h) => match h.encode(nv12) {
                Ok(frames) => Ok(frames
                    .into_iter()
                    .map(|f| EncodedFrame {
                        data: f.data,
                        keyframe: f.keyframe,
                    })
                    .collect()),
                Err(e) => {
                    // A driver reset or a GPU that went away: carry on in software, starting with a keyframe.
                    tracing::warn!("hardware video encoder failed ({e:#}); switching to the software one");
                    self.backend = Backend::Software(Box::new(SoftwareEncoder::new(
                        self.width,
                        self.height,
                        self.fps,
                        self.bitrate,
                    )?));
                    self.request_keyframe();
                    self.encode(nv12)
                }
            },
        }
    }
}

struct SoftwareEncoder {
    enc: Encoder,
    width: usize,
    height: usize,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

impl SoftwareEncoder {
    fn new(width: u32, height: u32, fps: u32, bitrate_bps: u32) -> Result<Self> {
        let cfg = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate_bps))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .rate_control_mode(RateControlMode::Bitrate)
            .skip_frames(true)
            // A keyframe every two seconds lets a receiver that lost data recover on its own.
            .intra_frame_period(IntraFramePeriod::from_num_frames(fps * 2));
        let enc = Encoder::with_api_config(openh264::OpenH264API::from_source(), cfg)
            .map_err(|e| anyhow!("H.264 encoder: {e}"))?;
        let (w, h) = (width as usize, height as usize);
        Ok(Self {
            enc,
            width: w,
            height: h,
            y: vec![0; w * h],
            u: vec![0; w * h / 4],
            v: vec![0; w * h / 4],
        })
    }

    fn set_bitrate(&mut self, bps: u32) {
        let mut info = openh264_sys2::SBitrateInfo {
            iLayer: openh264_sys2::SPATIAL_LAYER_ALL,
            iBitrate: bps.min(i32::MAX as u32) as i32,
        };
        // SAFETY: the encoder is initialised (it encoded or was configured), and ENCODER_OPTION_BITRATE takes
        // a pointer to an SBitrateInfo that lives for the call. The bitrate is not a setting the wrapper
        // relies on.
        unsafe {
            let api = self.enc.raw_api();
            api.set_option(openh264_sys2::ENCODER_OPTION_BITRATE, (&raw mut info).cast());
        }
    }

    fn encode(&mut self, nv12: &[u8]) -> Result<Option<EncodedFrame>> {
        let (w, h) = (self.width, self.height);
        if nv12.len() != w * h * 3 / 2 {
            bail!("expected {} bytes of NV12, got {}", w * h * 3 / 2, nv12.len());
        }
        self.y.copy_from_slice(&nv12[..w * h]);
        for (i, uv) in nv12[w * h..].as_chunks::<2>().0.iter().enumerate() {
            self.u[i] = uv[0];
            self.v[i] = uv[1];
        }
        let src = YUVSlices::new((&self.y, &self.u, &self.v), (w, h), (w, w / 2, w / 2));
        let bits = self.enc.encode(&src).map_err(|e| anyhow!("H.264 encode: {e}"))?;
        let keyframe = matches!(bits.frame_type(), FrameType::IDR | FrameType::I);
        if matches!(bits.frame_type(), FrameType::Skip | FrameType::Invalid) {
            return Ok(None);
        }
        let mut data = Vec::new();
        bits.write_vec(&mut data);
        Ok(Some(EncodedFrame { data, keyframe }))
    }
}

pub struct VideoDecoder {
    dec: Decoder,
    nv12: Vec<u8>,
}

pub struct DecodedFrame<'a> {
    pub width: u32,
    pub height: u32,
    pub nv12: &'a [u8],
}

impl VideoDecoder {
    pub fn new() -> Result<Self> {
        let dec = Decoder::with_api_config(
            openh264::OpenH264API::from_source(),
            openh264::decoder::DecoderConfig::new(),
        )
        .map_err(|e| anyhow!("H.264 decoder: {e}"))?;
        Ok(Self { dec, nv12: Vec::new() })
    }

    /// Decode one access unit. `None` means the decoder needs more data (e.g. waiting for a keyframe).
    pub fn decode(&mut self, annex_b: &[u8]) -> Result<Option<DecodedFrame<'_>>> {
        let Some(yuv) = self.dec.decode(annex_b).map_err(|e| anyhow!("H.264 decode: {e}"))? else {
            return Ok(None);
        };
        let (w, h) = yuv.dimensions();
        let (ys, us, _vs) = yuv.strides();
        self.nv12.resize(w * h * 3 / 2, 0);
        for row in 0..h {
            self.nv12[row * w..(row + 1) * w].copy_from_slice(&yuv.y()[row * ys..row * ys + w]);
        }
        let base = w * h;
        for row in 0..h / 2 {
            for col in 0..w / 2 {
                let o = base + row * w + col * 2;
                self.nv12[o] = yuv.u()[row * us + col];
                self.nv12[o + 1] = yuv.v()[row * us + col];
            }
        }
        Ok(Some(DecodedFrame {
            width: w as u32,
            height: h as u32,
            nv12: &self.nv12,
        }))
    }
}

/// Where decoded video goes on the playing side.
pub enum VideoSink {
    /// Discard (statistics only).
    Null,
    /// Keep the most recent frames in a raw NV12 file (tests / debugging).
    File { path: PathBuf, written: u64 },
    /// The Windows virtual camera: registers the camera and feeds it frames (see `vcam`).
    Virtual {
        _camera: crate::vcam::VirtualCamera,
        feeder: crate::vcam::Feeder,
    },
    /// Several sinks at once (e.g. virtual camera plus in-app preview).
    Multi(Vec<VideoSink>),
    /// Hand the UI a small JPEG (base64) a few times per second.
    Preview {
        emit: Box<dyn FnMut(String) + Send>,
        last: Option<Instant>,
    },
}

impl VideoSink {
    pub fn write(&mut self, frame: &DecodedFrame<'_>) {
        match self {
            VideoSink::Null => {}
            VideoSink::Virtual { feeder, .. } => {
                feeder.send(frame.width, frame.height, frame.nv12);
            }
            VideoSink::Multi(sinks) => {
                for s in sinks {
                    s.write(frame);
                }
            }
            VideoSink::Preview { emit, last } => {
                let due = last.is_none_or(|t| t.elapsed() >= Duration::from_millis(25));
                if due {
                    *last = Some(Instant::now());
                    if let Ok(jpeg) = nv12_to_jpeg(frame.width, frame.height, frame.nv12, 640, 70) {
                        use base64::Engine as _;
                        emit(base64::engine::general_purpose::STANDARD.encode(jpeg));
                    }
                }
            }
            VideoSink::File { path, written } => {
                *written += 1;
                if *written % 10 == 1 {
                    let mut data = Vec::with_capacity(8 + frame.nv12.len());
                    data.extend_from_slice(&frame.width.to_le_bytes());
                    data.extend_from_slice(&frame.height.to_le_bytes());
                    data.extend_from_slice(frame.nv12);
                    let _ = std::fs::write(&*path, data);
                }
            }
        }
    }
}

/// Convert an NV12 frame (BT.709, limited range, see [`CANONICAL`]) to a JPEG no wider than
/// `max_width` (nearest-neighbour downscale by whole factors).
pub fn nv12_to_jpeg(width: u32, height: u32, nv12: &[u8], max_width: u32, quality: u8) -> Result<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if nv12.len() < w * h * 3 / 2 {
        bail!("short NV12 frame");
    }
    let step = (w as u32).div_ceil(max_width.max(1)).max(1) as usize;
    let (ow, oh) = (w / step, h / step);
    let mut rgb = Vec::with_capacity(ow * oh * 3);
    for oy in 0..oh {
        let y = oy * step;
        for ox in 0..ow {
            let x = ox * step;
            let luma = nv12[y * w + x] as i32 - 16;
            let uv = w * h + (y / 2) * w + (x / 2) * 2;
            let (u, v) = (nv12[uv] as i32 - 128, nv12[uv + 1] as i32 - 128);
            let c = 298 * luma;
            rgb.push(((c + 459 * v + 128) >> 8).clamp(0, 255) as u8);
            rgb.push(((c - 55 * u - 136 * v + 128) >> 8).clamp(0, 255) as u8);
            rgb.push(((c + 541 * u + 128) >> 8).clamp(0, 255) as u8);
        }
    }
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, quality)
        .encode(&rgb, ow as u16, oh as u16, jpeg_encoder::ColorType::Rgb)
        .map_err(|e| anyhow!("jpeg: {e}"))?;
    Ok(out)
}

/// Read back a file written by [`VideoSink::File`]: `(width, height, nv12)`.
pub fn read_frame_file(path: &std::path::Path) -> Result<(u32, u32, Vec<u8>)> {
    let d = std::fs::read(path)?;
    anyhow::ensure!(d.len() > 8, "frame file too short");
    let w = u32::from_le_bytes(d[0..4].try_into()?);
    let h = u32::from_le_bytes(d[4..8].try_into()?);
    Ok((w, h, d[8..].to_vec()))
}

/// Synthetic picture for tests: a horizontal luma ramp with a moving bright bar, constant chroma
/// (`TEST_U`, `TEST_V`) so the plane order can be verified after a round trip.
pub const TEST_U: u8 = 90;
pub const TEST_V: u8 = 200;

pub fn test_pattern(width: u32, height: u32, t: u64, out: &mut Vec<u8>) {
    let (w, h) = (width as usize, height as usize);
    out.resize(w * h * 3 / 2, 0);
    let bar = (t as usize * 7) % w;
    for y in 0..h {
        for x in 0..w {
            let ramp = 30 + (x * 150 / w) as u8;
            out[y * w + x] = if x >= bar && x < bar + w / 16 { 235 } else { ramp };
        }
    }
    for i in 0..w * h / 4 {
        out[w * h + i * 2] = TEST_U;
        out[w * h + i * 2 + 1] = TEST_V;
    }
}

/// Emits [`test_pattern`] frames at `fps` until dropped.
pub struct PatternThread {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl Drop for PatternThread {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

pub fn spawn_test_pattern<F>(width: u32, height: u32, fps: u32, mut on_frame: F) -> PatternThread
where
    F: FnMut(&[u8]) + Send + 'static,
{
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let join = std::thread::Builder::new()
        .name("video-test-pattern".into())
        .spawn(move || {
            let period = Duration::from_secs_f64(1.0 / fps.max(1) as f64);
            let start = Instant::now();
            let mut buf = Vec::new();
            let mut n = 0u64;
            while !s2.load(Ordering::SeqCst) {
                test_pattern(width, height, n, &mut buf);
                on_frame(&buf);
                n += 1;
                let due = start + period * n as u32;
                if let Some(wait) = due.checked_duration_since(Instant::now()) {
                    std::thread::sleep(wait);
                }
            }
        })
        .expect("spawn pattern thread");
    PatternThread { stop, join: Some(join) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Moving gradient with some texture; chroma varies too so a U/V mix-up would be caught.
    fn synth(w: usize, h: usize, t: usize) -> Vec<u8> {
        let mut f = vec![0u8; w * h * 3 / 2];
        for y in 0..h {
            for x in 0..w {
                f[y * w + x] = (((x + t * 3) * 255 / w) as u8).wrapping_add(((y * 40 / h) as u8) ^ (x as u8 & 8));
            }
        }
        for y in 0..h / 2 {
            for x in 0..w / 2 {
                f[w * h + y * w + x * 2] = (64 + x * 120 / w) as u8; // U
                f[w * h + y * w + x * 2 + 1] = (200 - y * 120 / h) as u8; // V
            }
        }
        f
    }

    fn psnr(a: &[u8], b: &[u8]) -> f64 {
        let mse = a
            .iter()
            .zip(b)
            .map(|(&x, &y)| (x as f64 - y as f64).powi(2))
            .sum::<f64>()
            / a.len() as f64;
        10.0 * (255.0f64 * 255.0 / mse.max(1e-9)).log10()
    }

    #[test]
    fn roundtrip_keeps_picture_and_chroma() {
        let (w, h) = (640usize, 360usize);
        let mut enc = VideoEncoder::software(w as u32, h as u32, 30, 2_000_000).unwrap();
        let mut dec = VideoDecoder::new().unwrap();
        let mut decoded = 0;
        let mut keyframes = 0;
        let mut bytes = 0;
        for t in 0..60 {
            let src = synth(w, h, t);
            let Some(ef) = enc.encode(&src).unwrap().pop() else {
                continue;
            };
            bytes += ef.data.len();
            keyframes += ef.keyframe as u32;
            if t == 0 {
                assert!(ef.keyframe, "first frame must be a keyframe");
            }
            if let Some(df) = dec.decode(&ef.data).unwrap() {
                decoded += 1;
                assert_eq!((df.width as usize, df.height as usize), (w, h));
                if t >= 10 {
                    let (yp, cp) = (
                        psnr(&src[..w * h], &df.nv12[..w * h]),
                        psnr(&src[w * h..], &df.nv12[w * h..]),
                    );
                    assert!(yp > 28.0, "luma PSNR too low at frame {t}: {yp:.1} dB");
                    assert!(cp > 28.0, "chroma PSNR too low at frame {t}: {cp:.1} dB");
                }
            }
        }
        assert!(decoded >= 55, "only {decoded} of 60 frames decoded");
        assert!(keyframes >= 1);
        println!(
            "{decoded} frames, {keyframes} keyframes, {} kbit/s",
            bytes * 8 / 2 / 1000
        );
    }

    #[test]
    fn requested_keyframe_is_produced() {
        let (w, h) = (320usize, 240usize);
        let mut enc = VideoEncoder::software(w as u32, h as u32, 30, 500_000).unwrap();
        for t in 0..5 {
            enc.encode(&synth(w, h, t)).unwrap();
        }
        enc.request_keyframe();
        let ef = enc.encode(&synth(w, h, 5)).unwrap().pop().unwrap();
        assert!(ef.keyframe);
    }

    /// Lowering the bitrate while running makes the software encoder produce less data.
    #[test]
    fn bitrate_can_be_lowered_while_running() {
        let (w, h) = (640usize, 360usize);
        let mut enc = VideoEncoder::software(w as u32, h as u32, 30, 3_000_000).unwrap();
        let size = |enc: &mut VideoEncoder, from: usize| -> usize {
            (from..from + 60)
                .flat_map(|t| enc.encode(&synth(w, h, t)).unwrap())
                .map(|f| f.data.len())
                .sum()
        };
        let high = size(&mut enc, 0);
        enc.set_bitrate(400_000);
        size(&mut enc, 60); // let rate control settle
        let low = size(&mut enc, 120);
        assert!(low * 2 < high, "{high} bytes before, {low} after");
    }

    #[test]
    fn preview_jpeg_is_small_and_valid() {
        let (w, h) = (1280u32, 720u32);
        let mut f = Vec::new();
        test_pattern(w, h, 3, &mut f);
        let jpeg = nv12_to_jpeg(w, h, &f, 640, 70).unwrap();
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8], "not a JPEG");
        assert!(jpeg.len() < 60_000, "preview too big: {} bytes", jpeg.len());
    }

    /// A frame of one colour, in the given format.
    fn solid(w: usize, h: usize, y: u8, u: u8, v: u8) -> Vec<u8> {
        let mut f = vec![y; w * h * 3 / 2];
        for i in 0..w * h / 4 {
            f[w * h + i * 2] = u;
            f[w * h + i * 2 + 1] = v;
        }
        f
    }

    #[test]
    fn canonical_frames_are_left_alone() {
        let f = solid(16, 16, 100, 128, 128);
        let mut out = Vec::new();
        assert!(!convert_to_canonical(&f, 16, 16, CANONICAL, &mut out));
    }

    #[test]
    fn full_range_grey_maps_to_limited_range() {
        let mut out = Vec::new();
        for (full, want) in [(0u8, 16u8), (255, 235), (128, 126)] {
            let f = solid(16, 16, full, 128, 128);
            let from = ColorInfo {
                matrix: Matrix::Bt709,
                full_range: true,
            };
            assert!(convert_to_canonical(&f, 16, 16, from, &mut out));
            assert!(
                (out[0] as i32 - want as i32).abs() <= 1,
                "Y {full} -> {} (want ~{want})",
                out[0]
            );
            assert!(
                (out[16 * 16] as i32 - 128).abs() <= 1 && (out[16 * 16 + 1] as i32 - 128).abs() <= 1,
                "grey must stay neutral"
            );
        }
    }

    #[test]
    fn bt601_red_becomes_bt709_red() {
        // Pure red in BT.601 limited range: Y=81, Cb=90, Cr=240. In BT.709 the same red is Y=63, Cb=102, Cr=240.
        let f = solid(16, 16, 81, 90, 240);
        let mut out = Vec::new();
        let from = ColorInfo {
            matrix: Matrix::Bt601,
            full_range: false,
        };
        assert!(convert_to_canonical(&f, 16, 16, from, &mut out));
        let (y, u, v) = (out[0] as i32, out[16 * 16] as i32, out[16 * 16 + 1] as i32);
        assert!(
            (y - 63).abs() <= 2 && (u - 102).abs() <= 2 && (v - 240).abs() <= 2,
            "got Y{y} U{u} V{v}"
        );
    }

    #[test]
    fn preview_colours_are_not_swapped_or_tinted() {
        // Pure red in canonical BT.709 -> red JPEG pixels (decoded back through the same maths).
        let (w, h) = (64u32, 64u32);
        let f = solid(64, 64, 63, 102, 240);
        let jpeg = nv12_to_jpeg(w, h, &f, 640, 95).unwrap();
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
        // Check the conversion maths directly on one pixel.
        let (c, u, v) = (298 * (63 - 16), 102 - 128, 240 - 128);
        let (r, g, b) = (
            (c + 459 * v + 128) >> 8,
            (c - 55 * u - 136 * v + 128) >> 8,
            (c + 541 * u + 128) >> 8,
        );
        assert!(r > 240 && g < 20 && b < 20, "red decoded as ({r},{g},{b})");
    }

    #[test]
    fn odd_size_is_rejected() {
        assert!(VideoEncoder::new(641, 360, 30, 1_000_000).is_err());
    }
}
