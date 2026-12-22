//! Owned RGBA8 bitmap plus encode/decode helpers.

use std::path::Path;

use ::image::ImageDecoder;
use anyhow::Context;

use crate::geom::PxRect;

/// Straight-alpha RGBA8, row-major, tightly packed.
#[derive(Clone, PartialEq, Eq)]
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl std::fmt::Debug for Rgba {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Rgba({}x{})", self.width, self.height)
    }
}

/// Output encodings offered to the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    #[default]
    Png,
    Jpeg,
    Webp,
}

impl ImageFormat {
    pub fn extension(&self) -> &'static str {
        match self {
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpg",
            ImageFormat::Webp => "webp",
        }
    }

    /// Largest width or height the format can store (None: no practical limit).
    pub fn max_side(&self) -> Option<u32> {
        match self {
            ImageFormat::Png => None,
            ImageFormat::Jpeg => Some(65_535),
            ImageFormat::Webp => Some(16_383),
        }
    }

    /// This format, or PNG when a `width` x `height` picture is too large for it (a long
    /// scrolling capture as WebP). PNG is lossless and has no such limit.
    pub fn for_size(self, width: u32, height: u32) -> ImageFormat {
        match self.max_side() {
            Some(max) if width > max || height > max => ImageFormat::Png,
            _ => self,
        }
    }
}

