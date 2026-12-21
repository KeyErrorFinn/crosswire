//! "Crosswire Camera" for Windows 10: a DirectShow video capture source filter.
//!
//! Windows 10 has no `MFCreateVirtualCamera`, but apps there (Zoom, Teams, Chrome, OBS...) also list DirectShow
//! filters registered in the video input device category. This filter lives in the camera app's own process and reads
//! the pictures the Crosswire app writes into a section in the session's namespace ([`LOCAL_SHM_NAME`]; same layout as
//! the Windows 11 source's, see "Frame feed" in the crate root).
//!
//! It is registered with `regsvr32 crosswire_vcam.dll` (the installer does that only on Windows 10), which runs
//! [`register`]: the COM class plus `IFilterMapper2::RegisterFilter` in `CLSID_VideoInputDeviceCategory` ([V] the
//! documented way to add a filter to that category; the category's registry data is not written by hand).
//!
//! One output pin offers YUY2 and NV12 at 1920x1080 and 1280x720, 30 fps, and answers `IAMStreamConfig` (formats) and
//! `IKsPropertySet` (pin category: capture), which capture apps ask for.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{implement, IUnknownImpl, Interface, Ref, Result, BOOL, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{E_FAIL, E_NOTIMPL, E_POINTER, E_UNEXPECTED, S_FALSE, S_OK};
use windows::Win32::Graphics::Gdi::BITMAPINFOHEADER;
use windows::Win32::Media::DirectShow::*;
use windows::Win32::Media::IReferenceClock;
use windows::Win32::Media::KernelStreaming::{IKsPropertySet, IKsPropertySet_Impl};
use windows::Win32::Media::MediaFoundation::{
    AMPROPSETID_Pin, CLSID_FilterMapper2, CLSID_MemoryAllocator, CLSID_VideoInputDeviceCategory, FORMAT_VideoInfo,
    MEDIATYPE_Video, AM_MEDIA_TYPE, MEDIASUBTYPE_NV12, MEDIASUBTYPE_YUY2, PIN_CATEGORY_CAPTURE, VIDEOINFOHEADER,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemAlloc, CoTaskMemFree, IPersist_Impl, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED,
};

use crate::{log, Feed};

/// CLSID of the DirectShow filter (generated for Crosswire; distinct from the Windows 11 source's).
pub const CLSID_DSHOW: GUID = GUID::from_u128(0xfc44a3e8_216a_45a8_aeaa_34a91d598a82);
/// Section the Crosswire app writes into for this filter: the signed-in session's namespace, which both the app and
/// the camera apps can create or open without special rights.
pub const LOCAL_SHM_NAME: &str = "Local\\KeyErrorFinn.CrosswireCam";
const FRIENDLY_NAME: &str = "Crosswire Camera";
const PIN_NAME: &str = "Capture";
/// 100 ns units per frame at 30 fps.
const FRAME_TIME: i64 = 10_000_000 / 30;
/// `VFW_E_NO_CLOCK`.
const VFW_E_NO_CLOCK: HRESULT = HRESULT(0x8004_0213_u32 as i32);

#[derive(Clone, Copy, Debug, PartialEq)]
struct Format {
    width: u32,
    height: u32,
    yuy2: bool,
}

/// What the pin offers, the default first.
const FORMATS: [Format; 4] = [
    Format {
        width: 1920,
        height: 1080,
        yuy2: true,
    },
    Format {
        width: 1280,
        height: 720,
        yuy2: true,
    },
    Format {
        width: 1920,
        height: 1080,
        yuy2: false,
    },
    Format {
        width: 1280,
        height: 720,
        yuy2: false,
    },
];

impl Format {
    fn subtype(&self) -> GUID {
        if self.yuy2 {
            MEDIASUBTYPE_YUY2
        } else {
            MEDIASUBTYPE_NV12
        }
    }
    fn fourcc(&self) -> u32 {
        // The FOURCC is the first field of the subtype GUID (both are FOURCC-based video subtypes).
        self.subtype().data1
    }
    fn bits(&self) -> u16 {
        if self.yuy2 {
            16
        } else {
            12
        }
    }
    fn image_bytes(&self) -> usize {
        self.width as usize * self.height as usize * self.bits() as usize / 8
    }

