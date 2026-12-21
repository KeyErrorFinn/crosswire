//! Client side of the Windows virtual camera.
//!
//! * [`is_installed`] checks that `crosswire_vcam.dll` is registered (the installer does it): on Windows 11 its media
//!   source, on Windows 10 its DirectShow filter.
//! * [`VirtualCamera`] creates the camera with `MFCreateVirtualCamera` for as long as the object lives (Windows 11).
//!   On Windows 10 there is nothing to create: the registered DirectShow filter is listed by apps all the time.
//! * [`Feeder`] pushes NV12 frames to the DLL through shared memory at their own size (up to 1920x1080); the DLL
//!   scales them to the size the camera app picked. On Windows 11 the DLL runs inside the Windows Frame Server and
//!   creates the section ([`SHM_NAME`]); on Windows 10 it runs inside the camera app, and the section lives in the
//!   signed-in session ([`LOCAL_SHM_NAME`]), created by whichever side comes first.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use windows::core::HSTRING;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY,
};

/// Must match `crosswire_vcam::CLSID_VCAM`.
pub const CLSID: &str = "{5B7C2E6A-3F1D-4C8B-9A52-6D0E1F4B7A31}";
pub const SHM_NAME: &str = "Global\\KeyErrorFinn.CrosswireVCam";
/// Must match `crosswire_vcam::dshow::CLSID_DSHOW`: the Windows 10 DirectShow filter.
pub const DSHOW_CLSID: &str = "{FC44A3E8-216A-45A8-AEAA-34A91D598A82}";
/// Must match `crosswire_vcam::dshow::LOCAL_SHM_NAME`.
pub const LOCAL_SHM_NAME: &str = "Local\\KeyErrorFinn.CrosswireCam";
/// First Windows 11 build ([V] 22000); `MFCreateVirtualCamera` needs it.
const WINDOWS_11_BUILD: u32 = 22000;
/// Largest frame the DLL takes; bigger ones are scaled down to it.
pub const MAX_WIDTH: u32 = 1920;
pub const MAX_HEIGHT: u32 = 1080;
/// The only size the DLL of versions up to 0.4 accepts (its section holds exactly one such frame).
const OLD_WIDTH: u32 = 1280;
const OLD_HEIGHT: u32 = 720;
/// The name apps see for the virtual camera.
pub const CAMERA_NAME: &str = "Crosswire Camera";
const MAGIC: u32 = 0x4356_5743;

/// Is the virtual camera this Windows version uses registered on this PC?
pub fn is_installed() -> bool {
    if uses_dshow() {
        true
    } else {
        windows_build() >= WINDOWS_11_BUILD && registered(CLSID)
    }
}

/// Windows 10 with the DirectShow filter registered: feed the filter instead of creating a Windows 11 virtual camera.
pub fn uses_dshow() -> bool {
    windows_build() < WINDOWS_11_BUILD && registered(DSHOW_CLSID)
}

/// Windows build number (`CurrentBuildNumber`, [V] a string value), or `u32::MAX` if it can't be read (then the
/// Windows 11 path is tried and reports its own error).
pub fn windows_build() -> u32 {
    use windows::Win32::System::Registry::{RegGetValueW, RRF_RT_REG_SZ};
    let mut buf = [0u16; 32];
    let mut len = std::mem::size_of_val(&buf) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            windows::core::w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            windows::core::w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    if r != ERROR_SUCCESS {
        return u32::MAX;
    }
    let n = (len as usize / 2).min(buf.len());
    String::from_utf16_lossy(&buf[..n])
        .trim_end_matches('\0')
        .trim()
        .parse()
        .unwrap_or(u32::MAX)
}

/// Is this COM class registered machine-wide?
fn registered(clsid: &str) -> bool {
    let key = format!("SOFTWARE\\Classes\\CLSID\\{clsid}\\InprocServer32");
    unsafe {
        let mut h = HKEY::default();
        let r = RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            &HSTRING::from(key),
            None,
            KEY_READ | KEY_WOW64_64KEY,
            &mut h,
        );
        if r == ERROR_SUCCESS {
            let _ = RegCloseKey(h);
            true
        } else {
            false
        }
    }
}

/// A registered virtual camera ("Crosswire Camera") that exists while this value is alive. On Windows 10 (DirectShow
/// filter) it holds nothing.
pub struct VirtualCamera {
    cam: Option<IMFVirtualCamera>,
}