impl Rgba {
    /// Fully transparent image.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            data: vec![0; (width as usize) * (height as usize) * 4],
        }
    }
    pub fn filled(width: u32, height: u32, rgba: [u8; 4]) -> Self {
        let mut img = Self::new(width, height);
        for px in img.data.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&rgba);
        }
        img
    }
    pub fn from_raw(width: u32, height: u32, data: Vec<u8>) -> Self {
        assert_eq!(
            data.len(),
            width as usize * height as usize * 4,
            "Rgba::from_raw size mismatch"
        );
        Self {
            width,
            height,
            data,
        }
    }
    pub fn bounds(&self) -> PxRect {
        PxRect::new(0, 0, self.width as i32, self.height as i32)
    }
    #[inline]
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        [
            self.data[i],
            self.data[i + 1],
            self.data[i + 2],
            self.data[i + 3],
        ]
    }
    #[inline]
    pub fn set_pixel(&mut self, x: u32, y: u32, v: [u8; 4]) {
        let i = ((y * self.width + x) * 4) as usize;
        self.data[i..i + 4].copy_from_slice(&v);
    }
    /// Copy of `rect` clipped to the image. Returns an empty image if no overlap.
    pub fn crop(&self, rect: PxRect) -> Rgba {
        let Some(r) = rect.intersect(&self.bounds()) else {
            return Rgba::new(0, 0);
        };
        let mut out = Rgba::new(r.w as u32, r.h as u32);
        let row = r.w as usize * 4;
        for y in 0..r.h as usize {
            let src = ((r.y as usize + y) * self.width as usize + r.x as usize) * 4;
            out.data[y * row..(y + 1) * row].copy_from_slice(&self.data[src..src + row]);
        }
        out
    }
    /// Copy `src` onto self at (x, y) without blending (overwrites), clipped.
    pub fn blit(&mut self, src: &Rgba, x: i32, y: i32) {
        let dst_r = PxRect::new(x, y, src.width as i32, src.height as i32);
        let Some(r) = dst_r.intersect(&self.bounds()) else {
            return;
        };
        let row = r.w as usize * 4;
        for yy in 0..r.h {
            let sy = (r.y - y + yy) as usize;
            let sx = (r.x - x) as usize;
            let s = (sy * src.width as usize + sx) * 4;
            let d = ((r.y + yy) as usize * self.width as usize + r.x as usize) * 4;
            self.data[d..d + row].copy_from_slice(&src.data[s..s + row]);
        }
    }
    pub fn encode(&self, format: ImageFormat, jpeg_quality: u8) -> anyhow::Result<Vec<u8>> {
        use ::image::ExtendedColorType;
        use ::image::ImageEncoder;
        if self.width == 0 || self.height == 0 {
            anyhow::bail!("cannot encode an empty image");
        }
        anyhow::ensure!(
            self.data.len() == self.width as usize * self.height as usize * 4,
            "image buffer size does not match its dimensions"
        );
        let mut buf: Vec<u8> = Vec::with_capacity(self.data.len() / 3);
        match format {
            ImageFormat::Png => {
                // `Fast` is the png crate's fdeflate path. On real 3840x2160 screenshots it
                // encodes in about 0.12 s against 1.8 s for `Default` (zlib level 6), for
                // files about 17 % larger (measured Nov 7 2026, `examples/encode_bench`).
                // Adaptive filtering keeps the size close: `Up` alone was faster but 40 %
                // larger than `Default`.
                let enc = ::image::codecs::png::PngEncoder::new_with_quality(
                    &mut buf,
                    ::image::codecs::png::CompressionType::Fast,
                    ::image::codecs::png::FilterType::Adaptive,
                );
                // Screenshots are almost always opaque: without the alpha channel there is a
                // quarter less to filter and deflate, and the file is about 10 % smaller
                // (measured Nov 8 2026, docs/notes/core.md). The app re-compresses saved
                // files further in the background (`png_opt`).
                if self.data.as_chunks::<4>().0.iter().all(|p| p[3] == 255) {
                    let mut rgb =
                        Vec::with_capacity(self.width as usize * self.height as usize * 3);
                    for p in self.data.as_chunks::<4>().0 {
                        rgb.extend_from_slice(&p[..3]);
                    }
                    enc.write_image(&rgb, self.width, self.height, ExtendedColorType::Rgb8)
                        .context("PNG encode failed")?;
                } else {
                    enc.write_image(
                        &self.data,
                        self.width,
                        self.height,
                        ExtendedColorType::Rgba8,
                    )
                    .context("PNG encode failed")?;
                }
            }
            ImageFormat::Jpeg => {
                // JPEG has no alpha: composite over white.
                let rgb = self.over_white();
                let q = jpeg_quality.clamp(1, 100);
                let enc = ::image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, q);
                enc.write_image(&rgb, self.width, self.height, ExtendedColorType::Rgb8)
                    .context("JPEG encode failed")?;
            }
            ImageFormat::Webp => {
                // The pure-Rust encoder is lossless only, which suits screenshots.
                let enc = ::image::codecs::webp::WebPEncoder::new_lossless(&mut buf);
                enc.write_image(
                    &self.data,
                    self.width,
                    self.height,
                    ExtendedColorType::Rgba8,
                )
                .context("WebP encode failed")?;
            }
        }
        Ok(buf)
    }
    /// A pixel as it looks on white.
    pub fn on_white([r, g, b, a]: [u8; 4]) -> [u8; 3] {
        let a = a as u32;
        [r, g, b].map(|c| ((c as u32 * a + 255 * (255 - a) + 127) / 255) as u8)
    }
    /// The picture on white, as RGB rows.
    pub fn over_white(&self) -> Vec<u8> {
        let mut rgb = Vec::with_capacity(self.width as usize * self.height as usize * 3);
        for px in self.data.as_chunks::<4>().0 {
            rgb.extend_from_slice(&Self::on_white(*px));
        }
        rgb
    }
    pub fn to_png(&self) -> anyhow::Result<Vec<u8>> {
        self.encode(ImageFormat::Png, 90)
    }
    /// Encode and write atomically (temp file + rename).
    pub fn save(&self, path: &Path, format: ImageFormat, jpeg_quality: u8) -> anyhow::Result<()> {
        let bytes = self.encode(format, jpeg_quality)?;
        write_atomic(path, &bytes)
    }
    pub fn load(path: &Path) -> anyhow::Result<Rgba> {
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        Self::decode(&bytes).with_context(|| format!("decoding {}", path.display()))
    }
    pub fn decode(bytes: &[u8]) -> anyhow::Result<Rgba> {
        let mut reader = ::image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .context("image decode failed")?;
        reader.limits(decode_limits());
        let mut decoder = reader.into_decoder().context("image decode failed")?;
        // Phones store a photo as the sensor saw it and note which way up it goes.
        let way_up = decoder.orientation().ok();
        let mut img =
            ::image::DynamicImage::from_decoder(decoder).context("image decode failed")?;
        if let Some(way_up) = way_up {
            img.apply_orientation(way_up);
        }
        let img = img.into_rgba8();
        let (w, h) = img.dimensions();
        Ok(Rgba {
            width: w,
            height: h,
            data: img.into_raw(),
        })
    }
    /// `thumbnail` for a card of that shape that shows the top of a taller picture: the rest
    /// is cut off first, or a long page would become a strip a few pixels wide.
    pub fn card_thumbnail(&self, max_w: u32, max_h: u32) -> Rgba {
        let shown = (self.width as u64 * max_h as u64).div_ceil(max_w.max(1) as u64);
        if shown == 0 || shown >= self.height as u64 {
            return self.thumbnail(max_w, max_h);
        }
        self.crop(PxRect::new(0, 0, self.width as i32, shown as i32))
            .thumbnail(max_w, max_h)
    }
    /// High-quality downscale preserving aspect so the result fits in max_w x max_h.
    /// Never upscales: an image that already fits is returned unchanged.
    pub fn thumbnail(&self, max_w: u32, max_h: u32) -> Rgba {
        if self.width == 0 || self.height == 0 || max_w == 0 || max_h == 0 {
            return Rgba::new(0, 0);
        }
        if self.width <= max_w && self.height <= max_h {
            return self.clone();
        }
        let scale = (max_w as f64 / self.width as f64).min(max_h as f64 / self.height as f64);
        let nw = ((self.width as f64 * scale).round() as u32).clamp(1, max_w);
        let nh = ((self.height as f64 * scale).round() as u32).clamp(1, max_h);
        // Resample premultiplied so transparent pixels do not bleed their color.
        let has_alpha = self.data.as_chunks::<4>().0.iter().any(|p| p[3] != 255);
        // Lanczos over a whole screenshot is slow (75 ms for 3840x2160, 144 ms for
        // 6400x2160, measured Nov 7 2026), so a big reduction first averages k x k blocks,
        // keeping at least twice the target size for the Lanczos pass.
        let k = ((self.width / nw).min(self.height / nh) / 2) as usize;
        let (data, sw, sh) = if k >= 2 {
            box_reduce(
                &self.data,
                self.width as usize,
                self.height as usize,
                k,
                has_alpha,
            )
        } else {
            let mut data = self.data.clone();
            if has_alpha {
                premultiply(&mut data);
            }
            (data, self.width, self.height)
        };
        let Some(buf) = ::image::RgbaImage::from_raw(sw, sh, data) else {
            return Rgba::new(0, 0);
        };
        let out = ::image::imageops::resize(&buf, nw, nh, ::image::imageops::FilterType::Lanczos3);
        let mut data = out.into_raw();
        if has_alpha {
            unpremultiply(&mut data);
        }
        Rgba {
            width: nw,
            height: nh,
            data,
        }
    }
}

