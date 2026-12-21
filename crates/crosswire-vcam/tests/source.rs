//! Loads the media source in-process (no Frame Server, no admin) and reads it the way a camera
//! app would: through a Media Foundation source reader. Frames are fed through the real shared-memory section.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::core::{w, Interface, GUID};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, IClassFactory, COINIT_MULTITHREADED};
use windows::Win32::System::Memory::{MapViewOfFile, OpenFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE};

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

/// Next `w`x`h` frame's mean luma (sampled) and the chroma at the centre, or None on a gap.
fn read_frame(reader: &IMFSourceReader, w: u32, h: u32) -> Option<(f64, u8, u8)> {
    unsafe {
        let mut flags = 0u32;
        let mut sample: Option<IMFSample> = None;
        reader
            .ReadSample(STREAM, 0, None, Some(&mut flags), None, Some(&mut sample))
            .ok()?;
        let sample = sample?;
        let buf = sample.ConvertToContiguousBuffer().ok()?;
        let (mut p, mut max, mut cur) = (std::ptr::null_mut::<u8>(), 0u32, 0u32);
        buf.Lock(&mut p, Some(&mut max), Some(&mut cur)).ok()?;
        let data = std::slice::from_raw_parts(p, cur as usize);
        assert_eq!(data.len(), (w * h * 3 / 2) as usize, "wrong sample size");
        let luma = data[..(w * h) as usize]
            .iter()
            .step_by(101)
            .map(|&v| v as f64)
            .sum::<f64>()
            / ((w * h) as f64 / 101.0);
        let c = (w * h + (h / 4) * w + (w / 4) * 2) as usize;
        let (u, v) = (data[c], data[c + 1]);
        buf.Unlock().ok()?;
        Some((luma, u, v))
    }
}

/// A flat NV12 frame: luma `y`, chroma 60/90.
fn flat_frame(w: u32, h: u32, y: u8) -> Vec<u8> {
    let mut frame = vec![0u8; (w * h * 3 / 2) as usize];
    frame[..(w * h) as usize].fill(y);
    for i in 0..(w * h / 4) as usize {
        frame[(w * h) as usize + i * 2] = 60;
        frame[(w * h) as usize + i * 2 + 1] = 90;
    }
    frame
}

/// Creates the source exactly as COM would after reading the registry.
unsafe fn new_source() -> IMFMediaSource {
    let mut raw = std::ptr::null_mut();
    let hr = crosswire_vcam::DllGetClassObject(&crosswire_vcam::CLSID_VCAM, &IClassFactory::IID, &mut raw);
    assert!(hr.is_ok(), "DllGetClassObject: {hr:?}");
    let factory = IClassFactory::from_raw(raw);
    // Frame Server asks the class for IMFActivate (not the source itself) and activates it.
    let bad: windows::core::Result<IMFMediaSource> = factory.CreateInstance(None);
    assert!(bad.is_err(), "the class must only hand out IMFActivate");
    let activate: IMFActivate = factory.CreateInstance(None).expect("CreateInstance(IMFActivate)");
    let source: IMFMediaSource = activate.ActivateObject().expect("ActivateObject");
    assert_ne!(source.GetCharacteristics().unwrap() & MFMEDIASOURCE_IS_LIVE.0 as u32, 0);
    source
}

/// A source reader that asks the source for NV12 at `w`x`h`. (Releasing the reader shuts the source down.)
unsafe fn reader_at(source: &IMFMediaSource, w: u32, h: u32) -> IMFSourceReader {
    let reader = MFCreateSourceReaderFromMediaSource(source, None).expect("source reader");
    set_size(&reader, w, h);
    reader
}

unsafe fn set_size(reader: &IMFSourceReader, w: u32, h: u32) {
    let mt = MFCreateMediaType().unwrap();
    mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).unwrap();
    mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).unwrap();
    mt.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h)).unwrap();
    reader
        .SetCurrentMediaType(STREAM, None, &mt)
        .unwrap_or_else(|e| panic!("NV12 {w}x{h}: {e}"));
}

/// Writes frames into the section the source created, the way the app does.
struct Writer {
    base: *mut u8,
    seq: u32,
}

