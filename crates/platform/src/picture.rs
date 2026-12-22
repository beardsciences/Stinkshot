//! Loading any picture file Windows can read. PNG, JPEG and WebP are read by Stinkshot
//! itself; the rest (BMP, GIF, TIFF, ICO, and HEIC, AVIF or JPEG XL with their Store
//! extension installed) through the Windows Imaging Component.

use std::path::Path;

use anyhow::{Context, ensure};
use stinkshot_core::Rgba;
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatHeif, GUID_WICPixelFormat32bppRGBA,
    IWICBitmapFrameDecode, IWICBitmapSource, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapPaletteTypeCustom, WICBitmapTransformFlipHorizontal, WICBitmapTransformFlipVertical,
    WICBitmapTransformOptions, WICBitmapTransformRotate0, WICBitmapTransformRotate90,
    WICBitmapTransformRotate180, WICBitmapTransformRotate270, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PropVariantClear, PropVariantToUInt16,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::{HSTRING, w};

/// `load` reads every picture format Windows knows.
pub const SUPPORTED: bool = true;

/// Load a picture file, the right way up. An animation gives its first frame, an icon its
/// largest picture. Call from a worker thread.
pub fn load(path: &Path) -> anyhow::Result<Rgba> {
    match Rgba::load(path) {
        Ok(img) => Ok(img),
        // Not a file at all: Windows would only say the same with other words.
        Err(e) if !path.is_file() => Err(e),
        Err(own) => load_wic(path).with_context(|| format!("Stinkshot's own reader: {own:#}")),
    }
}