    fn header(&self) -> VIDEOINFOHEADER {
        VIDEOINFOHEADER {
            dwBitRate: (self.image_bytes() as u64 * 8 * 30).min(u32::MAX as u64) as u32,
            AvgTimePerFrame: FRAME_TIME,
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: self.width as i32,
                biHeight: self.height as i32,
                biPlanes: 1,
                biBitCount: self.bits(),
                biCompression: self.fourcc(),
                biSizeImage: self.image_bytes() as u32,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// Fill `mt` (its format block allocated with `CoTaskMemAlloc`, as callers free it).
    unsafe fn write_media_type(&self, mt: *mut AM_MEDIA_TYPE) -> Result<()> {
        let vih = CoTaskMemAlloc(std::mem::size_of::<VIDEOINFOHEADER>()) as *mut VIDEOINFOHEADER;
        if vih.is_null() {
            return Err(E_POINTER.into());
        }
        vih.write(self.header());
        mt.write(AM_MEDIA_TYPE {
            majortype: MEDIATYPE_Video,
            subtype: self.subtype(),
            bFixedSizeSamples: BOOL(1),
            bTemporalCompression: BOOL(0),
            lSampleSize: self.image_bytes() as u32,
            formattype: FORMAT_VideoInfo,
            pUnk: std::mem::ManuallyDrop::new(None),
            cbFormat: std::mem::size_of::<VIDEOINFOHEADER>() as u32,
            pbFormat: vih as *mut u8,
        });
        Ok(())
    }

    /// A media type allocated as a whole with `CoTaskMemAlloc` (for enumerators and `IAMStreamConfig`).
    unsafe fn new_media_type(&self) -> Result<*mut AM_MEDIA_TYPE> {
        let mt = CoTaskMemAlloc(std::mem::size_of::<AM_MEDIA_TYPE>()) as *mut AM_MEDIA_TYPE;
        if mt.is_null() {
            return Err(E_POINTER.into());
        }
        if let Err(e) = self.write_media_type(mt) {
            CoTaskMemFree(Some(mt as *const c_void));
            return Err(e);
        }
        Ok(mt)
    }

    /// Which of our formats `mt` describes, if any. Wildcard fields (a missing subtype or format) are not accepted:
    /// callers pass fully specified types here.
    unsafe fn from_media_type(mt: *const AM_MEDIA_TYPE) -> Option<Format> {
        let mt = mt.as_ref()?;
        if mt.majortype != MEDIATYPE_Video
            || mt.formattype != FORMAT_VideoInfo
            || (mt.cbFormat as usize) < std::mem::size_of::<VIDEOINFOHEADER>()
            || mt.pbFormat.is_null()
        {
            return None;
        }
        let vih = std::ptr::read_unaligned(mt.pbFormat as *const VIDEOINFOHEADER);
        let (w, h) = (vih.bmiHeader.biWidth as u32, vih.bmiHeader.biHeight.unsigned_abs());
        FORMATS
            .iter()
            .copied()
            .find(|f| f.width == w && f.height == h && f.subtype() == mt.subtype)
    }
}

/// Free what a media type points to (not the struct itself).
unsafe fn free_media_type_contents(mt: &mut AM_MEDIA_TYPE) {
    if !mt.pbFormat.is_null() {
        CoTaskMemFree(Some(mt.pbFormat as *const c_void));
        mt.pbFormat = std::ptr::null_mut();
    }
    mt.cbFormat = 0;
    std::mem::ManuallyDrop::drop(&mut mt.pUnk);
}

/// A string allocated with `CoTaskMemAlloc` (for `QueryId`, `QueryVendorInfo`).
unsafe fn co_string(s: &str) -> Result<PWSTR> {
    let w: Vec<u16> = s.encode_utf16().chain([0]).collect();
    let p = CoTaskMemAlloc(w.len() * 2) as *mut u16;
    if p.is_null() {
        return Err(E_POINTER.into());
    }
    std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
    Ok(PWSTR(p))
}

fn name_array(s: &[u16]) -> [u16; 128] {
    let mut a = [0u16; 128];
    for (d, c) in a.iter_mut().zip(s.iter().take(127)) {
        *d = *c;
    }
    a
}

/// Convert an NV12 frame to YUY2 (same size).
fn nv12_to_yuy2(src: &[u8], width: usize, height: usize, out: &mut [u8]) {
    let uv = &src[width * height..];
    for y in 0..height {
        let row = &src[y * width..(y + 1) * width];
        let uv_row = &uv[(y / 2) * width..(y / 2) * width + width];
        let dst = &mut out[y * width * 2..(y + 1) * width * 2];
        for x in (0..width).step_by(2) {
            let d = &mut dst[x * 2..x * 2 + 4];
            d[0] = row[x];
            d[1] = uv_row[x];
            d[2] = row[x + 1];
            d[3] = uv_row[x + 1];
        }
    }
}

// ---------------------------------------------------------------------------------------------
// State shared by the filter, its pin and the streaming thread
// ---------------------------------------------------------------------------------------------

struct Conn {
    peer: IPin,
    input: IMemInputPin,
    alloc: IMemAllocator,
    format: Format,
}

struct State {
    run: FILTER_STATE,
    /// Stream time zero, from `Run`.
    start: i64,
    clock: Option<IReferenceClock>,
    /// The graph we belong to (not counted: the graph owns us, not the other way round).
    graph: usize,
    name: Vec<u16>,
    conn: Option<Conn>,
    /// Format chosen with `IAMStreamConfig::SetFormat`, offered first.
    preferred: Option<Format>,
    worker: Option<std::thread::JoinHandle<()>>,
}

struct Shared {
    st: Mutex<State>,
    stop: AtomicBool,
    /// Pictures handed to the connected pin so far (for the log and tests).
    delivered: AtomicU64,
    /// The filter's `IBaseFilter` (not counted), cleared when the filter goes away.
    filter: AtomicPtr<c_void>,
}

// SAFETY: DirectShow's allocator, input pin and clock interfaces are free-threaded (the streaming thread of every
// DirectShow source calls them), and every access goes through the mutex.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            st: Mutex::new(State {
                run: State_Stopped,
                start: 0,
                clock: None,
                graph: 0,
                name: Vec::new(),
                conn: None,
                preferred: None,
                worker: None,
            }),
            stop: AtomicBool::new(false),
            delivered: AtomicU64::new(0),
            filter: AtomicPtr::new(std::ptr::null_mut()),
        })
    }

    /// Stopped -> paused: commit the allocator and start streaming.
    fn activate(self: &Arc<Self>, st: &mut State) -> Result<()> {
        let Some(conn) = st.conn.as_ref() else { return Ok(()) };
        unsafe { conn.alloc.Commit()? };
        self.stop.store(false, Ordering::SeqCst);
        let me = self.clone();
        st.worker = std::thread::Builder::new()
            .name("crosswire-dshow".into())
            .spawn(move || me.stream())
            .ok();
        Ok(())
    }

    /// Back to stopped: release a thread waiting for a buffer, then wait for it.
    fn deactivate(&self) {
        let worker = {
            let mut st = self.st.lock().unwrap();
            self.stop.store(true, Ordering::SeqCst);
            if let Some(c) = st.conn.as_ref() {
                unsafe {
                    let _ = c.alloc.Decommit();
                }
            }
            st.worker.take()
        };
        if let Some(w) = worker {
            let _ = w.join();
        }
    }

    /// The streaming thread: one picture every 1/30 s while paused or running.
    fn stream(self: Arc<Self>) {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let feed = crate::feed_local();
        let mut next = Instant::now();
        let mut nv12 = Vec::new();
        let mut frames = 0i64;
        log("dshow: streaming");
        while !self.stop.load(Ordering::SeqCst) {
            let now = Instant::now();
            if next > now {
                std::thread::sleep(next - now);
            }
            next = next.max(now) + Duration::from_micros(1_000_000 / 30);
            let (alloc, input, format, times) = {
                let st = self.st.lock().unwrap();
                let Some(c) = st.conn.as_ref() else { break };
                let times = match (&st.clock, st.run == State_Running) {
                    (Some(clock), true) => unsafe { clock.GetTime().ok() }.map(|t| t - st.start),
                    _ => None,
                };
                (c.alloc.clone(), c.input.clone(), c.format, times)
            };
            let mut sample: Option<IMediaSample> = None;
            // Blocks until a buffer is free; fails once the allocator is decommitted (stopping).
            if unsafe { alloc.GetBuffer(&mut sample, None, None, 0) }.is_err() {
                continue;
            }
            let Some(sample) = sample else { continue };
            let frame = Feed::current(&feed, format.width, format.height);
            unsafe {
                let size = sample.GetSize().max(0) as usize;
                let Ok(p) = sample.GetPointer() else { continue };
                let need = format.image_bytes();
                if size < need || p.is_null() {
                    continue;
                }
                let out = std::slice::from_raw_parts_mut(p, need);
                if format.yuy2 {
                    nv12_to_yuy2(&frame, format.width as usize, format.height as usize, out);
                } else {
                    nv12.clear();
                    nv12.extend_from_slice(&frame[..need]);
                    out.copy_from_slice(&nv12);
                }
                let _ = sample.SetActualDataLength(need as i32);
                let _ = sample.SetSyncPoint(true);
                let _ = sample.SetDiscontinuity(frames == 0);
                match times {
                    Some(t) => {
                        let end = t + FRAME_TIME;
                        let _ = sample.SetTime(Some(&t), Some(&end));
                    }
                    None => {
                        let _ = sample.SetTime(None, None);
                    }
                }
                frames += 1;
                self.delivered.fetch_add(1, Ordering::Relaxed);
                if input.Receive(&sample).is_err() && self.stop.load(Ordering::SeqCst) {
                    break;
                }
            }
        }
        log(&format!("dshow: stopped streaming after {frames} pictures"));
    }
}

