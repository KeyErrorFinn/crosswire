//! Webcam capture through Media Foundation's source reader (no driver, no extra runtime).
//!
//! The reader negotiates the requested size/rate with the camera and converts whatever the camera
//! produces (YUY2, MJPEG, ...) to NV12, which is what the H.264 encoder wants.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use tracing::info;

use crate::device::DeviceSlot;
use crate::video::{ColorInfo, Matrix, CANONICAL};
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
    /// How long ago the camera took the picture, in ms, if its driver says so.
    pub age_ms: Option<f32>,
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
        // Never our own virtual camera (it would film itself); webcams before capture cards and other
        // virtual cameras, so the first in the list is the one people mean.
        out.retain(|a| !is_own_camera(&alloc_string(a, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME)));
        out.sort_by_key(|a| rank(&alloc_string(a, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME)));
        Ok(out)
    }
}

fn is_own_camera(name: &str) -> bool {
    name.eq_ignore_ascii_case(crate::vcam::CAMERA_NAME)
}

/// 0 for what looks like a webcam, 1 for capture cards and virtual cameras (stable sort keeps the rest of the
/// system's order).
fn rank(name: &str) -> u8 {
    const NOT_A_WEBCAM: [&str; 9] = [
        "capture", "hd60", "4k60", "cam link", "virtual", "obs", "ndi", "xsplit", "screen",
    ];
    let n = name.to_ascii_lowercase();
    u8::from(NOT_A_WEBCAM.iter().any(|w| n.contains(w)))
}

/// Cameras currently attached, webcams first (see [`rank`]).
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

/// Capture from the camera in `device` (None = first camera) at `width`x`height` @ `fps`, or at 1280x720
/// if the camera cannot do that size (frames carry their real size; `on_warn` says so once).
/// `on_frame` runs on the capture thread; keep it quick. `on_error` is called once on failure.
///
/// Choosing another camera in `device` while it runs switches to it; if that one will not open, it goes
/// back to the last camera that worked and says so through `on_warn`.
///
/// While `off()` is true the camera is closed (its light goes out and another connection or app can use it)
/// and black frames keep the stream going. When it turns false the camera opens again; if it is busy, black
/// frames continue and it is tried again every half second.
#[allow(clippy::too_many_arguments)]
pub fn spawn_camera<F, W, E, O>(
    device: Arc<DeviceSlot>,
    width: u32,
    height: u32,
    fps: u32,
    mut on_frame: F,
    on_warn: W,
    on_error: E,
    off: O,
) -> CameraThread
where
    F: FnMut(&Frame) + Send + 'static,
    W: Fn(String) + Send + 'static,
    E: FnOnce(anyhow::Error) + Send + 'static,
    O: Fn() -> bool + Send + 'static,
{
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let handle = std::thread::Builder::new()
        .name("camera-capture".into())
        .spawn(move || {
            // The last camera that opened, to go back to if a newly chosen one will not.
            let mut good: Option<Option<String>> = None;
            // The size the camera delivered last, for the black frames while it is closed.
            let mut size = (width, height);
            // Being opened again after it was off: if it will not open (another connection lets go of it a moment
            // later, or another app has it), the stream stays black and it is retried instead of ending the session.
            let mut reopening = false;
            let mut busy: Option<(Instant, bool)> = None; // since when, and whether the user was told
            loop {
                if off() || busy.is_some() {
                    let wait = (!off()).then_some(Duration::from_millis(500));
                    if !black_frames(size, fps, &stop2, &off, wait, &mut on_frame) {
                        return;
                    }
                    reopening = true;
                    if off() {
                        continue;
                    }
                }
                let (device_id, generation) = device.get();
                let mut opened = false;
                let switched = || device.generation() != generation || off();
                let result = capture_loop(
                    device_id.clone(),
                    width,
                    height,
                    fps,
                    &stop2,
                    &switched,
                    &mut opened,
                    &mut size,
                    &mut on_frame,
                    &on_warn,
                );
                if opened {
                    good = Some(device_id.clone());
                    reopening = false;
                    busy = None;
                }
                match result {
                    Ok(true) => continue, // another camera was chosen, or the camera was switched off
                    Ok(false) => return,
                    Err(e) => {
                        if stop2.load(Ordering::SeqCst) {
                            return;
                        }
                        if let Some(prev) = good.clone().filter(|g| !opened && *g != device_id) {
                            on_warn(format!(
                                "Could not open that camera ({e:#}); went back to the previous one."
                            ));
                            device.revert(generation, prev);
                            continue;
                        }
                        if reopening && !opened {
                            let (since, told) = busy.get_or_insert((Instant::now(), false));
                            if !*told && since.elapsed() >= BUSY_WARNING {
                                *told = true;
                                on_warn(format!("The camera is busy ({e:#}); sending black until it is free."));
                            }
                            continue;
                        }
                        on_error(e);
                        return;
                    }
                }
            }
        })
        .expect("spawn camera thread");
    CameraThread {
        stop,
        handle: Some(handle),
    }
}