impl VirtualCamera {
    pub fn start(friendly_name: &str) -> Result<Self> {
        if uses_dshow() {
            return Ok(Self { cam: None });
        }
        if !is_installed() {
            bail!("The virtual camera is not installed on this PC. Reinstall Crosswire with its installer.");
        }
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_FULL).context("Media Foundation failed to start")?;
            let cam = MFCreateVirtualCamera(
                MFVirtualCameraType_SoftwareCameraSource,
                MFVirtualCameraLifetime_Session,
                MFVirtualCameraAccess_CurrentUser,
                &HSTRING::from(friendly_name),
                &HSTRING::from(CLSID),
                None,
            )
            .context("Windows refused to create the virtual camera (it needs Windows 11)")?;
            cam.Start(None).context("Could not start the virtual camera")?;
            Ok(Self { cam: Some(cam) })
        }
    }
}

impl Drop for VirtualCamera {
    fn drop(&mut self) {
        if let Some(cam) = &self.cam {
            unsafe {
                let _ = cam.Remove();
                let _ = cam.Shutdown();
            }
        }
    }
}

struct FeedShared {
    slot: Mutex<Option<(u32, u32, Vec<u8>)>>,
    cv: Condvar,
    stop: AtomicBool,
}

/// Writes frames to the source DLL's shared memory from its own thread, so a missing reader never stalls video decoding or the in-app preview. Only the newest frame is kept.
pub struct Feeder {
    shared: Arc<FeedShared>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Default for Feeder {
    fn default() -> Self {
        Self::new(|_| {})
    }
}

impl Feeder {
    /// `on_status` is told in plain words when the connection to the camera service changes.
    pub fn new(on_status: impl Fn(String) + Send + 'static) -> Self {
        Self::with_target(uses_dshow(), on_status)
    }

    /// `local`: feed the Windows 10 DirectShow filter's section instead of the Windows 11 source's.
    pub fn with_target(local: bool, on_status: impl Fn(String) + Send + 'static) -> Self {
        let shared = Arc::new(FeedShared {
            slot: Mutex::new(None),
            cv: Condvar::new(),
            stop: AtomicBool::new(false),
        });
        let s2 = shared.clone();
        let worker = std::thread::Builder::new()
            .name("vcam-feeder".into())
            .spawn(move || feeder_loop(s2, local, on_status))
            .ok();
        Self { shared, worker }
    }

