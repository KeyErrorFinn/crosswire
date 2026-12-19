//! Times the video pipeline stages per frame (encode, decode, preview JPEG) on synthetic 720p frames.
use crosswire_core::video::{nv12_to_jpeg, test_pattern, VideoDecoder, VideoEncoder};
use std::time::Instant;

fn main() -> anyhow::Result<()> {
    let (w, h, n) = (1280u32, 720u32, 120u64);
    let mut enc = VideoEncoder::new(w, h, 30, 3_000_000)?;
    let mut dec = VideoDecoder::new()?;
    let mut frame = Vec::new();
    let (mut t_enc, mut t_dec, mut t_jpg, mut bytes) = (0f64, 0f64, 0f64, 0usize);
    for i in 0..n {
        test_pattern(w, h, i, &mut frame);
        let t = Instant::now();
        let ef = enc.encode(&frame)?;
        t_enc += t.elapsed().as_secs_f64();
        let Some(ef) = ef else { continue };
        bytes += ef.data.len();
        let data = ef.data.to_vec();
        let t = Instant::now();
        let df = dec.decode(&data)?;
        t_dec += t.elapsed().as_secs_f64();
        if let Some(df) = df {
            let t = Instant::now();
            let j = nv12_to_jpeg(df.width, df.height, df.nv12, 640, 70)?;
            t_jpg += t.elapsed().as_secs_f64();
            if i == 5 {
                println!("jpeg {} bytes", j.len());
            }
        }
    }
    let ms = |t: f64| t * 1000.0 / n as f64;
    println!(
        "per frame: encode {:.1} ms, decode {:.1} ms, preview jpeg {:.1} ms; {} kbit/s",
        ms(t_enc),
        ms(t_dec),
        ms(t_jpg),
        bytes * 8 / 4 / 1000
    );
    Ok(())
}