/// How long the camera may stay busy after being switched back on before the user is told.
const BUSY_WARNING: Duration = Duration::from_secs(3);

/// Black frames at `fps` (BT.709 limited range, so no conversion) until `off()` turns false, `wait` has passed,
/// or the thread is stopped (returns false then).
fn black_frames(
    (w, h): (u32, u32),
    fps: u32,
    stop: &AtomicBool,
    off: &dyn Fn() -> bool,
    wait: Option<Duration>,
    on_frame: &mut dyn FnMut(&Frame),
) -> bool {
    let luma = (w * h) as usize;
    let mut black = vec![16u8; luma];
    black.resize(luma * 3 / 2, 128);
    let period = Duration::from_secs_f64(1.0 / fps.max(1) as f64);
    let started = Instant::now();
    let mut next = started;
    let mut n = 0i64;
    loop {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        match wait {
            Some(wait) if started.elapsed() >= wait => return true,
            None if !off() => return true,
            _ => {}
        }
        on_frame(&Frame {
            width: w,
            height: h,
            nv12: &black,
            timestamp_100ns: n * period.as_nanos() as i64 / 100,
            age_ms: None,
            color: CANONICAL,
        });
        n += 1;
        next += period;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }
    }
}

/// Runs until stopped (`Ok(false)`) or until another camera is chosen or the camera is switched off (`Ok(true)`).
#[allow(clippy::too_many_arguments)]
fn capture_loop(
    device_id: Option<String>,
    width: u32,
    height: u32,
    fps: u32,
    stop: &AtomicBool,
    switched: &dyn Fn() -> bool,
    opened: &mut bool,
    size: &mut (u32, u32),
    on_frame: &mut dyn FnMut(&Frame),
    on_warn: &dyn Fn(String),
) -> Result<bool> {
    let _g = MfGuard::new()?;
    let activates = enum_activates()?;
    if activates.is_empty() {
        bail!("No camera found on this PC.");
    }
    let activate = match &device_id {
        None => &activates[0], // the most webcam-like one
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
        let set_size = |w: u32, h: u32| -> windows::core::Result<()> {
            let mt = MFCreateMediaType()?;
            mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            mt.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h))?;
            mt.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
            reader.SetCurrentMediaType(stream, None, &mt)
        };
        // The size asked for, else 720p, which practically every webcam offers.
        if set_size(width, height).is_err() {
            const FALLBACK: (u32, u32) = (1280, 720);
            if (width, height) == FALLBACK {
                bail!("The camera does not support {width}x{height} at {fps} fps");
            }
            set_size(FALLBACK.0, FALLBACK.1)
                .with_context(|| format!("The camera does not support {width}x{height} or 1280x720 at {fps} fps"))?;
            on_warn(format!(
                "This camera cannot film {width}x{height} at {fps} fps; sending {}x{} instead.",
                FALLBACK.0, FALLBACK.1
            ));
        }
        let actual = reader.GetCurrentMediaType(stream)?;
        *opened = true;
        let (w, h) = unpack(actual.GetUINT64(&MF_MT_FRAME_SIZE)?);
        *size = (w, h);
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
            if switched() {
                let _ = source.Shutdown();
                return Ok(true);
            }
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
                age_ms: picture_age_ms(&sample),
                color,
            });
        }
        let _ = source.Shutdown();
    }
    Ok(false)
}

/// How long ago the camera took this picture. The driver stamps it with Windows' performance counter in 100 ns units,
/// the clock `MFGetSystemTime` reads [V: Microsoft's documentation of both; I: not every driver does it].
fn picture_age_ms(sample: &IMFSample) -> Option<f32> {
    // SAFETY: plain calls on a live object.
    let (taken, now) = unsafe {
        let taken = sample.GetUINT64(&MFSampleExtension_DeviceReferenceSystemTime).ok()?;
        (taken as i64, MFGetSystemTime())
    };
    let ms = (now - taken) as f32 / 10_000.0;
    // Anything else is a driver with another clock.
    (0.0..1000.0).contains(&ms).then_some(ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webcams_come_before_capture_cards_and_virtual_cameras() {
        assert_eq!(rank("Logitech StreamCam"), 0);
        assert_eq!(rank("Integrated Camera"), 0);
        assert_eq!(rank("Game Capture HD60 Pro"), 1);
        assert_eq!(rank("OBS Virtual Camera"), 1);
        assert!(is_own_camera("Crosswire Camera"));
        assert!(!is_own_camera("Logitech StreamCam"));
    }
}
