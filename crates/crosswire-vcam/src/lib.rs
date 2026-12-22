//! Virtual camera media source for Windows 11 (`MFCreateVirtualCamera`).
//!
//! This DLL is loaded by the Windows *Frame Server* service, not by our app. It exposes one camera
//! (NV12 @ 30 fps, 1920x1080 or 1280x720, whichever the camera app picks) whose pictures come from the app through
//! shared memory:
//!
//! ```text
//! app (user session)  --shared memory-->  this DLL (Frame Server)  --> Teams / Zoom / Chrome ...
//! ```
//!
//! Frames travel through the named shared-memory section `Global\KeyErrorFinn.CrosswireVCam` (see "Frame feed" below);
//! the app writes frames at their own size (up to 1920x1080) and this DLL scales them to the size the camera app picked.
//! While nobody is feeding the camera the camera shows a dark grey "no signal" picture.
//!
//! The DLL must be registered once, as administrator, under `HKLM\SOFTWARE\Classes\CLSID\{CLSID}`
//! (see `scripts/install-vcam.ps1`).
//!
//! On Windows 10, which has no virtual camera API, the same DLL also holds a DirectShow capture filter (see [`dshow`]),
//! registered with `regsvr32`. It runs inside each camera app and reads a section the app creates in the session.

#![allow(non_snake_case)]

pub mod dshow;

use std::collections::VecDeque;
use std::ffi::c_void;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::{implement, w, ComObject, IUnknown, Interface, Ref, Result, BOOL, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_NOINTERFACE, E_POINTER, INVALID_HANDLE_VALUE, S_FALSE, S_OK,
};
use windows::Win32::Media::KernelStreaming::{IKsControl, IKsControl_Impl, KSIDENTIFIER, PINNAME_VIDEO_CAPTURE};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, OpenFileMappingW, VirtualQuery, FILE_MAP_READ, FILE_MAP_WRITE,
    MEMORY_BASIC_INFORMATION, PAGE_READWRITE,
};

/// CLSID of the media source. Keep in sync with `crosswire_core::vcam::CLSID` and the install script.
pub const CLSID_VCAM: GUID = GUID::from_u128(0x5b7c2e6a_3f1d_4c8b_9a52_6d0e1f4b7a31);

/// The sizes the camera offers, the default first. 720p stays for apps and older PCs that ask for it.
const SIZES: [(u32, u32); 2] = [(1920, 1080), (1280, 720)];
const FPS: u32 = 30;
/// The largest frame the app may write into the shared memory.
const MAX_FRAME_BYTES: usize = 1920 * 1080 * 3 / 2;
const MAGIC: u32 = 0x4356_5743; // "CWVC"
const LOG_PATH: &str = "C:\\ProgramData\\KeyErrorFinn\\Crosswire\\vcam.log";

pub(crate) fn log(msg: &str) {
    // Best effort. Prefer the folder the install script prepared; otherwise the process' temp folder.
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let file = |p: &std::path::Path| std::fs::OpenOptions::new().create(true).append(true).open(p);
    let tmp = std::env::temp_dir().join("crosswire-vcam.log");
    if let Ok(mut f) = file(std::path::Path::new(LOG_PATH)).or_else(|_| file(&tmp)) {
        let _ = writeln!(f, "{secs} {msg}");
    }
}

// ---------------------------------------------------------------------------------------------
// Frame feed (shared memory)
// ---------------------------------------------------------------------------------------------
//
// The app writes the newest frame into a named section; every instance of this DLL (Frame Server may
// host the source in more than one process) reads it directly, so there is no connection to lose.
// Layout: u32 magic, u32 seq (odd while the writer is busy), u32 width, u32 height,
// u32 reader ticks (we bump it so the app can tell somebody is reading), pad to 32, NV12 frame of width x height.
// Versions up to 0.4 sized the section for one 1280x720 frame and only accepted that size; the app reads the section's
// size to tell which kind of DLL it is talking to.

const SHM_NAME: &str = "Global\\KeyErrorFinn.CrosswireVCam";

/// Section name: the Windows 11 source's (made by the Frame Server) or the Windows 10 filter's (in the session). Tests
/// override them (creating `Global\` objects needs a privilege that only services have).
fn shm_name(local: bool) -> windows::core::HSTRING {
    let (var, default) = if local {
        ("CROSSWIRE_DSHOW_SHM", dshow::LOCAL_SHM_NAME)
    } else {
        ("CROSSWIRE_VCAM_SHM", SHM_NAME)
    };
    windows::core::HSTRING::from(std::env::var(var).unwrap_or_else(|_| default.to_string()))
}
const SHM_HEADER: usize = 32;
const SHM_SIZE: usize = SHM_HEADER + MAX_FRAME_BYTES;

struct Shm {
    base: *mut u8,
    /// Bytes available for the frame (the section can be smaller than ours if an older DLL created it).
    capacity: usize,
}
unsafe impl Send for Shm {}
unsafe impl Sync for Shm {}

impl Shm {
    fn word(&self, i: usize) -> &AtomicU32 {
        unsafe { &*(self.base.add(i * 4) as *const AtomicU32) }
    }