fn load_wic(path: &Path) -> anyhow::Result<Rgba> {
    crate::util::ensure_com();
    // SAFETY: this thread has a COM apartment (the line above); the calls get valid pointers, and
    // `CopyPixels` a buffer of the size it is told.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .context("Windows Imaging Component")?;
        let decoder = factory
            .CreateDecoderFromFilename(
                &HSTRING::from(path.as_os_str()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .context("not a picture Windows can read")?;
        let frame = largest_frame(&decoder)?;
        // A HEIC file's own rotation is applied by its decoder; its EXIF note repeats it.
        let turn = if decoder.GetContainerFormat()? == GUID_ContainerFormatHeif {
            WICBitmapTransformRotate0
        } else {
            orientation(&frame)
        };
        let convert = factory.CreateFormatConverter()?;
        convert.Initialize(
            &frame,
            &GUID_WICPixelFormat32bppRGBA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let source: IWICBitmapSource = if turn == WICBitmapTransformRotate0 {
            windows::core::Interface::cast(&convert)?
        } else {
            // Turning reads the picture column by column: from memory, not from the decoder.
            let whole = factory.CreateBitmapFromSource(
                &convert,
                windows::Win32::Graphics::Imaging::WICBitmapCacheOnLoad,
            )?;
            let rotator = factory.CreateBitmapFlipRotator()?;
            rotator.Initialize(&whole, turn)?;
            windows::core::Interface::cast(&rotator)?
        };
        let (mut w, mut h) = (0, 0);
        source.GetSize(&mut w, &mut h)?;
        let bytes = u64::from(w) * u64::from(h) * 4;
        ensure!(bytes > 0, "the picture is empty");
        ensure!(
            bytes < u64::from(u32::MAX),
            "the picture is too large ({w} x {h})"
        );
        let mut img = Rgba::new(w, h);
        source
            .CopyPixels(std::ptr::null(), w * 4, &mut img.data)
            .context("read the picture")?;
        Ok(img)
    }
}

/// The frame with the most pixels: icons hold one picture in several sizes, and the pages of
/// a TIFF or the frames of an animation all have the same size, where the first one wins.
unsafe fn largest_frame(
    decoder: &windows::Win32::Graphics::Imaging::IWICBitmapDecoder,
) -> anyhow::Result<IWICBitmapFrameDecode> {
    // SAFETY: plain COM getters on a live decoder.
    unsafe {
        let mut best = decoder.GetFrame(0).context("the picture has no frame")?;
        let size = |f: &IWICBitmapFrameDecode| {
            let (mut w, mut h) = (0, 0);
            f.GetSize(&mut w, &mut h)
                .map_or(0, |()| u64::from(w) * u64::from(h))
        };
        // An animation can have thousands of frames, an icon has a dozen.
        for i in 1..decoder.GetFrameCount().unwrap_or(1).min(64) {
            if let Ok(f) = decoder.GetFrame(i)
                && size(&f) > size(&best)
            {
                best = f;
            }
        }
        Ok(best)
    }
}

/// How to turn `frame` so it is the right way up (the EXIF orientation, 1 to 8).
unsafe fn orientation(frame: &IWICBitmapFrameDecode) -> WICBitmapTransformOptions {
    // SAFETY: `value` is a valid empty PROPVARIANT, cleared after its one use.
    let note = unsafe {
        frame.GetMetadataQueryReader().ok().and_then(|meta| {
            let mut value = PROPVARIANT::default();
            meta.GetMetadataByName(w!("System.Photo.Orientation"), &mut value)
                .ok()?;
            let n = PropVariantToUInt16(&value).ok();
            let _ = PropVariantClear(&mut value);
            n
        })
    };
    transform_for(note.unwrap_or(1))
}

fn transform_for(orientation: u16) -> WICBitmapTransformOptions {
    let and = |a: WICBitmapTransformOptions, b: WICBitmapTransformOptions| {
        WICBitmapTransformOptions(a.0 | b.0)
    };
    match orientation {
        2 => WICBitmapTransformFlipHorizontal,
        3 => WICBitmapTransformRotate180,
        4 => WICBitmapTransformFlipVertical,
        5 => and(
            WICBitmapTransformRotate270,
            WICBitmapTransformFlipHorizontal,
        ),
        6 => WICBitmapTransformRotate90,
        7 => and(WICBitmapTransformRotate90, WICBitmapTransformFlipHorizontal),
        8 => WICBitmapTransformRotate270,
        _ => WICBitmapTransformRotate0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2 x 1 bitmap (red, blue) as a BMP file: a format only Windows reads.
    fn bmp() -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(b"BM");
        b.extend_from_slice(&(54u32 + 8).to_le_bytes());
        b.extend_from_slice(&[0; 4]);
        b.extend_from_slice(&54u32.to_le_bytes());
        b.extend_from_slice(&40u32.to_le_bytes());
        b.extend_from_slice(&2i32.to_le_bytes());
        b.extend_from_slice(&1i32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&24u16.to_le_bytes());
        b.extend_from_slice(&[0; 24]);
        b.extend_from_slice(&[0, 0, 255, 255, 0, 0, 0, 0]);
        b
    }

    #[test]
    fn windows_reads_what_stinkshot_does_not() {
        let dir = std::env::temp_dir().join(format!("stinkshot-picture-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("two pixels \u{e9}.bmp");
        std::fs::write(&file, bmp()).unwrap();
        let img = load(&file).unwrap();
        assert_eq!((img.width, img.height), (2, 1));
        assert_eq!(img.data, [255, 0, 0, 255, 0, 0, 255, 255]);

        let png = dir.join("own.png");
        std::fs::write(&png, img.to_png().unwrap()).unwrap();
        assert_eq!(load(&png).unwrap().data, img.data);

        let text = dir.join("not a picture.png");
        std::fs::write(&text, "hello").unwrap();
        assert!(load(&text).is_err());
        assert!(load(&dir.join("missing.png")).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_turned_photo_is_turned_back() {
        assert_eq!(transform_for(1), WICBitmapTransformRotate0);
        assert_eq!(transform_for(6), WICBitmapTransformRotate90);
        assert_eq!(transform_for(8), WICBitmapTransformRotate270);
        assert_eq!(transform_for(99), WICBitmapTransformRotate0);
    }
}
