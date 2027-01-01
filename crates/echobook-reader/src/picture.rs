//! Decoding page images and illustrations, with limits so a crafted image can't exhaust memory.

use std::io::Cursor;

use crate::error::{ReaderError, Result};

/// Images larger than this on either side are refused.
pub const MAX_SIDE: u32 = 16_384;
/// Images are scaled down to at most this on their longer side for display (GPU texture limits).
pub const DISPLAY_SIDE: u32 = 4_096;

/// Decoded RGBA pixels.
#[derive(Clone, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes, unpremultiplied RGBA.
    pub rgba: Vec<u8>,
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Picture({}×{})", self.width, self.height)
    }
}

/// Decode a PNG, JPEG, GIF or WebP image and scale it to fit [`DISPLAY_SIDE`].
pub fn decode(bytes: &[u8]) -> Result<Picture> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| ReaderError::Malformed(e.to_string()))?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(512 * 1024 * 1024);
    reader.limits(limits);
    let img = reader
        .decode()
        .map_err(|e| ReaderError::Unsupported(format!("this picture ({e})")))?;
    let img = if img.width() > DISPLAY_SIDE || img.height() > DISPLAY_SIDE {
        img.thumbnail(DISPLAY_SIDE, DISPLAY_SIDE)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    Ok(Picture {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    })
}