// ---------------------------------------------------------------------------------------------
// The filter
// ---------------------------------------------------------------------------------------------

#[implement(IBaseFilter)]
pub struct Filter {
    shared: Arc<Shared>,
    pin: IPin,
}

impl Filter {
    /// A new filter with its output pin, as an `IUnknown`.
    pub fn create() -> Result<windows::core::IUnknown> {
        let shared = Shared::new();
        let pin: IPin = OutPin { shared: shared.clone() }.into();
        let filter: IBaseFilter = Filter {
            shared: shared.clone(),
            pin,
        }
        .into();
        shared.filter.store(filter.as_raw(), Ordering::SeqCst);
        log("dshow: filter created");
        filter.cast()
    }
}

impl Drop for Filter {
    fn drop(&mut self) {
        self.shared.filter.store(std::ptr::null_mut(), Ordering::SeqCst);
        self.shared.deactivate();
        // Let go of the downstream pin and allocator.
        self.shared.st.lock().unwrap().conn = None;
    }
}

impl IPersist_Impl for Filter_Impl {
    fn GetClassID(&self) -> Result<GUID> {
        Ok(CLSID_DSHOW)
    }
}

impl IMediaFilter_Impl for Filter_Impl {
    fn Stop(&self) -> Result<()> {
        self.shared.deactivate();
        self.shared.st.lock().unwrap().run = State_Stopped;
        Ok(())
    }
    fn Pause(&self) -> Result<()> {
        let mut st = self.shared.st.lock().unwrap();
        if st.run == State_Stopped {
            self.shared.activate(&mut st)?;
        }
        st.run = State_Paused;
        Ok(())
    }
    fn Run(&self, tstart: i64) -> Result<()> {
        let mut st = self.shared.st.lock().unwrap();
        if st.run == State_Stopped {
            self.shared.activate(&mut st)?;
        }
        st.start = tstart;
        st.run = State_Running;
        Ok(())
    }
    fn GetState(&self, _timeout: u32) -> Result<FILTER_STATE> {
        Ok(self.shared.st.lock().unwrap().run)
    }
    fn SetSyncSource(&self, pclock: Ref<IReferenceClock>) -> Result<()> {
        self.shared.st.lock().unwrap().clock = pclock.as_ref().cloned();
        Ok(())
    }
    fn GetSyncSource(&self) -> Result<IReferenceClock> {
        self.shared
            .st
            .lock()
            .unwrap()
            .clock
            .clone()
            .ok_or_else(|| VFW_E_NO_CLOCK.into())
    }
}

