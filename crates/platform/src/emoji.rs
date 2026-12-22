//! Drawing emoji in color, for the editor's stamps. DirectWrite knows the color glyphs and
//! the joined ones (skin tones, families, flags); both DLLs are loaded on first use, so they
//! cost nothing at startup.

use std::ffi::c_void;

use anyhow::{Context, ensure};
use stinkshot_core::{PxRect, Rgba};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_FACTORY_OPTIONS,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, ID2D1Factory,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_MEASURING_MODE_NATURAL, DWRITE_WORD_WRAPPING_NO_WRAP,
    IDWriteFactory,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapCacheOnLoad,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::{GUID, HRESULT, HSTRING, Interface, s, w};

use crate::util::system_fn;

/// Emoji can be drawn.
pub const SUPPORTED: bool = true;

type CreateD2d = unsafe extern "system" fn(
    i32,
    *const GUID,
    *const D2D1_FACTORY_OPTIONS,
    *mut *mut c_void,
) -> HRESULT;
type CreateDWrite = unsafe extern "system" fn(i32, *const GUID, *mut *mut c_void) -> HRESULT;

/// Draws emoji. Belongs to the thread that made it.
pub struct EmojiPainter {
    wic: IWICImagingFactory,
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
}

impl EmojiPainter {
    pub fn new() -> anyhow::Result<Self> {
        crate::util::ensure_com();
        let create_d2d = system_fn(w!("d2d1.dll"), s!("D2D1CreateFactory")).context("Direct2D")?;
        let create_dwrite =
            system_fn(w!("dwrite.dll"), s!("DWriteCreateFactory")).context("DirectWrite")?;
        // SAFETY: the two addresses are the documented functions with these signatures; each
        // writes one interface pointer of the type asked for, checked before it is used. This
        // thread has a COM apartment (above).
        unsafe {
            let create_d2d: CreateD2d = std::mem::transmute(create_d2d);
            let create_dwrite: CreateDWrite = std::mem::transmute(create_dwrite);
            let mut d2d: Option<ID2D1Factory> = None;
            create_d2d(
                D2D1_FACTORY_TYPE_SINGLE_THREADED.0,
                &ID2D1Factory::IID,
                std::ptr::null(),
                (&raw mut d2d).cast(),
            )
            .ok()?;
            let mut dwrite: Option<IDWriteFactory> = None;
            create_dwrite(
                DWRITE_FACTORY_TYPE_SHARED.0,
                &IDWriteFactory::IID,
                (&raw mut dwrite).cast(),
            )
            .ok()?;
            Ok(Self {
                wic: CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                    .context("Windows Imaging Component")?,
                d2d: d2d.context("Direct2D")?,
                dwrite: dwrite.context("DirectWrite")?,
            })
        }
    }

    /// `text` in color, about `size` px high, cut to what it shows. Fails when nothing shows.
    pub fn paint(&self, text: &str, size: u32) -> anyhow::Result<Rgba> {
        let size = size.clamp(8, 1024);
        let text: Vec<u16> = text.encode_utf16().take(64).collect();
        ensure!(!text.is_empty(), "no text");
        // Room for glyphs that are wider than the em, and for a few in a row.
        let (w, h) = ((size * 2).min(4096) * wide(&text), size * 2);
        // SAFETY: the calls get valid pointers for their duration, and `CopyPixels` a buffer
        // of the size it is told.
        let mut img = unsafe {
            let bitmap = self.wic.CreateBitmap(
                w,
                h,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnLoad,
            )?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                // One unit is one pixel.
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            let target = self.d2d.CreateWicBitmapRenderTarget(&bitmap, &props)?;
            let format = self.dwrite.CreateTextFormat(
                w!("Segoe UI Emoji"),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size as f32,
                &HSTRING::new(),
            )?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            // The color of the characters that have none of their own.
            let ink = D2D1_COLOR_F {
                r: 0.1,
                g: 0.1,
                b: 0.1,
                a: 1.0,
            };
            let brush = target.CreateSolidColorBrush(&ink, None)?;
            let area = D2D_RECT_F {
                left: size as f32 * 0.25,
                top: size as f32 * 0.25,
                right: w as f32,
                bottom: h as f32,
            };
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            target.BeginDraw();
            target.Clear(None);
            target.DrawText(
                &text,
                &format,
                &area,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                DWRITE_MEASURING_MODE_NATURAL,
            );
            target.EndDraw(None, None)?;
            let mut img = Rgba::new(w, h);
            bitmap.CopyPixels(std::ptr::null(), w * 4, &mut img.data)?;
            img
        };
        // Premultiplied BGRA to straight RGBA.
        for p in img.data.as_chunks_mut::<4>().0 {
            let a = u32::from(p[3]);
            let straight = |v: u8| {
                (u32::from(v) * 255 + a / 2)
                    .checked_div(a)
                    .map_or(0, |v| v.min(255) as u8)
            };
            (p[0], p[1], p[2]) = (straight(p[2]), straight(p[1]), straight(p[0]));
        }
        let shown = shown_part(&img).context("nothing to show for this character")?;
        Ok(img.crop(shown))
    }
}

/// How many squares of room a text needs: one, or more for several emoji in a row.
fn wide(text: &[u16]) -> u32 {
    (text.len() as u32).div_ceil(12).min(4)
}

/// The smallest rectangle that holds every pixel that is not see-through.
fn shown_part(img: &Rgba) -> Option<PxRect> {
    let (mut x0, mut y0, mut x1, mut y1) = (img.width, img.height, 0, 0);
    for (i, p) in img.data.as_chunks::<4>().0.iter().enumerate() {
        if p[3] > 8 {
            let (x, y) = (i as u32 % img.width, i as u32 / img.width);
            (x0, y0) = (x0.min(x), y0.min(y));
            (x1, y1) = (x1.max(x + 1), y1.max(y + 1));
        }
    }
    (x1 > x0).then(|| PxRect::new(x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emoji_come_out_in_color_and_cut_to_size() {
        let painter = EmojiPainter::new().unwrap();
        // A plain one, one that needs its variation selector, a joined one, a keycap.
        for text in [
            "\u{1f600}",
            "\u{26a0}\u{fe0f}",
            "\u{1f469}\u{200d}\u{1f4bb}",
            "1\u{fe0f}\u{20e3}",
        ] {
            let img = painter.paint(text, 128).unwrap();
            let (w, h) = (img.width, img.height);
            assert!(
                (70..=200).contains(&w) && (70..=200).contains(&h),
                "{text}: {w} x {h}"
            );
            let colorful = img
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[3] == 255 && p[0].abs_diff(p[2]) > 60)
                .count();
            assert!(colorful > 200, "{text} is not in color");
            assert_eq!(
                shown_part(&img),
                Some(img.bounds()),
                "{text} has an empty edge"
            );
            // The corners of a round shape are see-through.
            assert!(
                img.data.as_chunks::<4>().0.iter().any(|p| p[3] == 0),
                "{text}"
            );
        }
        assert!(painter.paint("", 64).is_err());
        assert!(painter.paint(" ", 64).is_err());
    }
}