impl Writer {
    unsafe fn open() -> Writer {
        let h = OpenFileMappingW(
            (FILE_MAP_READ | FILE_MAP_WRITE).0,
            false,
            w!("Local\\CrosswireVcamTest"),
        )
        .expect("section should exist once the source ran");
        let view = MapViewOfFile(h, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, 32 + 1920 * 1080 * 3 / 2);
        assert!(!view.Value.is_null(), "the section must hold a 1080p frame");
        Writer {
            base: view.Value as *mut u8,
            seq: 0,
        }
    }
    unsafe fn word(&self, i: usize) -> &AtomicU32 {
        &*(self.base.add(i * 4) as *const AtomicU32)
    }
    unsafe fn feed(&mut self, w: u32, h: u32, frame: &[u8]) {
        self.seq += 2;
        self.word(1).store(self.seq - 1, Ordering::Release);
        self.word(0).store(0x4356_5743, Ordering::Relaxed);
        self.word(2).store(w, Ordering::Relaxed);
        self.word(3).store(h, Ordering::Relaxed);
        std::ptr::copy_nonoverlapping(frame.as_ptr(), self.base.add(32), frame.len());
        self.word(1).store(self.seq, Ordering::Release);
    }
}

/// Feeds `frame` until the reader shows luma near `want`; returns what it saw.
unsafe fn feed_until(
    writer: &mut Writer,
    reader: &IMFSourceReader,
    (fw, fh, frame): (u32, u32, &[u8]),
    (rw, rh): (u32, u32),
    want: f64,
) -> (f64, u8, u8) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        writer.feed(fw, fh, frame);
        if let Some((luma, u, v)) = read_frame(reader, rw, rh) {
            if (luma - want).abs() < 2.0 {
                return (luma, u, v);
            }
        }
    }
    panic!("fed {fw}x{fh} frames never reached the {rw}x{rh} reader");
}

#[test]
fn source_serves_no_signal_then_fed_frames_at_either_size() {
    unsafe {
        std::env::set_var("CROSSWIRE_VCAM_SHM", "Local\\CrosswireVcamTest");
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL).unwrap();

        // The camera offers 1080p first, then 720p.
        let source = new_source();
        let reader = MFCreateSourceReaderFromMediaSource(&source, None).expect("source reader");
        let sizes: Vec<u64> = (0..)
            .map_while(|i| reader.GetNativeMediaType(STREAM, i).ok())
            .map(|mt| mt.GetUINT64(&MF_MT_FRAME_SIZE).unwrap())
            .collect();
        assert_eq!(sizes, vec![pack(1920, 1080), pack(1280, 720)]);

        // 1) at 720p while nobody feeds the camera: dark "no signal" picture.
        set_size(&reader, 1280, 720);
        let t = Instant::now();
        let (luma, _, _) = read_frame(&reader, 1280, 720).expect("no first sample");
        assert!(
            t.elapsed() < Duration::from_secs(3),
            "first frame took {:?}",
            t.elapsed()
        );
        assert!(
            (luma - 40.0).abs() < 2.0,
            "expected the no-signal picture, got luma {luma}"
        );

        // 2) frames of the reader's own size come out as they are.
        let mut writer = Writer::open();
        assert!(
            writer.word(4).load(Ordering::Relaxed) > 0,
            "the source should count its reads"
        );
        let bright = flat_frame(1280, 720, 200);
        let (_, u, v) = feed_until(&mut writer, &reader, (1280, 720, &bright), (1280, 720), 200.0);
        assert_eq!((u, v), (60, 90), "chroma planes mixed up");

        // 3) sustained rate: ~30 fps while feeding.
        let start = Instant::now();
        let mut n = 0;
        while start.elapsed() < Duration::from_secs(2) {
            writer.feed(1280, 720, &bright);
            if read_frame(&reader, 1280, 720).is_some() {
                n += 1;
            }
        }
        println!("{n} frames in 2 s");
        assert!((40..=75).contains(&n), "frame rate off: {n} frames in 2 s");

        // 4) a 1080p frame is scaled down to the 720p the reader asked for.
        let full = flat_frame(1920, 1080, 150);
        let (_, u, v) = feed_until(&mut writer, &reader, (1920, 1080, &full), (1280, 720), 150.0);
        assert_eq!((u, v), (60, 90));
        drop(reader);
        let _ = source.Shutdown();

        // 5) a new session at 1080p: a 720p frame is scaled up, and a 4:3 one gets black bars.
        let source = new_source();
        let reader = reader_at(&source, 1920, 1080);
        let mid = flat_frame(1280, 720, 120);
        let (_, u, v) = feed_until(&mut writer, &reader, (1280, 720, &mid), (1920, 1080), 120.0);
        assert_eq!((u, v), (60, 90));
        let square = flat_frame(640, 480, 235);
        // The 1440x1080 picture box covers 3/4 of the frame; the bars are luma 16.
        let want = 235.0 * 0.75 + 16.0 * 0.25;
        feed_until(&mut writer, &reader, (640, 480, &square), (1920, 1080), want);
        drop(reader);
        let _ = source.Shutdown();
        let _ = GUID::zeroed();
    }
}