    /// Create (or open, if another instance or the app already did) the section.
    fn open(local: bool) -> Option<Shm> {
        unsafe {
            // Creator (LocalService), SYSTEM and admins full control; any signed-in user may feed frames.
            // The low integrity label lets sandboxed apps write too.
            let mut psd = PSECURITY_DESCRIPTOR::default();
            let sddl = w!("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;LS)(A;;GRGW;;;AU)S:(ML;;NW;;;LW)");
            if let Err(e) = ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl, SDDL_REVISION_1, &mut psd, None)
            {
                log(&format!("sddl failed: {e}"));
                return None;
            }
            let sa = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: psd.0,
                bInheritHandle: BOOL(0),
            };
            // Open first: creating an existing section asks for full access, which only its creator's kind gets
            // (the Windows 10 section may have been made by the app, as a plain user).
            let name = shm_name(local);
            let open = || OpenFileMappingW((FILE_MAP_READ | FILE_MAP_WRITE).0, false, &name);
            let h = match open() {
                Ok(h) => h,
                Err(_) => match CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    Some(&sa),
                    PAGE_READWRITE,
                    0,
                    SHM_SIZE as u32,
                    &name,
                )
                .or_else(|_| open())
                {
                    Ok(h) => h,
                    Err(e) => {
                        log(&format!("CreateFileMappingW failed: {e}"));
                        return None;
                    }
                },
            };
            // Map the whole section, whatever its size.
            let view = MapViewOfFile(h, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, 0);
            if view.Value.is_null() {
                log("MapViewOfFile failed");
                return None;
            }
            let mut info = MEMORY_BASIC_INFORMATION::default();
            let size = if VirtualQuery(Some(view.Value), &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) == 0 {
                SHM_HEADER
            } else {
                info.RegionSize
            };
            log(&format!("shared memory ready ({size} bytes)"));
            Some(Shm {
                base: view.Value as *mut u8,
                capacity: size.saturating_sub(SHM_HEADER),
            })
        }
    }
}

/// One NV12 picture and its size.
type Frame = (u32, u32, Arc<Vec<u8>>);

struct FeedState {
    shm: Option<Shm>,
    tried: u32,
    last_seq: u32,
    changed: Option<Instant>,
    /// The newest frame as the app wrote it.
    latest: Option<Frame>,
    /// `latest` scaled to the size last asked for.
    scaled: Option<Frame>,
}

pub(crate) struct Feed {
    /// The Windows 10 filter's section (in the session) rather than the Windows 11 source's.
    local: bool,
    st: Mutex<FeedState>,
}

static FEED: OnceLock<Arc<Feed>> = OnceLock::new();
static FEED_LOCAL: OnceLock<Arc<Feed>> = OnceLock::new();

fn feed() -> Arc<Feed> {
    FEED.get_or_init(|| Feed::new(false)).clone()
}

/// The Windows 10 filter's feed.
pub(crate) fn feed_local() -> Arc<Feed> {
    FEED_LOCAL.get_or_init(|| Feed::new(true)).clone()
}

impl Feed {
    fn new(local: bool) -> Arc<Feed> {
        Arc::new(Feed {
            local,
            st: Mutex::new(FeedState {
                shm: None,
                tried: 0,
                last_seq: 0,
                changed: None,
                latest: None,
                scaled: None,
            }),
        })
    }

    /// The picture to show right now, `width` x `height`.
    pub(crate) fn current(&self, width: u32, height: u32) -> Arc<Vec<u8>> {
        let mut st = self.st.lock().unwrap();
        if st.shm.is_none() {
            // Retry about once a second: creating the section can fail early in the service's life.
            if st.tried.is_multiple_of(30) {
                st.shm = Shm::open(self.local);
            }
            st.tried = st.tried.wrapping_add(1);
        }
        if let Some(shm) = &st.shm {
            shm.word(4).fetch_add(1, Ordering::Relaxed);
            let s1 = shm.word(1).load(Ordering::Acquire);
            let (w, h) = (shm.word(2).load(Ordering::Relaxed), shm.word(3).load(Ordering::Relaxed));
            let ok =
                shm.word(0).load(Ordering::Relaxed) == MAGIC && s1.is_multiple_of(2) && plausible(w, h, shm.capacity);
            if ok && s1 != st.last_seq {
                let bytes = frame_bytes(w, h);
                let mut copy = vec![0u8; bytes];
                unsafe { std::ptr::copy_nonoverlapping(shm.base.add(SHM_HEADER), copy.as_mut_ptr(), bytes) };
                std::sync::atomic::fence(Ordering::Acquire);
                if shm.word(1).load(Ordering::Relaxed) == s1 {
                    st.last_seq = s1;
                    st.changed = Some(Instant::now());
                    st.latest = Some((w, h, Arc::new(copy)));
                    st.scaled = None;
                }
            }
        }
        let fresh = st.changed.is_some_and(|t| t.elapsed() < Duration::from_millis(1500));
        static WAS_FRESH: AtomicBool = AtomicBool::new(false);
        if WAS_FRESH.swap(fresh, Ordering::Relaxed) != fresh {
            log(if fresh {
                "serving fed frames"
            } else {
                "serving the no-signal picture"
            });
        }
        if fresh {
            if let Some((w, h, f)) = &st.latest {
                if (*w, *h) == (width, height) {
                    return f.clone();
                }
                // Scale once per new frame, not once per delivered sample.
                if let Some((sw, sh, s)) = &st.scaled {
                    if (*sw, *sh) == (width, height) {
                        return s.clone();
                    }
                }
                let mut out = Vec::new();
                scale_nv12_letterbox(f, *w, *h, width, height, &mut out);
                let out = Arc::new(out);
                st.scaled = Some((width, height, out.clone()));
                return out;
            }
        }
        no_signal(width, height)
    }
}