impl IBaseFilter_Impl for Filter_Impl {
    fn EnumPins(&self) -> Result<IEnumPins> {
        Ok(PinEnum {
            pin: self.pin.clone(),
            pos: Mutex::new(0),
        }
        .into())
    }
    fn FindPin(&self, id: &PCWSTR) -> Result<IPin> {
        let wanted = unsafe { id.to_string() }.unwrap_or_default();
        if wanted == PIN_NAME {
            Ok(self.pin.clone())
        } else {
            Err(VFW_E_NOT_FOUND.into())
        }
    }
    // A COM method: DirectShow hands in the pointer (checked for null above the write).
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn QueryFilterInfo(&self, pinfo: *mut FILTER_INFO) -> Result<()> {
        if pinfo.is_null() {
            return Err(E_POINTER.into());
        }
        let st = self.shared.st.lock().unwrap();
        // The graph pointer is handed out counted, as the interface asks.
        let graph = if st.graph == 0 {
            None
        } else {
            unsafe { IFilterGraph::from_raw_borrowed(&(st.graph as *mut c_void)) }.cloned()
        };
        unsafe {
            pinfo.write(FILTER_INFO {
                achName: name_array(&st.name),
                pGraph: std::mem::ManuallyDrop::new(graph),
            });
        }
        Ok(())
    }
    fn JoinFilterGraph(&self, pgraph: Ref<IFilterGraph>, pname: &PCWSTR) -> Result<()> {
        let mut st = self.shared.st.lock().unwrap();
        st.graph = pgraph.as_ref().map(|g| g.as_raw() as usize).unwrap_or(0);
        st.name = if pname.is_null() {
            Vec::new()
        } else {
            unsafe { pname.as_wide() }.to_vec()
        };
        Ok(())
    }
    fn QueryVendorInfo(&self) -> Result<PWSTR> {
        unsafe { co_string("Crosswire") }
    }
}

// ---------------------------------------------------------------------------------------------
// The output pin
// ---------------------------------------------------------------------------------------------

#[implement(IPin, IAMStreamConfig, IKsPropertySet)]
struct OutPin {
    shared: Arc<Shared>,
}

impl OutPin_Impl {
    /// The formats to try or list, the one chosen with `SetFormat` first.
    fn formats(&self) -> Vec<Format> {
        let preferred = self.shared.st.lock().unwrap().preferred;
        let mut v: Vec<Format> = preferred.into_iter().collect();
        v.extend(FORMATS.iter().copied().filter(|f| Some(*f) != preferred));
        v
    }

    /// Agree on buffers with the downstream input pin.
    fn negotiate_allocator(&self, peer: &IPin, format: Format) -> Result<(IMemInputPin, IMemAllocator)> {
        let input: IMemInputPin = peer.cast()?;
        unsafe {
            let alloc = match input.GetAllocator() {
                Ok(a) => a,
                Err(_) => CoCreateInstance(&CLSID_MemoryAllocator, None, CLSCTX_INPROC_SERVER)?,
            };
            let mut want = input.GetAllocatorRequirements().unwrap_or_default();
            want.cBuffers = want.cBuffers.max(3);
            want.cbBuffer = want.cbBuffer.max(format.image_bytes() as i32);
            want.cbAlign = want.cbAlign.max(1);
            let got = alloc.SetProperties(&want)?;
            if got.cbBuffer < format.image_bytes() as i32 {
                return Err(E_FAIL.into());
            }
            input.NotifyAllocator(&alloc, false)?;
            Ok((input, alloc))
        }
    }
}

