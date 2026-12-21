//! Times the video pipeline stages per frame (encode, decode, preview JPEG) on synthetic frames, at 720p
//! and 1080p, with the graphics card's encoder (if there is one) and the software encoder.
use crosswire_core::video::{nv12_to_jpeg, test_pattern, VideoDecoder, VideoEncoder};
use std::time::Instant;

fn bench(w: u32, h: u32, bitrate: u32, software: bool) -> anyhow::Result<()> {
    let n = 120u64;
    let mut enc = if software {
        VideoEncoder::software(w, h, 30, bitrate)?
    } else {
        VideoEncoder::new(w, h, 30, bitrate)?
    };
    let mut dec = VideoDecoder::new()?;
    let mut frame = Vec::new();
    let (mut t_enc, mut t_dec, mut t_jpg, mut bytes, mut shown) = (0f64, 0f64, 0f64, 0usize, 0u32);
    for i in 0..n {
        test_pattern(w, h, i, &mut frame);
        let t = Instant::now();
        let coded = enc.encode(&frame)?;
        t_enc += t.elapsed().as_secs_f64();
        for ef in coded {
            bytes += ef.data.len();
            let t = Instant::now();
            let df = dec.decode(&ef.data)?;
            t_dec += t.elapsed().as_secs_f64();
            if let Some(df) = df {
                shown += 1;
                let t = Instant::now();
                nv12_to_jpeg(df.width, df.height, df.nv12, 640, 70)?;
                t_jpg += t.elapsed().as_secs_f64();
            }
        }
    }
    let ms = |t: f64| t * 1000.0 / n as f64;
    println!(
        "{w}x{h} {:>13}: encode {:.1} ms, decode {:.1} ms, preview jpeg {:.1} ms; {shown}/{n} decoded, {} kbit/s",
        enc.kind(),
        ms(t_enc),
        ms(t_dec),
        ms(t_jpg),
        bytes * 8 / 4 / 1000
    );
    Ok(())
}

fn main() -> anyhow::Result<()> {
    for (w, h, bitrate) in [(1280, 720, 5_000_000), (1920, 1080, 8_000_000)] {
        bench(w, h, bitrate, false)?;
        bench(w, h, bitrate, true)?;
    }
    Ok(())
}