    /// Hand over one NV12 frame (any even size); replaces a frame that hasn't been written yet.
    pub fn send(&mut self, width: u32, height: u32, nv12: &[u8]) {
        let mut slot = self.shared.slot.lock().unwrap();
        match slot.as_mut() {
            Some((w, h, buf)) => {
                *w = width;
                *h = height;
                buf.clear();
                buf.extend_from_slice(nv12);
            }
            None => *slot = Some((width, height, nv12.to_vec())),
        }
        drop(slot);
        self.shared.cv.notify_one();
    }
}

impl Drop for Feeder {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.cv.notify_all();
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

/// The shared-memory section the DLL reads (layout documented in `crosswire-vcam`).
struct Mapping {
    base: *mut u8,
    /// Bytes available for the frame.
    capacity: usize,
}

const SHM_HEADER: usize = 32;

/// Section size the Windows 10 filter and we create: header plus one 1920x1080 NV12 frame (same as the DLL's).
const LOCAL_SHM_SIZE: usize = SHM_HEADER + (MAX_WIDTH * MAX_HEIGHT * 3 / 2) as usize;

impl Mapping {
    /// Open the Windows 11 source's section (`local == false`; it exists once the Frame Server loaded the source), or
    /// open or create the Windows 10 filter's (`local`). The second value says whether the section already existed.
    fn open(local: bool) -> std::io::Result<(Mapping, bool)> {
        use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, INVALID_HANDLE_VALUE};
        use windows::Win32::Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
        };
        use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
        use windows::Win32::System::Memory::{
            CreateFileMappingW, MapViewOfFile, OpenFileMappingW, VirtualQuery, FILE_MAP_READ, FILE_MAP_WRITE,
            MEMORY_BASIC_INFORMATION, PAGE_READWRITE,
        };
        let os_err = |e: windows::core::Error| std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF);
        let (var, default) = if local {
            ("CROSSWIRE_DSHOW_SHM", LOCAL_SHM_NAME)
        } else {
            ("CROSSWIRE_VCAM_SHM", SHM_NAME)
        };
        let name = HSTRING::from(std::env::var(var).unwrap_or_else(|_| default.to_string()));
        unsafe {
            let open = || OpenFileMappingW((FILE_MAP_READ | FILE_MAP_WRITE).0, false, &name);
            // Open first: creating an existing section asks for full access, which the security below doesn't give a
            // plain user. Only if there is none yet (the filter isn't loaded), create it (Windows 10).
            let (h, existed) = match open() {
                Ok(h) => (h, true),
                Err(e) if !local => return Err(os_err(e)),
                Err(_) => {
                    // Same security as the DLL gives it: any signed-in user, and sandboxed (low integrity) camera apps.
                    let mut psd = PSECURITY_DESCRIPTOR::default();
                    ConvertStringSecurityDescriptorToSecurityDescriptorW(
                        windows::core::w!("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;LS)(A;;GRGW;;;AU)S:(ML;;NW;;;LW)"),
                        SDDL_REVISION_1,
                        &mut psd,
                        None,
                    )
                    .map_err(os_err)?;
                    let sa = SECURITY_ATTRIBUTES {
                        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                        lpSecurityDescriptor: psd.0,
                        bInheritHandle: false.into(),
                    };
                    match CreateFileMappingW(
                        INVALID_HANDLE_VALUE,
                        Some(&sa),
                        PAGE_READWRITE,
                        0,
                        LOCAL_SHM_SIZE as u32,
                        &name,
                    ) {
                        Ok(h) => (h, GetLastError() == ERROR_ALREADY_EXISTS),
                        // The filter made it in the meantime.
                        Err(_) => (open().map_err(os_err)?, true),
                    }
                }
            };
            // The whole section: its size tells a current DLL from an older one.
            let view = MapViewOfFile(h, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, 0);
            if view.Value.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let mut info = MEMORY_BASIC_INFORMATION::default();
            if VirtualQuery(
                Some(view.Value),
                &mut info,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            ) == 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok((
                Mapping {
                    base: view.Value as *mut u8,
                    capacity: info.RegionSize.saturating_sub(SHM_HEADER),
                },
                existed,
            ))
        }
    }
    fn word(&self, i: usize) -> &std::sync::atomic::AtomicU32 {
        unsafe { &*(self.base.add(i * 4) as *const std::sync::atomic::AtomicU32) }
    }
    /// Does the DLL take frames of any size up to 1920x1080? (Older ones only take 1280x720.)
    fn any_size(&self) -> bool {
        self.capacity >= (MAX_WIDTH * MAX_HEIGHT * 3 / 2) as usize
    }
    /// Publish one NV12 frame (seqlock: odd sequence number while writing).
    fn write(&self, width: u32, height: u32, nv12: &[u8]) {
        debug_assert!(nv12.len() <= self.capacity);
        let seq = self.word(1).load(Ordering::Relaxed);
        self.word(1).store(seq.wrapping_add(1) | 1, Ordering::Release);
        self.word(0).store(MAGIC, Ordering::Relaxed);
        self.word(2).store(width, Ordering::Relaxed);
        self.word(3).store(height, Ordering::Relaxed);
        unsafe { std::ptr::copy_nonoverlapping(nv12.as_ptr(), self.base.add(SHM_HEADER), nv12.len()) };
        std::sync::atomic::fence(Ordering::Release);
        self.word(1)
            .store((seq.wrapping_add(1) | 1).wrapping_add(1), Ordering::Release);
    }
    /// Counter the DLL bumps every time it reads a picture.
    fn reader_ticks(&self) -> u32 {
        self.word(4).load(Ordering::Relaxed)
    }
}