impl IPin_Impl for OutPin_Impl {
    fn Connect(&self, preceivepin: Ref<IPin>, pmt: *const AM_MEDIA_TYPE) -> Result<()> {
        let peer = preceivepin
            .as_ref()
            .ok_or(windows::core::Error::from(E_POINTER))?
            .clone();
        {
            let st = self.shared.st.lock().unwrap();
            if st.conn.is_some() {
                return Err(VFW_E_ALREADY_CONNECTED.into());
            }
            if st.run != State_Stopped {
                return Err(VFW_E_NOT_STOPPED.into());
            }
        }
        // A fully specified type from the caller is the only one tried; otherwise ours, in order.
        let candidates = match unsafe { Format::from_media_type(pmt) } {
            Some(f) => vec![f],
            None if !pmt.is_null()
                && unsafe { (*pmt).majortype } != GUID::zeroed()
                && unsafe { (*pmt).majortype } != MEDIATYPE_Video =>
            {
                return Err(VFW_E_TYPE_NOT_ACCEPTED.into());
            }
            None => self.formats(),
        };
        let me: IPin = self.to_object().to_interface();
        for f in candidates {
            let mut mt = AM_MEDIA_TYPE::default();
            unsafe { f.write_media_type(&mut mt)? };
            let accepted = unsafe { peer.ReceiveConnection(&me, &mt) }.is_ok();
            unsafe { free_media_type_contents(&mut mt) };
            if !accepted {
                continue;
            }
            match self.negotiate_allocator(&peer, f) {
                Ok((input, alloc)) => {
                    self.shared.st.lock().unwrap().conn = Some(Conn {
                        peer,
                        input,
                        alloc,
                        format: f,
                    });
                    log(&format!(
                        "dshow: connected at {}x{} {}",
                        f.width,
                        f.height,
                        if f.yuy2 { "YUY2" } else { "NV12" }
                    ));
                    return Ok(());
                }
                Err(e) => {
                    log(&format!("dshow: no buffers agreed ({e})"));
                    unsafe {
                        let _ = peer.Disconnect();
                    }
                }
            }
        }
        Err(VFW_E_NO_ACCEPTABLE_TYPES.into())
    }
    fn ReceiveConnection(&self, _pconnector: Ref<IPin>, _pmt: *const AM_MEDIA_TYPE) -> Result<()> {
        Err(E_UNEXPECTED.into()) // an output pin
    }
    fn Disconnect(&self) -> Result<()> {
        let mut st = self.shared.st.lock().unwrap();
        if st.run != State_Stopped {
            return Err(VFW_E_NOT_STOPPED.into());
        }
        if let Some(c) = st.conn.take() {
            unsafe {
                let _ = c.alloc.Decommit();
            }
            Ok(())
        } else {
            Err(S_FALSE.into())
        }
    }
    fn ConnectedTo(&self) -> Result<IPin> {
        let st = self.shared.st.lock().unwrap();
        st.conn
            .as_ref()
            .map(|c| c.peer.clone())
            .ok_or_else(|| VFW_E_NOT_CONNECTED.into())
    }
    fn ConnectionMediaType(&self, pmt: *mut AM_MEDIA_TYPE) -> Result<()> {
        if pmt.is_null() {
            return Err(E_POINTER.into());
        }
        let format = self.shared.st.lock().unwrap().conn.as_ref().map(|c| c.format);
        match format {
            Some(f) => unsafe { f.write_media_type(pmt) },
            None => {
                unsafe { pmt.write(AM_MEDIA_TYPE::default()) };
                Err(VFW_E_NOT_CONNECTED.into())
            }
        }
    }
    fn QueryPinInfo(&self, pinfo: *mut PIN_INFO) -> Result<()> {
        if pinfo.is_null() {
            return Err(E_POINTER.into());
        }
        let raw = self.shared.filter.load(Ordering::SeqCst);
        let filter = if raw.is_null() {
            None
        } else {
            unsafe { IBaseFilter::from_raw_borrowed(&raw) }.cloned()
        };
        let name: Vec<u16> = PIN_NAME.encode_utf16().collect();
        unsafe {
            pinfo.write(PIN_INFO {
                pFilter: std::mem::ManuallyDrop::new(filter),
                dir: PINDIR_OUTPUT,
                achName: name_array(&name),
            });
        }
        Ok(())
    }
    fn QueryDirection(&self) -> Result<PIN_DIRECTION> {
        Ok(PINDIR_OUTPUT)
    }
    fn QueryId(&self) -> Result<PWSTR> {
        unsafe { co_string(PIN_NAME) }
    }
    fn QueryAccept(&self, pmt: *const AM_MEDIA_TYPE) -> HRESULT {
        if unsafe { Format::from_media_type(pmt) }.is_some() {
            S_OK
        } else {
            S_FALSE
        }
    }
    fn EnumMediaTypes(&self) -> Result<IEnumMediaTypes> {
        Ok(TypeEnum {
            formats: self.formats(),
            pos: Mutex::new(0),
        }
        .into())
    }
    fn QueryInternalConnections(&self, _appin: windows::core::OutRef<IPin>, _npin: *mut u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn EndOfStream(&self) -> Result<()> {
        Err(E_UNEXPECTED.into())
    }
    fn BeginFlush(&self) -> Result<()> {
        Err(E_UNEXPECTED.into())
    }
    fn EndFlush(&self) -> Result<()> {
        Err(E_UNEXPECTED.into())
    }
    fn NewSegment(&self, _tstart: i64, _tstop: i64, _drate: f64) -> Result<()> {
        Ok(())
    }
}

impl IAMStreamConfig_Impl for OutPin_Impl {
    fn SetFormat(&self, pmt: *const AM_MEDIA_TYPE) -> Result<()> {
        let f = unsafe { Format::from_media_type(pmt) }.ok_or(windows::core::Error::from(VFW_E_INVALIDMEDIATYPE))?;
        let mut st = self.shared.st.lock().unwrap();
        match st.conn.as_ref() {
            Some(c) if c.format != f => Err(VFW_E_WRONG_STATE.into()),
            _ => {
                st.preferred = Some(f);
                Ok(())
            }
        }
    }
    fn GetFormat(&self) -> Result<*mut AM_MEDIA_TYPE> {
        let f = {
            let st = self.shared.st.lock().unwrap();
            st.conn
                .as_ref()
                .map(|c| c.format)
                .or(st.preferred)
                .unwrap_or(FORMATS[0])
        };
        unsafe { f.new_media_type() }
    }
    fn GetNumberOfCapabilities(&self, picount: *mut i32, pisize: *mut i32) -> Result<()> {
        if picount.is_null() || pisize.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            picount.write(FORMATS.len() as i32);
            pisize.write(std::mem::size_of::<VIDEO_STREAM_CONFIG_CAPS>() as i32);
        }
        Ok(())
    }
    fn GetStreamCaps(&self, iindex: i32, ppmt: *mut *mut AM_MEDIA_TYPE, pscc: *mut u8) -> Result<()> {
        if ppmt.is_null() || pscc.is_null() {
            return Err(E_POINTER.into());
        }
        let f = *FORMATS
            .get(iindex as usize)
            .ok_or(windows::core::Error::from(S_FALSE))?;
        let size = windows::Win32::Foundation::SIZE {
            cx: f.width as i32,
            cy: f.height as i32,
        };
        let bps = (f.image_bytes() as i64 * 8 * 30).min(i32::MAX as i64) as i32;
        let caps = VIDEO_STREAM_CONFIG_CAPS {
            guid: FORMAT_VideoInfo,
            InputSize: size,
            MinCroppingSize: size,
            MaxCroppingSize: size,
            CropGranularityX: 1,
            CropGranularityY: 1,
            CropAlignX: 1,
            CropAlignY: 1,
            MinOutputSize: size,
            MaxOutputSize: size,
            OutputGranularityX: 1,
            OutputGranularityY: 1,
            MinFrameInterval: FRAME_TIME,
            MaxFrameInterval: FRAME_TIME,
            MinBitsPerSecond: bps,
            MaxBitsPerSecond: bps,
            ..Default::default()
        };
        unsafe {
            ppmt.write(f.new_media_type()?);
            std::ptr::write_unaligned(pscc as *mut VIDEO_STREAM_CONFIG_CAPS, caps);
        }
        Ok(())
    }
}

