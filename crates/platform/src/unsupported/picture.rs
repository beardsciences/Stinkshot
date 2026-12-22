//! Picture loading stand-in: only the formats Stinkshot reads by itself.

use std::path::Path;

use stinkshot_core::Rgba;

/// Not implemented on this OS yet: `load` reads PNG, JPEG and WebP only.
pub const SUPPORTED: bool = false;

/// Load a picture file.
pub fn load(path: &Path) -> anyhow::Result<Rgba> {
    Rgba::load(path)
}