fn feeder_loop(shared: Arc<FeedShared>, local: bool, on_status: impl Fn(String)) {
    let mut map: Option<Mapping> = None;
    let mut scaled = Vec::new();
    let mut last_try: Option<Instant> = None;
    let mut last_err: Option<i32> = None;
    let mut waiting_told = false;
    // Is an app reading? (ticks seen last time, when that changed, what we last told the user)
    let mut ticks = 0u32;
    let mut ticks_changed = Instant::now();
    let mut reading: Option<bool> = None;
    loop {
        let (w, h, frame) = {
            let mut slot = shared.slot.lock().unwrap();
            loop {
                if shared.stop.load(Ordering::SeqCst) {
                    return;
                }
                if let Some(f) = slot.take() {
                    break f;
                }
                slot = shared.cv.wait(slot).unwrap();
            }
        };
        if map.is_none() {
            // The section exists once Windows has loaded the source (i.e. an app opened the camera).
            if last_try.is_some_and(|t| t.elapsed() < Duration::from_millis(500)) {
                continue;
            }
            last_try = Some(Instant::now());
            match Mapping::open(local) {
                Ok((m, existed)) => {
                    ticks = m.reader_ticks();
                    ticks_changed = Instant::now();
                    reading = None;
                    map = Some(m);
                    last_err = None;
                    waiting_told = false;
                    on_status(if !local {
                        "Virtual camera: connected to the Windows camera service.".into()
                    } else if existed {
                        "Virtual camera: connected to the app showing \"Crosswire Camera\".".into()
                    } else {
                        "Virtual camera: ready. Pick \"Crosswire Camera\" in Zoom, Teams, a browser...".into()
                    });
                }
                Err(e) => {
                    let code = e.raw_os_error();
                    // 2 = no such section yet: nobody has opened the camera. Anything else is a real problem.
                    if code == Some(2) {
                        if !waiting_told {
                            waiting_told = true;
                            on_status("Virtual camera: waiting for an app (Camera, Chrome, Teams...) to open \"Crosswire Camera\".".into());
                        }
                    } else if code != last_err {
                        on_status(format!("Virtual camera: cannot reach the camera service ({e})."));
                    }
                    last_err = code;
                    continue;
                }
            }
        }
        let Some(m) = map.as_ref() else { continue };
        let (tw, th) = target_size(w, h, m.any_size());
        let payload: &[u8] = if (w, h) == (tw, th) {
            &frame
        } else {
            scale_nv12_letterbox(&frame, w, h, tw, th, &mut scaled);
            &scaled
        };
        m.write(tw, th, payload);
        // Tell the user whether anything is actually reading the picture.
        let t = m.reader_ticks();
        if t != ticks {
            ticks = t;
            ticks_changed = Instant::now();
            if reading != Some(true) {
                reading = Some(true);
                on_status("Virtual camera: an app is receiving the video.".into());
            }
        } else if ticks_changed.elapsed() > Duration::from_secs(3) && reading != Some(false) {
            reading = Some(false);
            on_status("Virtual camera: no app is reading the camera at the moment.".into());
        }
    }
}

/// The size to write a `w`x`h` frame at: as it is when the DLL takes any size and it fits (the DLL scales it to what
/// the camera app asked for), else scaled to fit 1920x1080, or to 1280x720 for an older DLL.
fn target_size(w: u32, h: u32, any_size: bool) -> (u32, u32) {
    if !any_size {
        (OLD_WIDTH, OLD_HEIGHT)
    } else if w <= MAX_WIDTH && h <= MAX_HEIGHT && w > 0 && h > 0 && w.is_multiple_of(2) && h.is_multiple_of(2) {
        (w, h)
    } else {
        (MAX_WIDTH, MAX_HEIGHT)
    }
}

