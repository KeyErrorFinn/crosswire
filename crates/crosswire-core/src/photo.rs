//! Photos from the phone ("document camera"): the phone sends a JPEG; the PC saves it and puts the picture on
//! the clipboard, ready to paste into a document or a chat.
//!
//! Decoding uses Windows Imaging Component ([V] `IWICImagingFactory::CreateDecoderFromStream`,
//! `WICConvertBitmapSource` to 32bppBGRA); the clipboard gets a `CF_DIB` (a bottom-up 32-bit
//! `BITMAPINFOHEADER` followed by the pixels), which every Windows app that pastes pictures reads.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use windows::Win32::Foundation::{GlobalFree, HANDLE};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory, WICConvertBitmapSource,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_DIB;

/// Largest picture put on the clipboard (pixels).
const MAX_PIXELS: u64 = 64_000_000;

/// A decoded picture: 32-bit BGRA, top row first.
pub struct Bgra {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Decode a JPEG (or any picture format Windows knows) to BGRA.
pub fn decode(data: &[u8]) -> Result<Bgra> {
    // SAFETY: COM objects are used on this thread only; buffers are sized from the picture's own size.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).context("imaging")?;
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(data)?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .context("not a picture")?;
        let frame = decoder.GetFrame(0)?;
        let bgra = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, &frame)?;
        let (mut width, mut height) = (0u32, 0u32);
        bgra.GetSize(&mut width, &mut height)?;
        if width == 0 || height == 0 || width as u64 * height as u64 > MAX_PIXELS {
            bail!("the picture is {width} x {height}, too large");
        }
        let mut pixels = vec![0u8; width as usize * height as usize * 4];
        bgra.CopyPixels(std::ptr::null(), width * 4, &mut pixels)?;
        Ok(Bgra { width, height, pixels })
    }
}

/// A `CF_DIB` block for a picture: `BITMAPINFOHEADER` (40 bytes), then the rows bottom-up.
fn dib(img: &Bgra) -> Vec<u8> {
    let row = img.width as usize * 4;
    let mut out = Vec::with_capacity(40 + img.pixels.len());
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&(img.width as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&(img.height as i32).to_le_bytes()); // biHeight (positive: bottom-up)
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    out.extend_from_slice(&(img.pixels.len() as u32).to_le_bytes()); // biSizeImage
    out.extend_from_slice(&[0u8; 16]); // resolution, colours used, important colours
    for r in img.pixels.chunks_exact(row).rev() {
        out.extend_from_slice(r);
    }
    out
}

/// Put a picture on the clipboard, replacing what is there.
pub fn copy_to_clipboard(img: &Bgra) -> Result<()> {
    let block = dib(img);
    // SAFETY: the clipboard is opened and closed here; the memory is handed to the clipboard on success and
    // freed by us otherwise.
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, block.len()).context("memory")?;
        let p = GlobalLock(mem);
        if p.is_null() {
            let _ = GlobalFree(Some(mem));
            bail!("memory");
        }
        std::ptr::copy_nonoverlapping(block.as_ptr(), p.cast::<u8>(), block.len());
        let _ = GlobalUnlock(mem);
        // Another app may hold the clipboard for a moment.
        let mut opened = false;
        for _ in 0..10 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if !opened {
            let _ = GlobalFree(Some(mem));
            bail!("the clipboard is busy");
        }
        let _ = EmptyClipboard();
        let set = SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(mem.0)));
        let _ = CloseClipboard();
        if let Err(e) = set {
            let _ = GlobalFree(Some(mem));
            return Err(anyhow!("clipboard: {e}"));
        }
    }
    Ok(())
}

/// Local date and time for a file name, e.g. "2026-12-21 14.05.09".
pub fn local_stamp() -> String {
    // SAFETY: no arguments.
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}.{:02}.{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

/// Save a received JPEG as `Crosswire <date> <time>.jpg` in `dir` (made if needed); returns the path.
pub fn save(jpeg: &[u8], dir: &Path, stamp: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let mut path = dir.join(format!("Crosswire {stamp}.jpg"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("Crosswire {stamp} ({n}).jpg"));
        n += 1;
    }
    std::fs::write(&path, jpeg)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_a_jpeg_and_builds_a_dib() {
        // A 16 x 8 picture, left half red and right half blue.
        let mut rgb = Vec::new();
        for _ in 0..8 {
            for x in 0..16 {
                rgb.extend_from_slice(if x < 8 { &[255, 0, 0] } else { &[0, 0, 255] });
            }
        }
        let mut jpeg = Vec::new();
        jpeg_encoder::Encoder::new(&mut jpeg, 95)
            .encode(&rgb, 16, 8, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        let img = decode(&jpeg).unwrap();
        assert_eq!((img.width, img.height), (16, 8));
        // BGRA: the first pixel is red, the last one blue.
        let first = &img.pixels[..4];
        assert!(first[2] > 200 && first[0] < 60, "{first:?}");
        let last = &img.pixels[img.pixels.len() - 4..];
        assert!(last[0] > 200 && last[2] < 60, "{last:?}");
        let d = dib(&img);
        assert_eq!(d.len(), 40 + 16 * 8 * 4);
        assert_eq!(&d[..4], &40u32.to_le_bytes());
        assert!(decode(b"not a picture").is_err());
    }

    #[test]
    fn saving_never_overwrites() {
        let dir = std::env::temp_dir().join(format!("crosswire-photo-test-{}", std::process::id()));
        let a = save(b"one", &dir, "2026-01-02 03.04.05").unwrap();
        let b = save(b"two", &dir, "2026-01-02 03.04.05").unwrap();
        assert_ne!(a, b);
        assert_eq!(std::fs::read(&a).unwrap(), b"one");
        assert_eq!(std::fs::read(&b).unwrap(), b"two");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
