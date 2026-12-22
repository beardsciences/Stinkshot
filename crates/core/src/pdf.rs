//! A picture as a PDF of one page, the size the picture has on a 96 dpi screen.
//!
//! PDF reads the compressed rows of a PNG as they are (Flate with the PNG predictors), so the
//! page carries the lossless picture and no PDF library is needed. Nothing else goes into the
//! file: no title, date or program name.

use anyhow::{Context, ensure};

use crate::image::{ImageFormat, Rgba};

/// Largest page side PDF readers have to support, in points.
const MAX_SIDE_PT: f64 = 14400.0;

/// `img` as a PDF file. Transparent parts are white.
pub fn from_image(img: &Rgba) -> anyhow::Result<Vec<u8>> {
    let opaque = Rgba {
        width: img.width,
        height: img.height,
        data: img
            .over_white()
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
    };
    let rows = compressed_rows(&opaque.encode(ImageFormat::Png, 100)?)?;
    let (w, h) = (img.width, img.height);
    let k = (MAX_SIDE_PT / w.max(h) as f64).min(72.0 / 96.0);
    let (pw, ph) = (w as f64 * k, h as f64 * k);

    let paint = format!("q {pw:.3} 0 0 {ph:.3} 0 0 cm /P Do Q");
    let mut out = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut starts = Vec::new();
    let mut object = |head: String, stream: Option<&[u8]>| {
        starts.push(out.len());
        out.extend(format!("{} 0 obj\n{head}\n", starts.len()).bytes());
        if let Some(s) = stream {
            out.extend(b"stream\n");
            out.extend(s);
            out.extend(b"\nendstream\n");
        }
        out.extend(b"endobj\n");
    };
    object("<< /Type /Catalog /Pages 2 0 R >>".into(), None);
    object("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(), None);
    object(
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {pw:.3} {ph:.3}] \
             /Resources << /XObject << /P 5 0 R >> >> /Contents 4 0 R >>"
        ),
        None,
    );
    object(
        format!("<< /Length {} >>", paint.len()),
        Some(paint.as_bytes()),
    );
    object(
        format!(
            "<< /Type /XObject /Subtype /Image /Width {w} /Height {h} \
             /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode \
             /DecodeParms << /Predictor 15 /Colors 3 /BitsPerComponent 8 /Columns {w} >> \
             /Length {} >>",
            rows.len()
        ),
        Some(&rows),
    );
    let table = out.len();
    let n = starts.len() + 1;
    out.extend(format!("xref\n0 {n}\n0000000000 65535 f \n").bytes());
    for s in starts {
        out.extend(format!("{s:010} 00000 n \n").bytes());
    }
    out.extend(
        format!("trailer\n<< /Size {n} /Root 1 0 R >>\nstartxref\n{table}\n%%EOF\n").bytes(),
    );
    Ok(out)
}

/// The compressed rows of an 8 bit RGB PNG: its IDAT chunks, joined.
fn compressed_rows(png: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut rest = png.get(8..).context("not a PNG")?;
    let mut rows = Vec::with_capacity(png.len());
    while let Some((len, after)) = rest.split_first_chunk::<4>() {
        let len = u32::from_be_bytes(*len) as usize;
        let kind = after.get(..4).context("cut off PNG")?;
        let data = after.get(4..4 + len).context("cut off PNG")?;
        match kind {
            // Depth 8, color type RGB, not interlaced: what the page says about the rows.
            b"IHDR" => ensure!(data.get(8..13) == Some(&[8, 2, 0, 0, 0]), "not a plain PNG"),
            b"IDAT" => rows.extend_from_slice(data),
            _ => {}
        }
        rest = after.get(4 + len + 4..).unwrap_or_default();
    }
    ensure!(!rows.is_empty(), "a PNG without a picture");
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(hay: &[u8], needle: &str) -> usize {
        let n = needle.as_bytes();
        hay.windows(n.len())
            .position(|w| w == n)
            .unwrap_or_else(|| panic!("no {needle:?}"))
    }

    #[test]
    fn a_page_holds_the_picture_exactly() {
        let mut img = Rgba::new(40, 20);
        for (i, px) in img.data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *px = [i as u8, (i / 3) as u8, 90, 255];
        }
        img.data[3] = 0; // one empty pixel: white on paper
        let pdf = from_image(&img).unwrap();
        assert!(pdf.starts_with(b"%PDF-1.4"));
        assert!(pdf.ends_with(b"%%EOF\n"));
        find(&pdf, "/MediaBox [0 0 30.000 15.000]");

        // The table points at the objects.
        let text = String::from_utf8_lossy(&pdf[pdf.len() - 40..]).into_owned();
        let at: usize = text
            .split("startxref\n")
            .nth(1)
            .and_then(|t| t.lines().next())
            .and_then(|t| t.parse().ok())
            .unwrap();
        assert!(pdf[at..].starts_with(b"xref\n0 6\n"));
        for i in 1..=5 {
            let line = at + "xref\n0 6\n".len() + 20 * i;
            let start: usize = std::str::from_utf8(&pdf[line..line + 10])
                .unwrap()
                .parse()
                .unwrap();
            assert!(pdf[start..].starts_with(format!("{i} 0 obj\n").as_bytes()));
        }

        // The rows are the picture's: undo the compression and the row filters.
        let image = find(&pdf, "/Subtype /Image");
        let from = image + find(&pdf[image..], "stream\n") + "stream\n".len();
        let to = image + find(&pdf[image..], "\nendstream");
        let raw = miniz_oxide::inflate::decompress_to_vec_zlib(&pdf[from..to]).unwrap();
        assert_eq!(raw.len(), 20 * (1 + 40 * 3));
        let mut above = vec![0u8; 40 * 3];
        for (y, row) in raw.chunks(1 + 40 * 3).enumerate() {
            let mut now = vec![0u8; 40 * 3];
            for x in 0..40 * 3 {
                let a = if x >= 3 { now[x - 3] as i32 } else { 0 };
                let b = above[x] as i32;
                let c = if x >= 3 { above[x - 3] as i32 } else { 0 };
                let guess = match row[0] {
                    0 => 0,
                    1 => a,
                    2 => b,
                    3 => (a + b) / 2,
                    4 => {
                        let p = a + b - c;
                        let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                        if pa <= pb && pa <= pc {
                            a
                        } else if pb <= pc {
                            b
                        } else {
                            c
                        }
                    }
                    f => panic!("filter {f}"),
                };
                now[x] = row[1 + x].wrapping_add(guess as u8);
            }
            for x in 0..40 {
                let i = y * 40 + x;
                let want = if i == 0 {
                    [255; 3]
                } else {
                    [i as u8, (i / 3) as u8, 90]
                };
                assert_eq!(now[x * 3..x * 3 + 3], want, "pixel {x},{y}");
            }
            above = now;
        }
    }

    #[test]
    fn a_long_picture_still_fits_a_page() {
        let mut img = Rgba::new(10, 40000);
        img.data.fill(255);
        let pdf = from_image(&img).unwrap();
        find(&pdf, "/MediaBox [0 0 3.600 14400.000]");
        assert!(from_image(&Rgba::new(0, 0)).is_err());
    }
}