/// Is this a picture size the app could have written? The numbers come from shared memory, so they are not trusted: they
/// decide how much is copied out of it.
fn plausible(width: u32, height: u32, capacity: usize) -> bool {
    (2..=1920).contains(&width)
        && (2..=1080).contains(&height)
        && width.is_multiple_of(2)
        && height.is_multiple_of(2)
        && frame_bytes(width, height) <= capacity
}

fn frame_bytes(width: u32, height: u32) -> usize {
    width as usize * height as usize * 3 / 2
}

/// Dark grey picture shown while nobody feeds the camera.
fn no_signal(width: u32, height: u32) -> Arc<Vec<u8>> {
    static CACHE: Mutex<Vec<Frame>> = Mutex::new(Vec::new());
    let mut cache = CACHE.lock().unwrap();
    if let Some((_, _, f)) = cache.iter().find(|(w, h, _)| (*w, *h) == (width, height)) {
        return f.clone();
    }
    let mut v = vec![128u8; frame_bytes(width, height)];
    v[..(width * height) as usize].fill(40);
    let f = Arc::new(v);
    cache.push((width, height, f.clone()));
    f
}

/// Scale `src` (NV12, even dimensions) into a `dw`x`dh` NV12 frame, keeping the aspect ratio and filling the borders
/// with black. Nearest-neighbour: cheap, and fine for a webcam picture. Same as `crosswire_core::vcam`'s, which
/// versions up to 0.4 used before writing (this DLL can't depend on that crate).
pub fn scale_nv12_letterbox(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32, out: &mut Vec<u8>) {
    let (sw, sh, dw, dh) = (sw as usize, sh as usize, dw as usize, dh as usize);
    out.clear();
    out.resize(dw * dh * 3 / 2, 0);
    out[..dw * dh].fill(16);
    out[dw * dh..].fill(128);
    // Largest even-sized box with the source's aspect ratio that fits.
    let (mut tw, mut th) = if sw * dh >= sh * dw {
        (dw, sh * dw / sw)
    } else {
        (sw * dh / sh, dh)
    };
    tw &= !1;
    th &= !1;
    let (ox, oy) = (((dw - tw) / 2) & !1, ((dh - th) / 2) & !1);
    for y in 0..th {
        let sy = y * sh / th;
        let row = &mut out[(oy + y) * dw + ox..(oy + y) * dw + ox + tw];
        for (x, px) in row.iter_mut().enumerate() {
            *px = src[sy * sw + x * sw / tw];
        }
    }
    let (cb, sb) = (dw * dh, sw * sh);
    for y in 0..th / 2 {
        let sy = y * (sh / 2) / (th / 2);
        for x in 0..tw / 2 {
            let sx = x * (sw / 2) / (tw / 2);
            let (d, s) = (cb + (oy / 2 + y) * dw + (ox / 2 + x) * 2, sb + sy * sw + sx * 2);
            out[d] = src[s];
            out[d + 1] = src[s + 1];
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Media types / descriptors
// ---------------------------------------------------------------------------------------------

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

fn media_type(width: u32, height: u32) -> Result<IMFMediaType> {
    unsafe {
        let mt = MFCreateMediaType()?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        mt.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height))?;
        mt.SetUINT64(&MF_MT_FRAME_RATE, pack(FPS, 1))?;
        mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        mt.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        mt.SetUINT32(&MF_MT_DEFAULT_STRIDE, width)?;
        let bytes = frame_bytes(width, height) as u32;
        mt.SetUINT32(&MF_MT_SAMPLE_SIZE, bytes)?;
        mt.SetUINT32(&MF_MT_AVG_BITRATE, 8 * bytes * FPS)?;
        // The app delivers BT.709, limited-range video; say so, so apps don't have to guess (a wrong
        // guess shows up as a colour cast).
        mt.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        mt.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        mt.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        mt.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        Ok(mt)
    }
}

fn stream_attributes(a: &IMFAttributes) -> Result<()> {
    unsafe {
        a.SetGUID(&MF_DEVICESTREAM_STREAM_CATEGORY, &PINNAME_VIDEO_CAPTURE)?;
        a.SetUINT32(&MF_DEVICESTREAM_STREAM_ID, 0)?;
        a.SetUINT32(&MF_DEVICESTREAM_FRAMESERVER_SHARED, 1)?;
        a.SetUINT32(
            &MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES,
            MFFrameSourceTypes_Color.0 as u32,
        )?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// Stream
// ---------------------------------------------------------------------------------------------

/// COM interface pointers used from the worker thread. The Media Foundation objects involved
/// (event queues, request tokens) are free-threaded, so moving them between threads is fine.
struct SendWrap<T>(T);
unsafe impl<T> Send for SendWrap<T> {}
impl<T> SendWrap<T> {
    fn into_inner(self) -> T {
        self.0
    }
}

struct Pace {
    pending: VecDeque<Option<SendWrap<IUnknown>>>,
    running: bool,
    stop: bool,
}

struct StreamShared {
    m: Mutex<Pace>,
    cv: Condvar,
    /// Picture size the camera app picked (`pack(width, height)`), set on every Start.
    size: AtomicU64,
}

#[implement(IMFMediaStream2)]
struct Stream {
    source: Mutex<Option<IMFMediaSource>>,
    sd: IMFStreamDescriptor,
    queue: IMFMediaEventQueue,
    shared: Arc<StreamShared>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Stream {
    fn new(source: IMFMediaSource, sd: IMFStreamDescriptor) -> Result<Self> {
        let queue = unsafe { MFCreateEventQueue()? };
        let shared = Arc::new(StreamShared {
            m: Mutex::new(Pace {
                pending: VecDeque::new(),
                running: false,
                stop: false,
            }),
            cv: Condvar::new(),
            size: AtomicU64::new(pack(SIZES[0].0, SIZES[0].1)),
        });
        let (s2, q2) = (shared.clone(), SendWrap(queue.clone()));
        let worker = std::thread::Builder::new()
            .name("vcam-stream".into())
            .spawn(move || stream_worker(s2, q2.into_inner()))
            .map_err(|_| windows::core::Error::from(E_POINTER))?;
        Ok(Self {
            source: Mutex::new(Some(source)),
            sd,
            queue,
            shared,
            worker: Mutex::new(Some(worker)),
        })
    }

    fn set_size(&self, width: u32, height: u32) {
        self.shared.size.store(pack(width, height), Ordering::Relaxed);
    }

    fn set_running(&self, running: bool) {
        self.shared.m.lock().unwrap().running = running;
        self.shared.cv.notify_all();
    }

    fn shutdown(&self) {
        {
            let mut p = self.shared.m.lock().unwrap();
            p.stop = true;
            p.pending.clear();
        }
        self.shared.cv.notify_all();
        if let Some(h) = self.worker.lock().unwrap().take() {
            let _ = h.join();
        }
        unsafe {
            let _ = self.queue.Shutdown();
        }
        *self.source.lock().unwrap() = None;
    }
}

/// Answers `RequestSample` calls at the camera frame rate with the newest picture.
fn stream_worker(shared: Arc<StreamShared>, queue: IMFMediaEventQueue) {
    let period = Duration::from_micros(1_000_000 / FPS as u64);
    let feed = feed();
    let mut next = Instant::now();
    loop {
        let token = {
            let mut p = shared.m.lock().unwrap();
            loop {
                if p.stop {
                    return;
                }
                if p.running && !p.pending.is_empty() {
                    break;
                }
                p = shared.cv.wait(p).unwrap();
            }
            p.pending.pop_front().unwrap()
        };
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
            next += period;
        } else {
            // Behind schedule (first frame, or the consumer paused): don't try to catch up.
            next = now + period;
        }
        let size = shared.size.load(Ordering::Relaxed);
        let frame = feed.current((size >> 32) as u32, size as u32);
        if let Err(e) = unsafe { deliver(&queue, &frame, token.as_ref().map(|t| &t.0)) } {
            log(&format!("deliver failed: {e}"));
        }
    }
}

unsafe fn deliver(queue: &IMFMediaEventQueue, frame: &[u8], token: Option<&IUnknown>) -> Result<()> {
    let buf = MFCreateMemoryBuffer(frame.len() as u32)?;
    let (mut p, mut max, mut cur) = (std::ptr::null_mut::<u8>(), 0u32, 0u32);
    buf.Lock(&mut p, Some(&mut max), Some(&mut cur))?;
    std::ptr::copy_nonoverlapping(frame.as_ptr(), p, frame.len());
    buf.Unlock()?;
    buf.SetCurrentLength(frame.len() as u32)?;
    let sample = MFCreateSample()?;
    sample.AddBuffer(&buf)?;
    sample.SetSampleTime(MFGetSystemTime())?;
    sample.SetSampleDuration(10_000_000 / FPS as i64)?;
    if let Some(t) = token {
        sample.SetUnknown(&MFSampleExtension_Token, t)?;
    }
    let unk: IUnknown = sample.cast()?;
    queue.QueueEventParamUnk(MEMediaSample.0 as u32, &GUID::zeroed(), S_OK, &unk)
}

impl IMFMediaEventGenerator_Impl for Stream_Impl {
    fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
        unsafe { self.queue.GetEvent(flags.0) }
    }
    fn BeginGetEvent(&self, pcallback: Ref<IMFAsyncCallback>, punkstate: Ref<IUnknown>) -> Result<()> {
        unsafe { self.queue.BeginGetEvent(pcallback.as_ref(), punkstate.as_ref()) }
    }
    fn EndGetEvent(&self, presult: Ref<IMFAsyncResult>) -> Result<IMFMediaEvent> {
        unsafe { self.queue.EndGetEvent(presult.as_ref()) }
    }
    fn QueueEvent(
        &self,
        met: u32,
        guidextendedtype: *const GUID,
        hrstatus: HRESULT,
        pvvalue: *const PROPVARIANT,
    ) -> Result<()> {
        unsafe { self.queue.QueueEventParamVar(met, guidextendedtype, hrstatus, pvvalue) }
    }
}

impl IMFMediaStream_Impl for Stream_Impl {
    fn GetMediaSource(&self) -> Result<IMFMediaSource> {
        self.source.lock().unwrap().clone().ok_or_else(|| MF_E_SHUTDOWN.into())
    }
    fn GetStreamDescriptor(&self) -> Result<IMFStreamDescriptor> {
        Ok(self.sd.clone())
    }
    fn RequestSample(&self, ptoken: Ref<IUnknown>) -> Result<()> {
        static FIRST: AtomicBool = AtomicBool::new(true);
        if FIRST.swap(false, Ordering::Relaxed) {
            log("first RequestSample");
        }
        let mut p = self.shared.m.lock().unwrap();
        if p.stop {
            return Err(MF_E_SHUTDOWN.into());
        }
        if p.pending.len() < 16 {
            p.pending.push_back(ptoken.as_ref().cloned().map(SendWrap));
        }
        drop(p);
        self.shared.cv.notify_all();
        Ok(())
    }
}

impl IMFMediaStream2_Impl for Stream_Impl {
    fn SetStreamState(&self, value: MF_STREAM_STATE) -> Result<()> {
        self.set_running(value == MF_STREAM_STATE_RUNNING);
        Ok(())
    }
    fn GetStreamState(&self) -> Result<MF_STREAM_STATE> {
        Ok(if self.shared.m.lock().unwrap().running {
            MF_STREAM_STATE_RUNNING
        } else {
            MF_STREAM_STATE_STOPPED
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Source
// ---------------------------------------------------------------------------------------------

#[implement(IMFMediaSourceEx, IMFGetService, IKsControl, IMFSampleAllocatorControl)]
struct Source {
    queue: IMFMediaEventQueue,
    attrs: IMFAttributes,
    stream_attrs: IMFAttributes,
    sd: IMFStreamDescriptor,
    stream: Mutex<Option<ComObject<Stream>>>,
    started_once: AtomicBool,
    shut: AtomicBool,
}

impl Source {
    fn new() -> Result<Self> {
        unsafe {
            let queue = MFCreateEventQueue()?;

            let mut a = None;
            MFCreateAttributes(&mut a, 2)?;
            let attrs = a.unwrap();
            attrs.SetUINT32(
                &MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES,
                MFFrameSourceTypes_Color.0 as u32,
            )?;

            let types = SIZES
                .iter()
                .map(|&(w, h)| media_type(w, h).map(Some))
                .collect::<Result<Vec<_>>>()?;
            let sd = MFCreateStreamDescriptor(0, &types)?;
            sd.GetMediaTypeHandler()?
                .SetCurrentMediaType(types[0].as_ref().unwrap())?;
            stream_attributes(&sd.cast::<IMFAttributes>()?)?;

            let mut b = None;
            MFCreateAttributes(&mut b, 4)?;
            let stream_attrs = b.unwrap();
            stream_attributes(&stream_attrs)?;

            Ok(Self {
                queue,
                attrs,
                stream_attrs,
                sd,
                stream: Mutex::new(None),
                started_once: AtomicBool::new(false),
                shut: AtomicBool::new(false),
            })
        }
    }

    fn check(&self) -> Result<()> {
        if self.shut.load(Ordering::SeqCst) {
            Err(MF_E_SHUTDOWN.into())
        } else {
            Ok(())
        }
    }
}

impl IMFMediaEventGenerator_Impl for Source_Impl {
    fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
        self.check()?;
        unsafe { self.queue.GetEvent(flags.0) }
    }
    fn BeginGetEvent(&self, pcallback: Ref<IMFAsyncCallback>, punkstate: Ref<IUnknown>) -> Result<()> {
        self.check()?;
        unsafe { self.queue.BeginGetEvent(pcallback.as_ref(), punkstate.as_ref()) }
    }
    fn EndGetEvent(&self, presult: Ref<IMFAsyncResult>) -> Result<IMFMediaEvent> {
        self.check()?;
        unsafe { self.queue.EndGetEvent(presult.as_ref()) }
    }
    fn QueueEvent(
        &self,
        met: u32,
        guidextendedtype: *const GUID,
        hrstatus: HRESULT,
        pvvalue: *const PROPVARIANT,
    ) -> Result<()> {
        self.check()?;
        unsafe { self.queue.QueueEventParamVar(met, guidextendedtype, hrstatus, pvvalue) }
    }
}

impl IMFMediaSource_Impl for Source_Impl {
    fn GetCharacteristics(&self) -> Result<u32> {
        self.check()?;
        Ok(MFMEDIASOURCE_IS_LIVE.0 as u32)
    }
    fn CreatePresentationDescriptor(&self) -> Result<IMFPresentationDescriptor> {
        self.check()?;
        unsafe {
            let pd = MFCreatePresentationDescriptor(Some(&[Some(self.sd.clone())]))?;
            pd.SelectStream(0)?;
            Ok(pd)
        }
    }
    fn Start(
        &self,
        ppresentationdescriptor: Ref<IMFPresentationDescriptor>,
        _pguidtimeformat: *const GUID,
        _pvarstartposition: *const PROPVARIANT,
    ) -> Result<()> {
        self.check()?;
        let stream = self
            .stream
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| windows::core::Error::from(MF_E_SHUTDOWN))?;
        // The camera app picks one of our media types on the stream descriptor; Start brings its choice (this is how
        // Microsoft's VirtualCamera sample learns it, too).
        let (w, h) = chosen_size(ppresentationdescriptor.as_ref()).unwrap_or(SIZES[0]);
        log(&format!("source Start {w}x{h}"));
        stream.set_size(w, h);
        unsafe {
            let unk: IUnknown = stream.to_interface::<IMFMediaStream2>().cast()?;
            let first = !self.started_once.swap(true, Ordering::SeqCst);
            let ev = if first { MENewStream } else { MEUpdatedStream };
            self.queue
                .QueueEventParamUnk(ev.0 as u32, &GUID::zeroed(), S_OK, &unk)?;
            stream.set_running(true);
            self.queue
                .QueueEventParamVar(MESourceStarted.0 as u32, &GUID::zeroed(), S_OK, std::ptr::null())?;
            stream
                .queue
                .QueueEventParamVar(MEStreamStarted.0 as u32, &GUID::zeroed(), S_OK, std::ptr::null())?;
        }
        Ok(())
    }
    fn Stop(&self) -> Result<()> {
        self.check()?;
        log("source Stop");
        if let Some(stream) = self.stream.lock().unwrap().clone() {
            stream.set_running(false);
            unsafe {
                let _ =
                    stream
                        .queue
                        .QueueEventParamVar(MEStreamStopped.0 as u32, &GUID::zeroed(), S_OK, std::ptr::null());
            }
        }
        unsafe {
            self.queue
                .QueueEventParamVar(MESourceStopped.0 as u32, &GUID::zeroed(), S_OK, std::ptr::null())
        }
    }
    fn Pause(&self) -> Result<()> {
        Err(MF_E_INVALID_STATE_TRANSITION.into())
    }
    fn Shutdown(&self) -> Result<()> {
        log("source Shutdown");
        self.shut.store(true, Ordering::SeqCst);
        if let Some(stream) = self.stream.lock().unwrap().take() {
            stream.shutdown();
        }
        unsafe {
            let _ = self.queue.Shutdown();
        }
        Ok(())
    }
}

/// The frame size of the current media type of the first stream in `pd`, if it is one we offer.
fn chosen_size(pd: Option<&IMFPresentationDescriptor>) -> Option<(u32, u32)> {
    unsafe {
        let mut selected = BOOL(0);
        let mut sd = None;
        pd?.GetStreamDescriptorByIndex(0, &mut selected, &mut sd).ok()?;
        let packed = sd?
            .GetMediaTypeHandler()
            .ok()?
            .GetCurrentMediaType()
            .ok()?
            .GetUINT64(&MF_MT_FRAME_SIZE)
            .ok()?;
        let size = ((packed >> 32) as u32, packed as u32);
        SIZES.contains(&size).then_some(size)
    }
}

impl IMFMediaSourceEx_Impl for Source_Impl {
    fn GetSourceAttributes(&self) -> Result<IMFAttributes> {
        Ok(self.attrs.clone())
    }
    fn GetStreamAttributes(&self, _dwstreamidentifier: u32) -> Result<IMFAttributes> {
        Ok(self.stream_attrs.clone())
    }
    fn SetD3DManager(&self, _pmanager: Ref<IUnknown>) -> Result<()> {
        Ok(()) // software frames only
    }
}

impl IMFGetService_Impl for Source_Impl {
    fn GetService(&self, _guidservice: *const GUID, _riid: *const GUID, _ppvobject: *mut *mut c_void) -> Result<()> {
        Err(MF_E_UNSUPPORTED_SERVICE.into())
    }
}

impl IKsControl_Impl for Source_Impl {
    fn KsProperty(&self, _p: *const KSIDENTIFIER, _pl: u32, _d: *mut c_void, _dl: u32, _r: *mut u32) -> Result<()> {
        Err(HRESULT(0x8007_0492u32 as i32).into()) // ERROR_SET_NOT_FOUND: no camera controls
    }
    fn KsMethod(&self, _m: *const KSIDENTIFIER, _ml: u32, _d: *mut c_void, _dl: u32, _r: *mut u32) -> Result<()> {
        Err(HRESULT(0x8007_0492u32 as i32).into())
    }
    fn KsEvent(&self, _e: *const KSIDENTIFIER, _el: u32, _d: *mut c_void, _dl: u32, _r: *mut u32) -> Result<()> {
        Err(HRESULT(0x8007_0492u32 as i32).into())
    }
}

impl IMFSampleAllocatorControl_Impl for Source_Impl {
    fn SetDefaultAllocator(&self, _dwoutputstreamid: u32, _pallocator: Ref<IUnknown>) -> Result<()> {
        Ok(())
    }
    fn GetAllocatorUsage(
        &self,
        _dwoutputstreamid: u32,
        pdwinputstreamid: *mut u32,
        peusage: *mut MFSampleAllocatorUsage,
    ) -> Result<()> {
        unsafe {
            if pdwinputstreamid.is_null() || peusage.is_null() {
                return Err(E_POINTER.into());
            }
            *pdwinputstreamid = 0;
            *peusage = MFSampleAllocatorUsage_DoesNotAllocate;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// COM class factory and DLL exports
// ---------------------------------------------------------------------------------------------

/// Frame Server does not create the media source directly: for a software camera source the CLSID
/// must be an `IMFActivate` whose `ActivateObject` returns the source (this is what Microsoft's
/// VirtualCamera sample does too). Asking the class for `IMFMediaSource` gives `E_NOINTERFACE`.
#[implement(IMFActivate)]
struct Activator {
    /// `IMFActivate` derives from `IMFAttributes`; all of those calls go to this store.
    attrs: IMFAttributes,
    source: Mutex<Option<IMFMediaSource>>,
}

impl Activator {
    fn new() -> Result<Self> {
        unsafe {
            let mut a = None;
            MFCreateAttributes(&mut a, 4)?;
            Ok(Self {
                attrs: a.unwrap(),
                source: Mutex::new(None),
            })
        }
    }
}

impl IMFActivate_Impl for Activator_Impl {
    fn ActivateObject(&self, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        unsafe {
            if ppv.is_null() || riid.is_null() {
                return Err(E_POINTER.into());
            }
            *ppv = std::ptr::null_mut();
            log("ActivateObject");
            let mut slot = self.source.lock().unwrap();
            let src = match slot.as_ref() {
                Some(s) => s.clone(),
                None => {
                    let source = ComObject::new(Source::new()?);
                    let iface: IMFMediaSourceEx = source.to_interface();
                    let stream = ComObject::new(Stream::new(iface.cast::<IMFMediaSource>()?, source.sd.clone())?);
                    *source.stream.lock().unwrap() = Some(stream);
                    let s: IMFMediaSource = iface.cast()?;
                    *slot = Some(s.clone());
                    s
                }
            };
            src.query(riid, ppv).ok()
        }
    }
    fn ShutdownObject(&self) -> Result<()> {
        if let Some(s) = self.source.lock().unwrap().take() {
            unsafe {
                let _ = s.Shutdown();
            }
        }
        Ok(())
    }
    fn DetachObject(&self) -> Result<()> {
        self.source.lock().unwrap().take();
        Ok(())
    }
}

impl IMFAttributes_Impl for Activator_Impl {
    fn GetItem(&self, k: *const GUID, v: *mut PROPVARIANT) -> Result<()> {
        unsafe { self.attrs.GetItem(k, Some(v)) }
    }
    fn GetItemType(&self, k: *const GUID) -> Result<MF_ATTRIBUTE_TYPE> {
        unsafe { self.attrs.GetItemType(k) }
    }
    fn CompareItem(&self, k: *const GUID, v: *const PROPVARIANT) -> Result<BOOL> {
        unsafe { self.attrs.CompareItem(k, v) }
    }
    fn Compare(&self, theirs: Ref<IMFAttributes>, t: MF_ATTRIBUTES_MATCH_TYPE) -> Result<BOOL> {
        unsafe { self.attrs.Compare(theirs.as_ref(), t) }
    }
    fn GetUINT32(&self, k: *const GUID) -> Result<u32> {
        unsafe { self.attrs.GetUINT32(k) }
    }
    fn GetUINT64(&self, k: *const GUID) -> Result<u64> {
        unsafe { self.attrs.GetUINT64(k) }
    }
    fn GetDouble(&self, k: *const GUID) -> Result<f64> {
        unsafe { self.attrs.GetDouble(k) }
    }
    fn GetGUID(&self, k: *const GUID) -> Result<GUID> {
        unsafe { self.attrs.GetGUID(k) }
    }
    fn GetStringLength(&self, k: *const GUID) -> Result<u32> {
        unsafe { self.attrs.GetStringLength(k) }
    }
    fn GetString(&self, k: *const GUID, buf: PWSTR, cch: u32, len: *mut u32) -> Result<()> {
        unsafe {
            let s = if buf.is_null() {
                &mut [][..]
            } else {
                std::slice::from_raw_parts_mut(buf.0, cch as usize)
            };
            self.attrs.GetString(k, s, if len.is_null() { None } else { Some(len) })
        }
    }
    fn GetAllocatedString(&self, k: *const GUID, out: *mut PWSTR, len: *mut u32) -> Result<()> {
        unsafe { self.attrs.GetAllocatedString(k, out, len) }
    }
    fn GetBlobSize(&self, k: *const GUID) -> Result<u32> {
        unsafe { self.attrs.GetBlobSize(k) }
    }
    fn GetBlob(&self, k: *const GUID, buf: *mut u8, cb: u32, size: *mut u32) -> Result<()> {
        unsafe {
            let s = if buf.is_null() {
                &mut [][..]
            } else {
                std::slice::from_raw_parts_mut(buf, cb as usize)
            };
            self.attrs.GetBlob(k, s, if size.is_null() { None } else { Some(size) })
        }
    }
    fn GetAllocatedBlob(&self, k: *const GUID, buf: *mut *mut u8, size: *mut u32) -> Result<()> {
        unsafe { self.attrs.GetAllocatedBlob(k, buf, size) }
    }
    fn GetUnknown(&self, k: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        unsafe { (Interface::vtable(&self.attrs).GetUnknown)(Interface::as_raw(&self.attrs), k, riid, ppv).ok() }
    }
    fn SetItem(&self, k: *const GUID, v: *const PROPVARIANT) -> Result<()> {
        unsafe { self.attrs.SetItem(k, v) }
    }
    fn DeleteItem(&self, k: *const GUID) -> Result<()> {
        unsafe { self.attrs.DeleteItem(k) }
    }
    fn DeleteAllItems(&self) -> Result<()> {
        unsafe { self.attrs.DeleteAllItems() }
    }
    fn SetUINT32(&self, k: *const GUID, v: u32) -> Result<()> {
        unsafe { self.attrs.SetUINT32(k, v) }
    }
    fn SetUINT64(&self, k: *const GUID, v: u64) -> Result<()> {
        unsafe { self.attrs.SetUINT64(k, v) }
    }
    fn SetDouble(&self, k: *const GUID, v: f64) -> Result<()> {
        unsafe { self.attrs.SetDouble(k, v) }
    }
    fn SetGUID(&self, k: *const GUID, v: *const GUID) -> Result<()> {
        unsafe { self.attrs.SetGUID(k, v) }
    }
    fn SetString(&self, k: *const GUID, v: &PCWSTR) -> Result<()> {
        unsafe { self.attrs.SetString(k, *v) }
    }
    fn SetBlob(&self, k: *const GUID, buf: *const u8, cb: u32) -> Result<()> {
        unsafe {
            let s = if buf.is_null() {
                &[][..]
            } else {
                std::slice::from_raw_parts(buf, cb as usize)
            };
            self.attrs.SetBlob(k, s)
        }
    }
    fn SetUnknown(&self, k: *const GUID, u: Ref<IUnknown>) -> Result<()> {
        unsafe { self.attrs.SetUnknown(k, u.as_ref()) }
    }
    fn LockStore(&self) -> Result<()> {
        unsafe { self.attrs.LockStore() }
    }
    fn UnlockStore(&self) -> Result<()> {
        unsafe { self.attrs.UnlockStore() }
    }
    fn GetCount(&self) -> Result<u32> {
        unsafe { self.attrs.GetCount() }
    }
    fn GetItemByIndex(&self, i: u32, k: *mut GUID, v: *mut PROPVARIANT) -> Result<()> {
        unsafe { self.attrs.GetItemByIndex(i, k, Some(v)) }
    }
    fn CopyAllItems(&self, dest: Ref<IMFAttributes>) -> Result<()> {
        unsafe {
            match dest.as_ref() {
                Some(d) => self.attrs.CopyAllItems(d),
                None => Err(E_POINTER.into()),
            }
        }
    }
}

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, punkouter: Ref<IUnknown>, riid: *const GUID, ppvobject: *mut *mut c_void) -> Result<()> {
        unsafe {
            if ppvobject.is_null() || riid.is_null() {
                return Err(E_POINTER.into());
            }
            *ppvobject = std::ptr::null_mut();
            if punkouter.is_some() {
                return Err(CLASS_E_NOAGGREGATION.into());
            }
            log(&format!("CreateInstance riid={:?}", *riid));
            // MF is needed for event queues, samples, ...
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
            let activator = ComObject::new(Activator::new()?);
            let unk: IUnknown = activator.to_interface();
            let hr = unk.query(riid, ppvobject);
            if hr.is_err() {
                log(&format!("CreateInstance: unsupported interface {:?}", *riid));
            }
            hr.ok()
        }
    }
    fn LockServer(&self, _flock: BOOL) -> Result<()> {
        Ok(())
    }
}

/// Class factory of the Windows 10 DirectShow filter.
#[implement(IClassFactory)]
struct DshowFactory;

impl IClassFactory_Impl for DshowFactory_Impl {
    fn CreateInstance(&self, punkouter: Ref<IUnknown>, riid: *const GUID, ppvobject: *mut *mut c_void) -> Result<()> {
        unsafe {
            if ppvobject.is_null() || riid.is_null() {
                return Err(E_POINTER.into());
            }
            *ppvobject = std::ptr::null_mut();
            if punkouter.is_some() {
                return Err(CLASS_E_NOAGGREGATION.into());
            }
            dshow::Filter::create()?.query(riid, ppvobject).ok()
        }
    }
    fn LockServer(&self, _flock: BOOL) -> Result<()> {
        Ok(())
    }
}

/// COM entry point: hands out the class factory for [`CLSID_VCAM`] (Windows 11) or [`dshow::CLSID_DSHOW`] (Windows 10).
///
/// # Safety
///
/// Called by COM with valid pointers: `rclsid` and `riid` point to GUIDs, and `ppv` points to writable storage for
/// the returned interface pointer. Null pointers are rejected with `E_POINTER`.
#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if rclsid.is_null() || riid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    let f: IClassFactory = if *rclsid == CLSID_VCAM {
        Factory.into()
    } else if *rclsid == dshow::CLSID_DSHOW {
        DshowFactory.into()
    } else {
        return CLASS_E_CLASSNOTAVAILABLE;
    };
    let hr = f.query(riid, ppv);
    if hr.is_err() {
        *ppv = std::ptr::null_mut();
        return if hr == E_NOINTERFACE { E_NOINTERFACE } else { hr };
    }
    S_OK
}

#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE // stay loaded for the life of the process
}

/// The full path of this DLL.
fn own_path() -> Option<String> {
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::{
        GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
        GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    };
    let mut module = HMODULE::default();
    let mut buf = [0u16; 1024];
    // SAFETY: the address is a function in this DLL; the buffer and its length match.
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(own_path as *const u16),
            &mut module,
        )
        .ok()?;
        let n = GetModuleFileNameW(Some(module), &mut buf) as usize;
        (n > 0 && n < buf.len()).then(|| String::from_utf16_lossy(&buf[..n]))
    }
}

