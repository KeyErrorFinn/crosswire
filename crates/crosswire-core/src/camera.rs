//! Webcam capture through Media Foundation's source reader (no driver, no extra runtime).
//!
//! The reader negotiates the requested size/rate with the camera and converts whatever the camera
//! produces (YUY2, MJPEG, ...) to NV12, which is what the H.264 encoder wants.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use anyhow::{anyhow, bail, Context, Result};
use tracing::info;

use crate::video::{ColorInfo, Matrix};
use serde::Serialize;
use windows::core::{GUID, PWSTR};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED};

#[derive(Debug, Clone, Serialize)]
pub struct CameraInfo {
    /// Stable identifier (the device's symbolic link).
    pub id: String,
    pub name: String,
}

/// One captured frame, NV12 (Y plane followed by interleaved UV), tightly packed.
pub struct Frame<'a> {
    pub width: u32,
    pub height: u32,
    pub nv12: &'a [u8],
    /// Capture time in 100 ns units (device clock).
    pub timestamp_100ns: i64,
    /// Colour matrix / range the camera's NV12 uses (see `video::CANONICAL` for what the rest of
    /// the program expects).
    pub color: ColorInfo,
}

struct MfGuard {
    com: bool,
}

impl MfGuard {
    fn new() -> Result<Self> {
        unsafe {
            let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            MFStartup(MF_VERSION, MFSTARTUP_FULL).context("Media Foundation failed to start")?;
            Ok(Self { com })
        }
    }
}

impl Drop for MfGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            if self.com {
                CoUninitialize();
            }
        }
    }
}

fn pstr_to_string(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    let s = unsafe { p.to_string().unwrap_or_default() };
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    s
}

fn alloc_string(a: &IMFActivate, key: &GUID) -> String {
    let mut p = PWSTR::null();
    let mut len = 0u32;
    match unsafe { a.GetAllocatedString(key, &mut p, &mut len) } {
        Ok(()) => pstr_to_string(p),
        Err(_) => String::new(),
    }
}

fn enum_activates() -> Result<Vec<IMFActivate>> {
    unsafe {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.ok_or_else(|| anyhow!("no attributes"))?;
        attrs.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )?;
        let mut arr: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        MFEnumDeviceSources(&attrs, &mut arr, &mut count)?;
        let mut out = Vec::new();
        if !arr.is_null() {
            for i in 0..count as usize {
                if let Some(a) = (*arr.add(i)).take() {
                    out.push(a);
                }
            }
            CoTaskMemFree(Some(arr as *const _));
        }
        Ok(out)
    }
}

/// Cameras currently attached.
pub fn list_cameras() -> Result<Vec<CameraInfo>> {
    let _g = MfGuard::new()?;
    Ok(enum_activates()?
        .iter()
        .map(|a| CameraInfo {
            id: alloc_string(a, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK),
            name: alloc_string(a, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME),
        })
        .collect())
}

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

fn unpack(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}

pub struct CameraThread {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for CameraThread {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Capture from `device_id` (None = first camera) at roughly `width`x`height` @ `fps`.
/// `on_frame` runs on the capture thread; keep it quick. `on_error` is called once on failure.
pub fn spawn_camera<F, E>(
    device_id: Option<String>,
    width: u32,
    height: u32,
    fps: u32,
    mut on_frame: F,
    on_error: E,
) -> CameraThread
where
    F: FnMut(&Frame) + Send + 'static,
    E: FnOnce(anyhow::Error) + Send + 'static,
{
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let handle = std::thread::Builder::new()
        .name("camera-capture".into())
        .spawn(move || {
            if let Err(e) = capture_loop(device_id, width, height, fps, &stop2, &mut on_frame) {
                if !stop2.load(Ordering::SeqCst) {
                    on_error(e);
                }
            }
        })
        .expect("spawn camera thread");
    CameraThread {
        stop,
        handle: Some(handle),
    }
}

fn capture_loop(
    device_id: Option<String>,
    width: u32,
    height: u32,
    fps: u32,
    stop: &AtomicBool,
    on_frame: &mut dyn FnMut(&Frame),
) -> Result<()> {
    let _g = MfGuard::new()?;
    let activates = enum_activates()?;
    if activates.is_empty() {
        bail!("No camera found on this PC.");
    }
    let activate = match &device_id {
        None => &activates[0],
        Some(id) => activates
            .iter()
            .find(|a| &alloc_string(a, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK) == id)
            .ok_or_else(|| anyhow!("The selected camera is no longer available."))?,
    };
    unsafe {
        let source: IMFMediaSource = activate
            .ActivateObject()
            .context("Could not open the camera (is another app using it, or is camera access blocked in Windows privacy settings?)")?;
        let mut rattrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut rattrs, 2)?;
        let rattrs = rattrs.ok_or_else(|| anyhow!("no attributes"))?;
        rattrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        let reader = MFCreateSourceReaderFromMediaSource(&source, &rattrs)?;

        let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let mt = MFCreateMediaType()?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        mt.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height))?;
        mt.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
        reader
            .SetCurrentMediaType(stream, None, &mt)
            .with_context(|| format!("The camera does not support {width}x{height} at {fps} fps"))?;
        let actual = reader.GetCurrentMediaType(stream)?;
        let (w, h) = unpack(actual.GetUINT64(&MF_MT_FRAME_SIZE)?);
        let expected = (w * h * 3 / 2) as usize;
        // What colour format does the camera really deliver? Wrong assumptions here show up as tints.
        let matrix_attr = actual.GetUINT32(&MF_MT_YUV_MATRIX).unwrap_or(0);
        let range_attr = actual.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).unwrap_or(0);
        let assumed = ColorInfo::assumed_for(h);
        let color = ColorInfo {
            matrix: match matrix_attr {
                1 => Matrix::Bt709,
                2 => Matrix::Bt601,
                _ => assumed.matrix,
            },
            full_range: range_attr == 1,
        };
        info!("camera colour: matrix attribute {matrix_attr}, range attribute {range_attr} -> {color:?}");

        let mut buf: Vec<u8> = Vec::new();
        while !stop.load(Ordering::SeqCst) {
            let mut flags = 0u32;
            let mut ts = 0i64;
            let mut sample: Option<IMFSample> = None;
            reader.ReadSample(stream, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))?;
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                bail!("The camera stopped delivering frames (unplugged?)");
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                bail!("The camera stream ended");
            }
            let Some(sample) = sample else { continue };
            let media_buf = sample.ConvertToContiguousBuffer()?;
            let (mut p, mut max, mut cur) = (std::ptr::null_mut::<u8>(), 0u32, 0u32);
            media_buf.Lock(&mut p, Some(&mut max), Some(&mut cur))?;
            let len = cur as usize;
            if len >= expected {
                buf.clear();
                buf.extend_from_slice(std::slice::from_raw_parts(p, expected));
            }
            media_buf.Unlock()?;
            if len < expected {
                bail!("Unexpected frame size {len} (wanted {expected} for {w}x{h} NV12)");
            }
            on_frame(&Frame {
                width: w,
                height: h,
                nv12: &buf,
                timestamp_100ns: ts,
                color,
            });
        }
        let _ = source.Shutdown();
    }
    Ok(())
}
