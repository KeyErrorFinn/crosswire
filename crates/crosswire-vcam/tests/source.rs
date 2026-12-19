//! Loads the media source in-process (no Frame Server, no admin) and reads it the way a camera
//! app would: through a Media Foundation source reader. Frames are fed through the real shared-memory section.

use std::time::{Duration, Instant};

use windows::core::{Interface, GUID};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, IClassFactory, COINIT_MULTITHREADED};

const W: u32 = 1280;
const H: u32 = 720;

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

/// Next frame's mean luma (sampled), or None on a gap.
fn read_luma(reader: &IMFSourceReader) -> Option<(f64, u8, u8)> {
    unsafe {
        let mut flags = 0u32;
        let mut sample: Option<IMFSample> = None;
        reader
            .ReadSample(
                MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                0,
                None,
                Some(&mut flags),
                None,
                Some(&mut sample),
            )
            .ok()?;
        let sample = sample?;
        let buf = sample.ConvertToContiguousBuffer().ok()?;
        let (mut p, mut max, mut cur) = (std::ptr::null_mut::<u8>(), 0u32, 0u32);
        buf.Lock(&mut p, Some(&mut max), Some(&mut cur)).ok()?;
        let data = std::slice::from_raw_parts(p, cur as usize);
        assert_eq!(data.len(), (W * H * 3 / 2) as usize, "wrong sample size");
        let luma = data[..(W * H) as usize]
            .iter()
            .step_by(101)
            .map(|&v| v as f64)
            .sum::<f64>()
            / ((W * H) as f64 / 101.0);
        let (u, v) = (data[(W * H) as usize], data[(W * H) as usize + 1]);
        buf.Unlock().ok()?;
        Some((luma, u, v))
    }
}

#[test]
fn source_serves_no_signal_then_fed_frames_through_a_source_reader() {
    unsafe {
        std::env::set_var("CROSSWIRE_VCAM_SHM", "Local\\CrosswireVcamTest");
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL).unwrap();

        // Create the source exactly as COM would after reading the registry.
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

        let reader = MFCreateSourceReaderFromMediaSource(&source, None).expect("source reader");
        let mt = MFCreateMediaType().unwrap();
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).unwrap();
        mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).unwrap();
        mt.SetUINT64(&MF_MT_FRAME_SIZE, pack(W, H)).unwrap();
        reader
            .SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &mt)
            .expect("NV12 type");

        // 1) nobody feeds the pipe: dark "no signal" picture.
        let t = Instant::now();
        let (luma, _, _) = read_luma(&reader).expect("no first sample");
        assert!(
            t.elapsed() < Duration::from_secs(3),
            "first frame took {:?}",
            t.elapsed()
        );
        assert!(
            (luma - 40.0).abs() < 2.0,
            "expected the no-signal picture, got luma {luma}"
        );

        // 2) feed bright frames through the real shared-memory section; they must come out of the reader.
        use std::sync::atomic::{AtomicU32, Ordering};
        use windows::core::w;
        use windows::Win32::System::Memory::{MapViewOfFile, OpenFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE};
        let h = OpenFileMappingW(
            (FILE_MAP_READ | FILE_MAP_WRITE).0,
            false,
            w!("Local\\CrosswireVcamTest"),
        )
        .expect("section should exist once the source ran");
        let view = MapViewOfFile(h, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, 32 + (W * H * 3 / 2) as usize);
        let base = view.Value as *mut u8;
        let word = |i: usize| &*(base.add(i * 4) as *const AtomicU32);
        let mut frame = vec![0u8; (W * H * 3 / 2) as usize];
        frame[..(W * H) as usize].fill(200);
        for i in 0..(W * H / 4) as usize {
            frame[(W * H) as usize + i * 2] = 60;
            frame[(W * H) as usize + i * 2 + 1] = 90;
        }
        let mut seq = 0u32;
        let mut feed = || {
            seq += 2;
            word(1).store(seq - 1, Ordering::Release);
            word(0).store(0x4356_5743, Ordering::Relaxed);
            word(2).store(W, Ordering::Relaxed);
            word(3).store(H, Ordering::Relaxed);
            std::ptr::copy_nonoverlapping(frame.as_ptr(), base.add(32), frame.len());
            word(1).store(seq, Ordering::Release);
        };
        assert!(word(4).load(Ordering::Relaxed) > 0, "the source should count its reads");

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = None;
        while Instant::now() < deadline {
            feed();
            if let Some((luma, u, v)) = read_luma(&reader) {
                if luma > 150.0 {
                    seen = Some((luma, u, v));
                    break;
                }
            }
        }
        let (luma, u, v) = seen.expect("fed frames never reached the reader");
        assert!((luma - 200.0).abs() < 2.0, "luma {luma}");
        assert_eq!((u, v), (60, 90), "chroma planes mixed up");

        // 3) sustained rate: ~30 fps while feeding.
        let start = Instant::now();
        let mut n = 0;
        while start.elapsed() < Duration::from_secs(2) {
            feed();
            if read_luma(&reader).is_some() {
                n += 1;
            }
        }
        println!("{n} frames in 2 s");
        assert!((40..=75).contains(&n), "frame rate off: {n} frames in 2 s");

        drop(reader);
        let _ = source.Shutdown();
        let _ = GUID::zeroed();
    }
}