/// Scale `src` (NV12, even dimensions) into a `dw`x`dh` NV12 frame, keeping the aspect ratio and
/// filling the borders with black. Nearest-neighbour: cheap, and fine for a webcam picture.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letterbox_keeps_aspect_and_planes() {
        // 4:3 source (640x480, flat Y=200, U=60, V=90) into 16:9: black bars left and right.
        let (sw, sh) = (640usize, 480usize);
        let mut src = vec![0u8; sw * sh * 3 / 2];
        src[..sw * sh].fill(200);
        for i in 0..sw * sh / 4 {
            src[sw * sh + i * 2] = 60;
            src[sw * sh + i * 2 + 1] = 90;
        }
        let mut out = Vec::new();
        scale_nv12_letterbox(&src, sw as u32, sh as u32, 1280, 720, &mut out);
        let (dw, dh) = (1280, 720);
        assert_eq!(out.len(), dw * dh * 3 / 2);
        // Picture box is 960x720 centred: x in 160..1120.
        assert_eq!(out[dh / 2 * dw + 10], 16, "left bar should be black");
        assert_eq!(out[dh / 2 * dw + dw - 10], 16, "right bar should be black");
        assert_eq!(out[dh / 2 * dw + dw / 2], 200, "centre should be the picture");
        let c = dw * dh + (dh / 4) * dw + (dw / 4) * 2;
        assert_eq!((out[c], out[c + 1]), (60, 90), "chroma order preserved");
    }

    #[test]
    fn same_aspect_fills_frame() {
        let (sw, sh) = (640usize, 360usize);
        let mut src = vec![100u8; sw * sh * 3 / 2];
        src[sw * sh..].fill(128);
        let mut out = Vec::new();
        scale_nv12_letterbox(&src, sw as u32, sh as u32, 1280, 720, &mut out);
        assert!(out[..1280 * 720].iter().all(|&v| v == 100), "no bars expected for 16:9");
    }

    #[test]
    fn frames_keep_their_size_unless_too_big_or_the_dll_is_old() {
        assert_eq!(target_size(1280, 720, true), (1280, 720));
        assert_eq!(target_size(1920, 1080, true), (1920, 1080));
        assert_eq!(target_size(640, 480, true), (640, 480));
        assert_eq!(target_size(3840, 2160, true), (1920, 1080));
        assert_eq!(target_size(1920, 1200, true), (1920, 1080));
        assert_eq!(target_size(1920, 1080, false), (1280, 720));
        assert_eq!(target_size(1280, 720, false), (1280, 720));
    }

    #[test]
    fn writes_frames_in_the_layout_the_dll_reads() {
        use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows::Win32::System::Memory::{
            CreateFileMappingW, MapViewOfFile, FILE_MAP_READ, FILE_MAP_WRITE, PAGE_READWRITE,
        };
        // A section like the current DLL's (room for 1080p) and one like the 0.4 DLL's (exactly one 720p frame).
        for (name, size, any) in [
            (
                "Local\\CrosswireCoreTest",
                SHM_HEADER + (MAX_WIDTH * MAX_HEIGHT * 3 / 2) as usize,
                true,
            ),
            (
                "Local\\CrosswireCoreTestOld",
                SHM_HEADER + (OLD_WIDTH * OLD_HEIGHT * 3 / 2) as usize,
                false,
            ),
        ] {
            unsafe {
                let h = CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    None,
                    PAGE_READWRITE,
                    0,
                    size as u32,
                    &HSTRING::from(name),
                )
                .unwrap();
                let view = MapViewOfFile(h, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, size);
                std::env::set_var("CROSSWIRE_VCAM_SHM", name);
                let (m, existed) = Mapping::open(false).expect("open");
                assert!(existed);
                assert_eq!(m.any_size(), any, "{name}");
                let (w, h) = target_size(640, 480, m.any_size());
                let frame = vec![77u8; (w * h * 3 / 2) as usize];
                m.write(w, h, &frame);
                let base = view.Value as *const u8;
                let word =
                    |i: usize| u32::from_le_bytes(std::slice::from_raw_parts(base.add(i * 4), 4).try_into().unwrap());
                let want = if any { (640, 480) } else { (OLD_WIDTH, OLD_HEIGHT) };
                assert_eq!((word(0), word(2), word(3)), (MAGIC, want.0, want.1));
                assert_eq!(word(1) % 2, 0, "sequence must be even once the write is finished");
                assert_ne!(word(1), 0);
                assert_eq!(*base.add(SHM_HEADER), 77);
                assert_eq!(*base.add(SHM_HEADER + frame.len() - 1), 77);
            }
        }
    }

    /// Windows 10: the app creates the filter's section when the filter hasn't yet, and opens it when it has.
    #[test]
    fn windows_10_section_is_created_or_joined() {
        std::env::set_var("CROSSWIRE_DSHOW_SHM", "Local\\CrosswireCoreTestDshow");
        let (first, existed) = Mapping::open(true).expect("create");
        assert!(!existed);
        assert!(first.any_size());
        let (second, existed) = Mapping::open(true).expect("open");
        assert!(existed);
        first.write(640, 480, &vec![5u8; 640 * 480 * 3 / 2]);
        assert_eq!(second.word(2).load(Ordering::Relaxed), 640);
        assert_eq!(second.word(0).load(Ordering::Relaxed), MAGIC);
    }

    #[test]
    fn reads_the_windows_build() {
        let build = windows_build();
        assert!((10240..100_000).contains(&build), "build {build}");
    }
}
