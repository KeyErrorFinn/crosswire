//! H.264 encoding on the graphics card, through the Media Foundation encoder the GPU driver installs
//! (NVIDIA NVENC, AMD AMF, Intel Quick Sync).
//!
//! These encoders are asynchronous Media Foundation transforms: they announce through events when they
//! want a frame (`METransformNeedInput`) and when a coded one is ready (`METransformHaveOutput`). The
//! camera hands us one frame at a time, so [`HwEncoder::encode`] feeds it when the encoder asks and waits
//! a few milliseconds for the result, which is all a hardware encoder in low-latency mode needs.
//!
//! The stream is constrained baseline (what the software encoder makes and every decoder reads), with
//! no B-frames, constant bitrate and a keyframe every two seconds.

use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::VARIANT;

/// How long [`HwEncoder::encode`] waits for the encoder (it normally answers in 2 to 5 ms).
const WAIT: Duration = Duration::from_millis(30);

pub struct HwEncoder {
    mft: IMFTransform,
    events: IMFMediaEventGenerator,
    codec: Option<ICodecAPI>,
    activate: IMFActivate,
    name: String,
    in_id: u32,
    out_id: u32,
    width: u32,
    height: u32,
    fps: u32,
    /// Times the encoder asked for input that we had nothing to give.
    wants_input: u32,
    frame: u64,
    provides_samples: bool,
    out_size: u32,
    /// SPS and PPS, put in front of a keyframe that comes without them.
    sequence_header: Vec<u8>,
}

// SAFETY: the encoder is made in the multithreaded COM apartment, where Media Foundation transforms may be
// called from any thread; it is used by one thread at a time (it moves into the camera thread's callback).
unsafe impl Send for HwEncoder {}

/// One coded picture, Annex-B.
pub struct HwFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
}

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