impl IKsPropertySet_Impl for OutPin_Impl {
    fn Set(
        &self,
        _set: *const GUID,
        _id: u32,
        _instance: *const c_void,
        _instance_len: u32,
        _data: *const c_void,
        _data_len: u32,
    ) -> Result<()> {
        Err(E_PROP_SET_UNSUPPORTED.into())
    }
    fn Get(
        &self,
        set: *const GUID,
        id: u32,
        _instance: *const c_void,
        _instance_len: u32,
        data: *mut c_void,
        data_len: u32,
        returned: *mut u32,
    ) -> Result<()> {
        if set.is_null() || unsafe { *set } != AMPROPSETID_Pin {
            return Err(E_PROP_SET_UNSUPPORTED.into());
        }
        if id != AMPROPERTY_PIN_CATEGORY.0 as u32 {
            return Err(E_PROP_ID_UNSUPPORTED.into());
        }
        let need = std::mem::size_of::<GUID>() as u32;
        unsafe {
            if !returned.is_null() {
                returned.write(need);
            }
            if data.is_null() {
                return Ok(()); // the caller only asked for the size
            }
            if data_len < need {
                return Err(E_POINTER.into());
            }
            std::ptr::write_unaligned(data as *mut GUID, PIN_CATEGORY_CAPTURE);
        }
        Ok(())
    }
    fn QuerySupported(&self, set: *const GUID, id: u32) -> Result<u32> {
        if set.is_null() || unsafe { *set } != AMPROPSETID_Pin {
            return Err(E_PROP_SET_UNSUPPORTED.into());
        }
        if id != AMPROPERTY_PIN_CATEGORY.0 as u32 {
            return Err(E_PROP_ID_UNSUPPORTED.into());
        }
        Ok(1) // KSPROPERTY_SUPPORT_GET
    }
}

// ---------------------------------------------------------------------------------------------
// Enumerators
// ---------------------------------------------------------------------------------------------

#[implement(IEnumPins)]
struct PinEnum {
    pin: IPin,
    pos: Mutex<usize>,
}

impl IEnumPins_Impl for PinEnum_Impl {
    fn Next(&self, cpins: u32, pppins: *mut Option<IPin>, pcfetched: *mut u32) -> HRESULT {
        if pppins.is_null() || (cpins > 1 && pcfetched.is_null()) {
            return E_POINTER;
        }
        let mut pos = self.pos.lock().unwrap();
        let mut n = 0u32;
        while n < cpins && *pos < 1 {
            unsafe { pppins.add(n as usize).write(Some(self.pin.clone())) };
            n += 1;
            *pos += 1;
        }
        if !pcfetched.is_null() {
            unsafe { pcfetched.write(n) };
        }
        if n == cpins {
            S_OK
        } else {
            S_FALSE
        }
    }
    fn Skip(&self, cpins: u32) -> Result<()> {
        let mut pos = self.pos.lock().unwrap();
        *pos += cpins as usize;
        if *pos > 1 {
            *pos = 1;
            Err(S_FALSE.into())
        } else {
            Ok(())
        }
    }
    fn Reset(&self) -> Result<()> {
        *self.pos.lock().unwrap() = 0;
        Ok(())
    }
    fn Clone(&self) -> Result<IEnumPins> {
        Ok(PinEnum {
            pin: self.pin.clone(),
            pos: Mutex::new(*self.pos.lock().unwrap()),
        }
        .into())
    }
}

#[implement(IEnumMediaTypes)]
struct TypeEnum {
    formats: Vec<Format>,
    pos: Mutex<usize>,
}

impl IEnumMediaTypes_Impl for TypeEnum_Impl {
    fn Next(&self, count: u32, out: *mut *mut AM_MEDIA_TYPE, fetched: *mut u32) -> HRESULT {
        if out.is_null() || (count > 1 && fetched.is_null()) {
            return E_POINTER;
        }
        let mut pos = self.pos.lock().unwrap();
        let mut n = 0u32;
        while n < count && *pos < self.formats.len() {
            match unsafe { self.formats[*pos].new_media_type() } {
                Ok(mt) => unsafe { out.add(n as usize).write(mt) },
                Err(e) => return e.code(),
            }
            n += 1;
            *pos += 1;
        }
        if !fetched.is_null() {
            unsafe { fetched.write(n) };
        }
        if n == count {
            S_OK
        } else {
            S_FALSE
        }
    }
    fn Skip(&self, count: u32) -> Result<()> {
        let mut pos = self.pos.lock().unwrap();
        *pos += count as usize;
        if *pos > self.formats.len() {
            *pos = self.formats.len();
            Err(S_FALSE.into())
        } else {
            Ok(())
        }
    }
    fn Reset(&self) -> Result<()> {
        *self.pos.lock().unwrap() = 0;
        Ok(())
    }
    fn Clone(&self) -> Result<IEnumMediaTypes> {
        Ok(TypeEnum {
            formats: self.formats.clone(),
            pos: Mutex::new(*self.pos.lock().unwrap()),
        }
        .into())
    }
}

