//! Pin Clipboard: what is on the clipboard, as a picture for a pin. Text becomes a card of
//! wrapped lines.

use stinkshot_core::annotate::{Doc, ShapeKind, Style, render, wrap_with};
use stinkshot_core::fonts::Fonts;
use stinkshot_core::{PtF, Rgba};
use stinkshot_platform::{clipboard, picture};

use crate::l10n::tr;

/// Text size, padding and widest line of a card, in points.
const TEXT: f32 = 15.0;
const PAD: f32 = 16.0;
const MAX_W: f32 = 560.0;
/// More text than this is cut off with an ellipsis: a pin is a note, not a document.
const MAX_LINES: usize = 60;

/// The picture on the clipboard, else the first copied file that is one, else the copied
/// text; with a name for the window. `scale` and `dark` are for text.
pub fn from_clipboard(fonts: &Fonts, scale: f32, dark: bool) -> Option<(Rgba, String)> {
    if let Some(img) = clipboard::get_image() {
        return Some((img, tr!("shell.pin.clipboard_title").into()));
    }
    let file = clipboard::get_files().into_iter().find_map(|f| {
        let img = picture::load(&f).ok()?;
        Some((img, f.file_stem()?.to_string_lossy().into_owned()))
    });
    file.or_else(|| {
        let text = clipboard::get_text()?;
        let img = text_card(&text, fonts, scale, dark)?;
        let title = text
            .trim()
            .lines()
            .next()?
            .trim()
            .chars()
            .take(60)
            .collect();
        Some((img, title))
    })
}

/// `text` as dark on light, or light on `dark`. None when there is nothing to see.
fn text_card(text: &str, fonts: &Fonts, scale: f32, dark: bool) -> Option<Rgba> {
    let size = TEXT * scale;
    let lines = card_lines(text, MAX_W * scale, |s| fonts.line_width(s, size, false));
    if lines.is_empty() {
        return None;
    }
    let (ground, ink) = if dark {
        ([43, 43, 43, 255], [242, 242, 242, 255])
    } else {
        ([255; 4], [28, 28, 28, 255])
    };
    let text = lines.join("\n");
    let (w, h) = fonts.measure(&text, size, false);
    let pad = (PAD * scale).round();
    let mut img = Rgba::new((w + 2.0 * pad).ceil() as u32, (h + 2.0 * pad).ceil() as u32);
    img.data.as_chunks_mut::<4>().0.fill(ground);
    let mut doc = Doc::new(img.width, img.height);
    doc.add(
        ShapeKind::Text {
            pos: PtF::new(pad, pad),
            text,
            size,
            background: None,
            bold: false,
            width: None,
            cover: false,
        },
        Style {
            color: ink,
            shadow: false,
            ..Style::default()
        },
    );
    Some(render(&img, &doc, fonts))
}

/// The lines of a card: wrapped at spaces, and inside a word that is too long for a line.
fn card_lines(text: &str, max_w: f32, line_w: impl Fn(&str) -> f32) -> Vec<String> {
    // A clipboard can hold a whole book: what comes after the last line is not laid out.
    let text: String = text
        .replace("\r\n", "\n")
        .replace(['\r', '\u{2028}', '\u{2029}'], "\n")
        .replace('\t', "    ")
        .chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .take(MAX_LINES * 400)
        .collect();
    let text = text.trim_end().trim_start_matches('\n');
    let mut lines = Vec::new();
    for range in wrap_with(text, max_w, &line_w) {
        let mut rest = &text[range];
        while line_w(rest) > max_w {
            // The longest start that fits, at least one character.
            let ends: Vec<usize> = rest.char_indices().skip(1).map(|(i, _)| i).collect();
            let fits = ends.partition_point(|e| line_w(&rest[..*e]) <= max_w);
            let Some(cut) = ends.get(fits.saturating_sub(1)) else {
                break;
            };
            lines.push(rest[..*cut].to_string());
            rest = &rest[*cut..];
            if lines.len() > MAX_LINES {
                break;
            }
        }
        lines.push(rest.to_string());
        if lines.len() > MAX_LINES {
            lines.truncate(MAX_LINES);
            lines.push("\u{2026}".into());
            break;
        }
    }
    if lines.iter().all(|l| l.trim().is_empty()) {
        lines.clear();
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every character one wide.
    fn count(s: &str) -> f32 {
        s.chars().count() as f32
    }

    #[test]
    fn text_wraps_at_spaces_and_inside_long_words() {
        let l = |t: &str| card_lines(t, 10.0, count);
        assert_eq!(l("one two three four"), ["one two", "three four"]);
        assert_eq!(l("a\r\n\tb\r\n"), ["a", "    b"]);
        assert_eq!(
            l("see aaaaaaaaaabbbbbbbbbbcc"),
            ["see", "aaaaaaaaaa", "bbbbbbbbbb", "cc"]
        );
        assert_eq!(l("\u{e9}".repeat(12).as_str())[1], "\u{e9}\u{e9}");
        assert!(l(" \r\n\t ").is_empty());
        assert!(l("").is_empty());
    }

    #[test]
    fn a_long_text_is_cut_off() {
        for t in ["x\n".repeat(500), "y".repeat(100_000), "word ".repeat(9000)] {
            let l = card_lines(&t, 10.0, count);
            assert_eq!(l.len(), MAX_LINES + 1);
            assert_eq!(l[MAX_LINES], "\u{2026}");
        }
    }

    #[test]
    fn a_card_shows_its_text_with_room_around_it() {
        let fonts = &Fonts::load_system().unwrap();
        for dark in [false, true] {
            let img = text_card("Meeting at 10\nRoom 4", fonts, 1.5, dark).unwrap();
            let ground = img.pixel(0, 0);
            let px = |x: u32, y: u32| img.pixel(x, y);
            let inked = |x: u32, y: u32| px(x, y) != ground;
            let any = (0..img.height).any(|y| (0..img.width).any(|x| inked(x, y)));
            assert!(any, "no text");
            for x in 0..img.width {
                for y in (0..16).chain(img.height - 16..img.height) {
                    assert!(!inked(x, y), "text at the edge: {x},{y}");
                }
            }
            assert!(
                img.width < 300 && img.height > 80,
                "{}x{}",
                img.width,
                img.height
            );
        }
        assert!(text_card("  ", fonts, 1.0, false).is_none());
    }
}