impl HwEncoder {
    /// The first hardware encoder that accepts the format, or an error if there is none (no GPU encoder,
    /// a VM, a remote session).
    pub fn new(width: u32, height: u32, fps: u32, bitrate_bps: u32) -> Result<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_FULL).context("Media Foundation failed to start")?;
            let input = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: MFVideoFormat_NV12,
            };
            let output = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: MFVideoFormat_H264,
            };
            let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&input),
                Some(&output),
                &mut list,
                &mut count,
            )
            .context("list hardware encoders")?;
            let activates: Vec<IMFActivate> = if list.is_null() {
                Vec::new()
            } else {
                let v = std::slice::from_raw_parts_mut(list, count as usize)
                    .iter_mut()
                    .filter_map(|a| a.take())
                    .collect();
                CoTaskMemFree(Some(list as *const _));
                v
            };
            if activates.is_empty() {
                bail!("no hardware H.264 encoder on this PC");
            }
            let mut last_err = anyhow!("no hardware H.264 encoder accepted the format");
            for activate in activates {
                match Self::open(activate, width, height, fps, bitrate_bps) {
                    Ok(e) => return Ok(e),
                    Err(e) => {
                        tracing::info!("hardware encoder skipped: {e:#}");
                        last_err = e;
                    }
                }
            }
            Err(last_err)
        }
    }

    unsafe fn open(activate: IMFActivate, width: u32, height: u32, fps: u32, bitrate_bps: u32) -> Result<Self> {
        let name = friendly_name(&activate).unwrap_or_else(|| "hardware encoder".into());
        let mft: IMFTransform = activate.ActivateObject().context("activate")?;
        let result = (|| -> Result<Self> {
            let attrs = mft.GetAttributes().context("attributes")?;
            // Hardware encoders are asynchronous and refuse to work until told the caller knows that.
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1).context("unlock")?;
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            let (mut ins, mut outs) = ([0u32], [0u32]);
            // E_NOTIMPL means the ids are simply 0.
            let _ = mft.GetStreamIDs(&mut ins, &mut outs);
            let (in_id, out_id) = (ins[0], outs[0]);

            let codec: Option<ICodecAPI> = mft.cast().ok();
            if let Some(c) = &codec {
                // Optional settings: an encoder that does not know one keeps its default.
                let _ = c.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
                let _ = c.SetValue(
                    &CODECAPI_AVEncCommonRateControlMode,
                    &VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32),
                );
                let _ = c.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(bitrate_bps));
                let _ = c.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(fps * 2));
                let _ = c.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32));
            }

            // The output type comes first for encoders; try the profiles every decoder reads.
            let mut set = false;
            for profile in [eAVEncH264VProfile_ConstrainedBase, eAVEncH264VProfile_Base] {
                let t = MFCreateMediaType()?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
                t.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps)?;
                t.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height))?;
                t.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
                t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
                t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                t.SetUINT32(&MF_MT_MPEG2_PROFILE, profile.0 as u32)?;
                if mft.SetOutputType(out_id, &t, 0).is_ok() {
                    set = true;
                    break;
                }
            }
            if !set {
                bail!("{name} has no baseline profile");
            }
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            t.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height))?;
            t.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
            t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            mft.SetInputType(in_id, &t, 0)
                .with_context(|| format!("{name} refused NV12 {width}x{height}"))?;

            let info = mft.GetOutputStreamInfo(out_id).context("output info")?;
            let provides = info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32
                != 0;
            let sequence_header = mft
                .GetOutputCurrentType(out_id)
                .ok()
                .and_then(|t| blob(&t, &MF_MT_MPEG_SEQUENCE_HEADER))
                .unwrap_or_default();

            mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let events: IMFMediaEventGenerator = mft.cast().context("events")?;
            Ok(Self {
                mft: mft.clone(),
                events,
                codec,
                activate: activate.clone(),
                name: name.clone(),
                in_id,
                out_id,
                width,
                height,
                fps,
                wants_input: 0,
                frame: 0,
                provides_samples: provides,
                out_size: info.cbSize.max(width * height),
                sequence_header,
            })
        })();
        if result.is_err() {
            let _ = activate.ShutdownObject();
        }
        result
    }

    /// The driver's name for the encoder, e.g. "NVIDIA H.264 Encoder MFT".
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn request_keyframe(&mut self) {
        if let Some(c) = &self.codec {
            unsafe {
                let _ = c.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
            }
        }
    }

    /// Change the bitrate while running (the bandwidth controller lowers it on a congested network).
    pub fn set_bitrate(&mut self, bps: u32) {
        if let Some(c) = &self.codec {
            unsafe {
                let _ = c.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(bps));
            }
        }
    }

    /// Encode one NV12 frame. Returns the coded pictures that came out meanwhile: usually this frame,
    /// sometimes none (the encoder was still busy; the frame is dropped) or two.
    pub fn encode(&mut self, nv12: &[u8]) -> Result<Vec<HwFrame>> {
        let expected = (self.width * self.height * 3 / 2) as usize;
        if nv12.len() != expected {
            bail!("expected {expected} bytes of NV12, got {}", nv12.len());
        }
        let sample = unsafe { self.make_sample(nv12)? };
        let mut out = Vec::new();
        let mut fed = false;
        if self.wants_input > 0 {
            unsafe { self.mft.ProcessInput(self.in_id, &sample, 0)? };
            self.wants_input -= 1;
            fed = true;
        }
        let deadline = Instant::now() + WAIT;
        loop {
            match unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(ev) => {
                    let kind = unsafe { ev.GetType()? };
                    if kind == METransformNeedInput.0 as u32 {
                        if fed {
                            self.wants_input += 1;
                        } else {
                            unsafe { self.mft.ProcessInput(self.in_id, &sample, 0)? };
                            fed = true;
                        }
                    } else if kind == METransformHaveOutput.0 as u32 {
                        if let Some(f) = unsafe { self.take_output()? } {
                            out.push(f);
                        }
                    }
                }
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    if (fed && !out.is_empty()) || Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_micros(500));
                }
                Err(e) => return Err(anyhow!("{}: {e}", self.name)),
            }
        }
        if fed {
            self.frame += 1;
        }
        Ok(out)
    }

    unsafe fn make_sample(&self, nv12: &[u8]) -> Result<IMFSample> {
        let buf = MFCreateMemoryBuffer(nv12.len() as u32)?;
        let mut ptr = std::ptr::null_mut();
        buf.Lock(&mut ptr, None, None)?;
        std::ptr::copy_nonoverlapping(nv12.as_ptr(), ptr, nv12.len());
        buf.Unlock()?;
        buf.SetCurrentLength(nv12.len() as u32)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buf)?;
        let duration = 10_000_000 / self.fps.max(1) as i64;
        sample.SetSampleTime(self.frame as i64 * duration)?;
        sample.SetSampleDuration(duration)?;
        Ok(sample)
    }

    unsafe fn take_output(&mut self) -> Result<Option<HwFrame>> {
        let given = if self.provides_samples {
            None
        } else {
            let s = MFCreateSample()?;
            s.AddBuffer(&MFCreateMemoryBuffer(self.out_size)?)?;
            Some(s)
        };
        let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: self.out_id,
            pSample: ManuallyDrop::new(given),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;
        let r = self.mft.ProcessOutput(0, &mut buffers, &mut status);
        let sample = ManuallyDrop::take(&mut buffers[0].pSample);
        drop(ManuallyDrop::take(&mut buffers[0].pEvents));
        if let Err(e) = r {
            if e.code() == MF_E_TRANSFORM_STREAM_CHANGE {
                // The encoder settled on its final output format: take it and carry on.
                let t = self.mft.GetOutputAvailableType(self.out_id, 0)?;
                self.mft.SetOutputType(self.out_id, &t, 0)?;
                if let Some(h) = blob(&t, &MF_MT_MPEG_SEQUENCE_HEADER) {
                    self.sequence_header = h;
                }
                return Ok(None);
            }
            if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT {
                return Ok(None);
            }
            return Err(anyhow!("{}: {e}", self.name));
        }
        let Some(sample) = sample else { return Ok(None) };
        let keyframe = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
        let buf = sample.ConvertToContiguousBuffer()?;
        let mut ptr = std::ptr::null_mut();
        let mut len = 0u32;
        buf.Lock(&mut ptr, None, Some(&mut len))?;
        let coded = std::slice::from_raw_parts(ptr, len as usize).to_vec();
        buf.Unlock()?;
        let mut data = Vec::with_capacity(coded.len() + self.sequence_header.len());
        if keyframe && !has_sps(&coded) {
            data.extend_from_slice(&self.sequence_header);
        }
        data.extend_from_slice(&coded);
        Ok(Some(HwFrame { data, keyframe }))
    }
}