// ---------------------------------------------------------------------------------------------
// Registration (regsvr32)
// ---------------------------------------------------------------------------------------------

/// Register the COM class (in this DLL, at `dll_path`) and add the filter to the video input device category.
pub fn register(dll_path: &str) -> Result<()> {
    use windows::Win32::System::Registry::*;
    let key = format!("SOFTWARE\\Classes\\CLSID\\{{{CLSID_DSHOW:?}}}");
    unsafe {
        let mut h = HKEY::default();
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            &windows::core::HSTRING::from(&key),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE | KEY_WOW64_64KEY,
            None,
            &mut h,
            None,
        )
        .ok()?;
        let name: Vec<u16> = FRIENDLY_NAME.encode_utf16().chain([0]).collect();
        let _ = RegSetValueExW(
            h,
            PCWSTR::null(),
            None,
            REG_SZ,
            Some(std::slice::from_raw_parts(name.as_ptr() as *const u8, name.len() * 2)),
        );
        let mut inproc = HKEY::default();
        RegCreateKeyExW(
            h,
            windows::core::w!("InprocServer32"),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE | KEY_WOW64_64KEY,
            None,
            &mut inproc,
            None,
        )
        .ok()?;
        let path: Vec<u16> = dll_path.encode_utf16().chain([0]).collect();
        let both: Vec<u16> = "Both".encode_utf16().chain([0]).collect();
        let r1 = RegSetValueExW(
            inproc,
            PCWSTR::null(),
            None,
            REG_SZ,
            Some(std::slice::from_raw_parts(path.as_ptr() as *const u8, path.len() * 2)),
        );
        let r2 = RegSetValueExW(
            inproc,
            windows::core::w!("ThreadingModel"),
            None,
            REG_SZ,
            Some(std::slice::from_raw_parts(both.as_ptr() as *const u8, both.len() * 2)),
        );
        let _ = RegCloseKey(inproc);
        let _ = RegCloseKey(h);
        r1.ok()?;
        r2.ok()?;

        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mapper: IFilterMapper2 = CoCreateInstance(&CLSID_FilterMapper2, None, CLSCTX_INPROC_SERVER)?;
        let types: Vec<REGPINTYPES> = [MEDIASUBTYPE_YUY2, MEDIASUBTYPE_NV12]
            .iter()
            .map(|s| REGPINTYPES {
                clsMajorType: &MEDIATYPE_Video,
                clsMinorType: s,
            })
            .collect();
        let pin = REGFILTERPINS2 {
            dwFlags: REG_PINFLAG_B_OUTPUT.0 as u32,
            cInstances: 1,
            nMediaTypes: types.len() as u32,
            lpMediaType: types.as_ptr(),
            nMediums: 0,
            lpMedium: std::ptr::null(),
            clsPinCategory: &PIN_CATEGORY_CAPTURE,
        };
        let rf = REGFILTER2 {
            dwVersion: 2,
            dwMerit: MERIT_DO_NOT_USE.0 as u32,
            Anonymous: REGFILTER2_0 {
                Anonymous2: REGFILTER2_0_1 {
                    cPins2: 1,
                    rgPins2: &pin,
                },
            },
        };
        let friendly = windows::core::HSTRING::from(FRIENDLY_NAME);
        mapper.RegisterFilter(
            &CLSID_DSHOW,
            &friendly,
            None,
            &CLSID_VideoInputDeviceCategory,
            PCWSTR::null(),
            &rf,
        )?;
    }
    log("dshow: registered");
    Ok(())
}