/// `regsvr32 crosswire_vcam.dll`: registers the Windows 10 DirectShow filter (the Windows 11 source is registered by
/// the installer's registry entries, and needs no filter registration).
#[no_mangle]
pub extern "system" fn DllRegisterServer() -> HRESULT {
    let Some(path) = own_path() else {
        return windows::Win32::Foundation::E_FAIL;
    };
    match dshow::register(&path) {
        Ok(()) => S_OK,
        Err(e) => {
            log(&format!("dshow: registration failed: {e}"));
            e.code()
        }
    }
}

/// `regsvr32 /u crosswire_vcam.dll`.
#[no_mangle]
pub extern "system" fn DllUnregisterServer() -> HRESULT {
    match dshow::unregister() {
        Ok(()) => S_OK,
        Err(e) => e.code(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_sizes_from_shared_memory_are_checked() {
        let full = frame_bytes(1920, 1080);
        assert!(plausible(1920, 1080, full));
        assert!(plausible(1280, 720, full));
        assert!(!plausible(1920, 1080, full - 1), "larger than the section");
        assert!(!plausible(0, 720, full));
        assert!(!plausible(1279, 720, full));
        // The size in bytes would wrap around to something small.
        assert!(!plausible(u32::MAX - 1, u32::MAX - 1, full));
        assert!(!plausible(1 << 31, 1 << 31, full));
    }
}
