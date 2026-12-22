//! Emoji drawing stand-in.

use stinkshot_core::Rgba;

/// Not implemented on this OS yet: `EmojiPainter::new` fails.
pub const SUPPORTED: bool = false;

/// Draws emoji. Belongs to the thread that made it.
pub struct EmojiPainter(());

impl EmojiPainter {
    pub fn new() -> anyhow::Result<Self> {
        Err(crate::unsupported("drawing emoji"))
    }

    /// `text` in color, about `size` px high, cut to what it shows. Fails when nothing shows.
    pub fn paint(&self, _text: &str, _size: u32) -> anyhow::Result<Rgba> {
        Err(crate::unsupported("drawing emoji"))
    }
}