/// Undo [`register`].
pub fn unregister() -> Result<()> {
    use windows::Win32::System::Registry::*;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        if let Ok(mapper) = CoCreateInstance::<_, IFilterMapper2>(&CLSID_FilterMapper2, None, CLSCTX_INPROC_SERVER) {
            let _ = mapper.UnregisterFilter(&CLSID_VideoInputDeviceCategory, PCWSTR::null(), &CLSID_DSHOW);
        }
        let key = format!("SOFTWARE\\Classes\\CLSID\\{{{CLSID_DSHOW:?}}}");
        let _ = RegDeleteTreeW(HKEY_LOCAL_MACHINE, &windows::core::HSTRING::from(&key));
    }
    log("dshow: unregistered");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yuy2_conversion_keeps_luma_and_chroma() {
        // 4 x 2 NV12: luma 10..17, one chroma row (U, V pairs).
        let mut nv12: Vec<u8> = (10..18).collect();
        nv12.extend_from_slice(&[100, 200, 101, 201]);
        let mut out = vec![0u8; 4 * 2 * 2];
        nv12_to_yuy2(&nv12, 4, 2, &mut out);
        assert_eq!(&out[..8], &[10, 100, 11, 200, 12, 101, 13, 201]);
        assert_eq!(&out[8..], &[14, 100, 15, 200, 16, 101, 17, 201]);
    }

    #[test]
    fn media_types_round_trip() {
        for f in FORMATS {
            unsafe {
                let mt = f.new_media_type().unwrap();
                assert_eq!(Format::from_media_type(mt), Some(f));
                free_media_type_contents(&mut *mt);
                CoTaskMemFree(Some(mt as *const c_void));
            }
        }
        // `register` builds the registry key from this; the app checks for the same text.
        assert_eq!(format!("{{{CLSID_DSHOW:?}}}"), "{FC44A3E8-216A-45A8-AEAA-34A91D598A82}");
        assert_eq!(FORMATS[0].fourcc(), u32::from_le_bytes(*b"YUY2"));
        assert_eq!(FORMATS[2].fourcc(), u32::from_le_bytes(*b"NV12"));
    }

    #[test]
    fn filter_offers_one_capture_pin_with_our_formats() {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let filter: IBaseFilter = Filter::create().unwrap().cast().unwrap();
        unsafe {
            assert_eq!(filter.GetClassID().unwrap(), CLSID_DSHOW);
            let pins = filter.EnumPins().unwrap();
            let mut got = [None];
            let mut n = 0;
            assert_eq!(pins.Next(&mut got, Some(&mut n)), S_OK);
            let pin = got[0].take().unwrap();
            assert_eq!(pin.QueryDirection().unwrap(), PINDIR_OUTPUT);
            let mut info = PIN_INFO::default();
            pin.QueryPinInfo(&mut info).unwrap();
            assert!(std::mem::ManuallyDrop::take(&mut info.pFilter).is_some());
            // Capture category, as apps check.
            let ks: IKsPropertySet = pin.cast().unwrap();
            let mut cat = GUID::zeroed();
            let mut len = 0u32;
            ks.Get(
                &AMPROPSETID_Pin,
                AMPROPERTY_PIN_CATEGORY.0 as u32,
                std::ptr::null(),
                0,
                &mut cat as *mut _ as *mut c_void,
                16,
                &mut len,
            )
            .unwrap();
            assert_eq!(cat, PIN_CATEGORY_CAPTURE);
            // Stream caps list every format.
            let cfg: IAMStreamConfig = pin.cast().unwrap();
            let (mut count, mut size) = (0, 0);
            cfg.GetNumberOfCapabilities(&mut count, &mut size).unwrap();
            assert_eq!(count, 4);
            let mut caps = VIDEO_STREAM_CONFIG_CAPS::default();
            let mut mt = std::ptr::null_mut();
            cfg.GetStreamCaps(1, &mut mt, &mut caps as *mut _ as *mut u8).unwrap();
            assert_eq!(Format::from_media_type(mt), Some(FORMATS[1]));
            free_media_type_contents(&mut *mt);
            CoTaskMemFree(Some(mt as *const c_void));
            assert_eq!(caps.MaxOutputSize.cx, 1280);
            // Stopping an idle filter is fine.
            filter.Stop().unwrap();
            assert_eq!(filter.GetState(0).unwrap(), State_Stopped);
        }
    }
    /// The filter in a real DirectShow graph, feeding Windows' Null Renderer (qedit.dll), runs and delivers pictures.
    #[test]
    fn filter_streams_into_a_real_graph() {
        // [V] Null Renderer's CLSID as registered by qedit.dll (HKCR\CLSID\{C1F400A4-...}).
        const CLSID_NULL_RENDERER: GUID = GUID::from_u128(0xc1f400a4_3f08_11d3_9f0b_006008039e37);
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        unsafe {
            let Ok(sink) = CoCreateInstance::<_, IBaseFilter>(&CLSID_NULL_RENDERER, None, CLSCTX_INPROC_SERVER) else {
                eprintln!("no Null Renderer on this PC; skipping");
                return;
            };
            let graph: IGraphBuilder = CoCreateInstance(
                &windows::Win32::Media::MediaFoundation::CLSID_FilterGraph,
                None,
                CLSCTX_INPROC_SERVER,
            )
            .unwrap();
            let filter: IBaseFilter = Filter::create().unwrap().cast().unwrap();
            graph.AddFilter(&filter, windows::core::w!("Crosswire Camera")).unwrap();
            graph.AddFilter(&sink, windows::core::w!("Null")).unwrap();
            let out = filter.FindPin(windows::core::w!("Capture")).unwrap();
            let pins = sink.EnumPins().unwrap();
            let mut got = [None];
            assert_eq!(pins.Next(&mut got, None), S_OK);
            let input = got[0].take().unwrap();
            graph.Connect(&out, &input).unwrap();
            let mut mt = AM_MEDIA_TYPE::default();
            out.ConnectionMediaType(&mut mt).unwrap();
            assert_eq!(Format::from_media_type(&mt), Some(FORMATS[0]));
            free_media_type_contents(&mut mt);

            let control: IMediaControl = graph.cast().unwrap();
            let _ = control.Run();
            std::thread::sleep(Duration::from_millis(1200));
            assert_eq!(control.GetState(2000).unwrap(), State_Running.0);
            control.Stop().unwrap();
            let shared = &windows::core::AsImpl::<Filter>::as_impl(&filter).shared;
            let n = shared.delivered.load(Ordering::Relaxed);
            assert!(n >= 20, "only {n} pictures in 1.2 s");
            assert!(
                shared.st.lock().unwrap().worker.is_none(),
                "streaming thread still running after Stop"
            );
        }
    }
}