/// RGBA8 colors weighted by their alpha.
pub(crate) fn premultiply(data: &mut [u8]) {
    for p in data.as_chunks_mut::<4>().0 {
        let a = p[3] as u32;
        for c in &mut p[..3] {
            *c = ((*c as u32 * a + 127) / 255) as u8;
        }
    }
}

/// `premultiply` taken back.
pub(crate) fn unpremultiply(data: &mut [u8]) {
    for p in data.as_chunks_mut::<4>().0 {
        match p[3] as u32 {
            0 => p[..3].fill(0),
            a => {
                for c in &mut p[..3] {
                    *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
    }
}

/// Decoder limits for the app's own pictures. The image crate stops at 512 MiB of pixels by
/// default, which a long scrolling capture exceeds (3840 x 60000 is 880 MiB): it would save
/// and then never open again.
pub fn decode_limits() -> ::image::Limits {
    let mut limits = ::image::Limits::default();
    limits.max_alloc = Some(4 * 1024 * 1024 * 1024);
    limits
}

impl Rgba {
    /// `k` x `k` blocks averaged into one premultiplied pixel each (a last block that is not
    /// full averages what it has): (pixels, width, height).
    pub(crate) fn block_average(&self, k: usize) -> (Vec<u8>, u32, u32) {
        let has_alpha = self.data.as_chunks::<4>().0.iter().any(|p| p[3] != 255);
        box_reduce(
            &self.data,
            self.width as usize,
            self.height as usize,
            k.max(1),
            has_alpha,
        )
    }
}

/// Average `k` x `k` blocks of a `w` x `h` RGBA8 image (edge blocks average the pixels they
/// have). With `premultiply`, colors are weighted by alpha, so the result is premultiplied.
fn box_reduce(data: &[u8], w: usize, h: usize, k: usize, premultiply: bool) -> (Vec<u8>, u32, u32) {
    let (ow, oh) = (w.div_ceil(k), h.div_ceil(k));
    let mut out = vec![0u8; ow * oh * 4];
    let mut sums = vec![0u32; ow * 4];
    for oy in 0..oh {
        sums.fill(0);
        let rows = (oy * k)..((oy + 1) * k).min(h);
        let nrows = rows.len() as u32;
        for y in rows {
            let row = &data[y * w * 4..(y + 1) * w * 4];
            for (x, p) in row.as_chunks::<4>().0.iter().enumerate() {
                let s = &mut sums[(x / k) * 4..][..4];
                if premultiply {
                    let a = p[3] as u32;
                    s[0] += (p[0] as u32 * a + 127) / 255;
                    s[1] += (p[1] as u32 * a + 127) / 255;
                    s[2] += (p[2] as u32 * a + 127) / 255;
                    s[3] += a;
                } else {
                    s[0] += p[0] as u32;
                    s[1] += p[1] as u32;
                    s[2] += p[2] as u32;
                    s[3] += p[3] as u32;
                }
            }
        }
        for ox in 0..ow {
            let n = ((ox + 1) * k).min(w) - ox * k;
            let count = n as u32 * nrows;
            let d = &mut out[(oy * ow + ox) * 4..][..4];
            for c in 0..4 {
                d[c] = ((sums[ox * 4 + c] + count / 2) / count) as u8;
            }
        }
    }
    (out, ow as u32, oh as u32)
}

/// Write `bytes` to `path` atomically: create the parent folder, write a sibling temp
/// file, then rename over the destination.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let mut tmp_name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    // Unique per call: two writers of one file must not share a temp file.
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    tmp_name.push(format!(".tmp{}-{seq}", std::process::id()));
    let tmp = path.with_file_name(tmp_name);
    let result = (|| -> anyhow::Result<()> {
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp)
                .with_context(|| format!("creating {}", tmp.display()))?;
            f.write_all(bytes)?;
            f.sync_all().ok();
        }
        std::fs::rename(&tmp, path).with_context(|| format!("renaming into {}", path.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_too_large_for_the_format_falls_back_to_png() {
        assert_eq!(ImageFormat::Webp.for_size(1920, 16_383), ImageFormat::Webp);
        assert_eq!(ImageFormat::Webp.for_size(1920, 16_384), ImageFormat::Png);
        assert_eq!(ImageFormat::Webp.for_size(16_384, 10), ImageFormat::Png);
        assert_eq!(ImageFormat::Jpeg.for_size(1920, 16_384), ImageFormat::Jpeg);
        assert_eq!(ImageFormat::Jpeg.for_size(1920, 65_536), ImageFormat::Png);
        assert_eq!(ImageFormat::Png.for_size(1920, 100_000), ImageFormat::Png);
        // The largest side the WebP encoder is trusted with really encodes.
        let tall = Rgba::filled(2, 16_383, [10, 20, 30, 255]);
        assert!(tall.encode(ImageFormat::Webp, 90).is_ok());
    }

    fn gradient(w: u32, h: u32) -> Rgba {
        let mut img = Rgba::new(w, h);
        for y in 0..h {
            for x in 0..w {
                img.set_pixel(
                    x,
                    y,
                    [
                        (x * 255 / w.max(1)) as u8,
                        (y * 255 / h.max(1)) as u8,
                        90,
                        255,
                    ],
                );
            }
        }
        img
    }

    #[test]
    fn a_tall_picture_shows_its_top_on_a_card() {
        // Red on top, blue below what a 320 x 200 card shows of it.
        let mut page = Rgba::filled(640, 4000, [200, 0, 0, 255]);
        for y in 400..4000 {
            for x in 0..640 {
                page.set_pixel(x, y, [0, 0, 200, 255]);
            }
        }
        let card = page.card_thumbnail(320, 200);
        assert_eq!((card.width, card.height), (320, 200));
        assert!(card.pixel(160, 190)[0] > 190 && card.pixel(160, 190)[2] < 10);
        // Anything that fits is scaled whole.
        let wide = gradient(640, 300).card_thumbnail(320, 200);
        assert_eq!((wide.width, wide.height), (320, 150));
        assert_eq!(gradient(30, 10).card_thumbnail(320, 200).width, 30);
    }

    #[test]
    fn png_round_trip_is_exact() {
        let img = gradient(37, 23);
        let back = Rgba::decode(&img.to_png().unwrap()).unwrap();
        assert_eq!(img, back);
    }

    #[test]
    fn png_keeps_alpha() {
        let mut img = Rgba::new(4, 4);
        img.set_pixel(1, 1, [10, 20, 30, 77]);
        let back = Rgba::decode(&img.to_png().unwrap()).unwrap();
        assert_eq!(back.pixel(1, 1), [10, 20, 30, 77]);
        assert_eq!(back.pixel(0, 0)[3], 0);
    }

    #[test]
    fn webp_is_lossless() {
        let img = gradient(20, 20);
        let bytes = img.encode(ImageFormat::Webp, 90).unwrap();
        assert_eq!(Rgba::decode(&bytes).unwrap(), img);
    }

    #[test]
    fn jpeg_round_trip_is_close_and_flattens_alpha() {
        let img = Rgba::filled(16, 16, [200, 60, 60, 255]);
        let back = Rgba::decode(&img.encode(ImageFormat::Jpeg, 95).unwrap()).unwrap();
        let p = back.pixel(8, 8);
        assert!((p[0] as i32 - 200).abs() < 6 && (p[1] as i32 - 60).abs() < 6);
        let clear = Rgba::new(16, 16);
        let back = Rgba::decode(&clear.encode(ImageFormat::Jpeg, 95).unwrap()).unwrap();
        assert!(back.pixel(3, 3)[0] > 245);
    }

    #[test]
    fn empty_image_fails_to_encode() {
        assert!(Rgba::new(0, 0).to_png().is_err());
    }

    #[test]
    fn save_is_atomic_and_overwrites() {
        let dir = std::env::temp_dir().join(format!("stinkshot-core-img-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("sub").join("a.png");
        gradient(8, 8).save(&path, ImageFormat::Png, 90).unwrap();
        Rgba::filled(5, 5, [1, 2, 3, 255])
            .save(&path, ImageFormat::Png, 90)
            .unwrap();
        let back = Rgba::load(&path).unwrap();
        assert_eq!((back.width, back.height), (5, 5));
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(leftovers, vec!["a.png".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn thumbnail_fits_and_preserves_aspect() {
        let img = gradient(400, 200);
        let t = img.thumbnail(100, 100);
        assert_eq!((t.width, t.height), (100, 50));
        let t = img.thumbnail(1000, 1000);
        assert_eq!((t.width, t.height), (400, 200));
        let t = img.thumbnail(50, 10);
        assert_eq!((t.width, t.height), (20, 10));
    }

    #[test]
    fn thumbnail_averages_rather_than_samples() {
        // Fine checkerboard averages to mid gray under a good filter.
        let mut img = Rgba::new(64, 64);
        for y in 0..64 {
            for x in 0..64 {
                let v = if (x + y) % 2 == 0 { 255 } else { 0 };
                img.set_pixel(x, y, [v, v, v, 255]);
            }
        }
        let t = img.thumbnail(8, 8);
        let p = t.pixel(4, 4);
        assert!((100..155).contains(&p[0]), "got {}", p[0]);
    }

    #[test]
    fn thumbnail_does_not_bleed_transparent_color() {
        let mut img = Rgba::new(32, 32);
        for y in 0..32 {
            for x in 0..16 {
                img.set_pixel(x, y, [255, 0, 0, 255]);
            }
            for x in 16..32 {
                img.set_pixel(x, y, [0, 0, 255, 0]);
            }
        }
        let t = img.thumbnail(8, 8);
        let p = t.pixel(1, 4);
        assert!(p[0] > 240 && p[2] < 15, "{p:?}");
    }

    #[test]
    fn box_reduce_averages_blocks_and_edges() {
        // 5x3 image, k = 2: blocks of 2x2, 1x2 (right edge), 2x1 (bottom), 1x1 (corner).
        let mut img = Rgba::new(5, 3);
        for y in 0..3 {
            for x in 0..5 {
                img.set_pixel(x, y, [(x * 10 + y) as u8, 100, 0, 255]);
            }
        }
        let (d, w, h) = box_reduce(&img.data, 5, 3, 2, false);
        assert_eq!((w, h), (3, 2));
        let px = |x: usize, y: usize| &d[(y * 3 + x) * 4..][..4];
        // (0 + 10 + 1 + 11) / 4, (40 + 41) / 2, (22 + 32) / 2, rounded.
        assert_eq!(px(0, 0), &[6, 100, 0, 255]);
        assert_eq!(px(2, 0), &[41, 100, 0, 255]);
        assert_eq!(px(1, 1), &[27, 100, 0, 255]);
        assert_eq!(px(2, 1), &[42, 100, 0, 255]);
        // Premultiplied: a transparent pixel adds nothing to the color.
        let mut t = Rgba::new(2, 1);
        t.set_pixel(0, 0, [200, 0, 0, 255]);
        t.set_pixel(1, 0, [0, 0, 200, 0]);
        let (d, _, _) = box_reduce(&t.data, 2, 1, 2, true);
        assert_eq!(&d[..4], &[100, 0, 0, 128]);
    }

    #[test]
    fn thumbnail_of_a_large_gradient_stays_smooth() {
        // Takes the box pre-reduction (k = 5): the result still follows the gradient.
        let img = gradient(1000, 500);
        let t = img.thumbnail(100, 50);
        assert_eq!((t.width, t.height), (100, 50));
        let direct = |x: u32, y: u32| img.pixel(x * 10 + 5, y * 10 + 5);
        for (x, y) in [(10, 10), (50, 25), (90, 40)] {
            let (a, b) = (t.pixel(x, y), direct(x, y));
            for c in 0..3 {
                assert!(
                    (a[c] as i32 - b[c] as i32).abs() <= 3,
                    "{x},{y}: {a:?} vs {b:?}"
                );
            }
        }
    }

    #[test]
    fn crop_and_blit() {
        let img = gradient(10, 10);
        let c = img.crop(PxRect::new(2, 3, 4, 4));
        assert_eq!(c.pixel(0, 0), img.pixel(2, 3));
        let mut dst = Rgba::new(10, 10);
        dst.blit(&c, 8, 8);
        assert_eq!(dst.pixel(9, 9), img.pixel(3, 4));
    }
}