impl Drop for HwEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.activate.ShutdownObject();
        }
    }
}

unsafe fn friendly_name(a: &IMFActivate) -> Option<String> {
    let mut p = PWSTR::null();
    let mut len = 0u32;
    a.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut len)
        .ok()?;
    let s = p.to_string().ok();
    CoTaskMemFree(Some(p.0 as *const _));
    s
}

unsafe fn blob(t: &IMFMediaType, key: &GUID) -> Option<Vec<u8>> {
    let size = t.GetBlobSize(key).ok()?;
    let mut v = vec![0u8; size as usize];
    t.GetBlob(key, &mut v, None).ok()?;
    Some(v)
}

/// Does an Annex-B access unit carry a sequence parameter set (NAL type 7)?
fn has_sps(au: &[u8]) -> bool {
    au.windows(4).any(|w| w[..3] == [0, 0, 1] && w[3] & 0x1f == 7)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_sps_in_annex_b() {
        assert!(has_sps(&[0, 0, 0, 1, 0x67, 0x42, 0, 0, 1, 0x68]));
        assert!(!has_sps(&[0, 0, 0, 1, 0x65, 0x88, 0x84]));
    }

    /// Encodes real frames on this PC's GPU when it has an encoder, and checks the result decodes with the
    /// software decoder the other side uses. Skips (passes) on a PC without one.
    #[test]
    fn hardware_frames_decode_with_openh264() {
        let (w, h) = (640, 360);
        let mut enc = match HwEncoder::new(w, h, 30, 2_000_000) {
            Ok(e) => e,
            Err(e) => {
                eprintln!("no hardware encoder here: {e:#}");
                return;
            }
        };
        let mut dec = crate::video::VideoDecoder::new().unwrap();
        let mut frame = Vec::new();
        let (mut coded, mut decoded, mut keyframes) = (0, 0, 0);
        for t in 0..60 {
            crate::video::test_pattern(w, h, t, &mut frame);
            if t == 30 {
                enc.request_keyframe();
            }
            for f in enc.encode(&frame).unwrap() {
                coded += 1;
                keyframes += f.keyframe as u32;
                if let Ok(Some(d)) = dec.decode(&f.data) {
                    assert_eq!((d.width, d.height), (w, h));
                    decoded += 1;
                }
            }
            std::thread::sleep(Duration::from_millis(33));
        }
        eprintln!(
            "{}: {coded} coded, {decoded} decoded, {keyframes} keyframes",
            enc.name()
        );
        assert!(coded >= 50, "only {coded} of 60 frames came out");
        assert!(decoded >= coded - 2, "{decoded} of {coded} decoded");
        assert!(keyframes >= 2, "{keyframes} keyframes");
    }
}
