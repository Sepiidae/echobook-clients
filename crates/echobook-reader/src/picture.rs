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
    decode_fit(bytes, DISPLAY_SIDE, DISPLAY_SIDE)
}

/// Decode an image and scale it down (never up) to fit `max_width` × `max_height`, keeping its
/// shape. Covers use this to keep small thumbnails rather than full-size pictures.
pub fn decode_fit(bytes: &[u8], max_width: u32, max_height: u32) -> Result<Picture> {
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
    let (max_width, max_height) = (max_width.max(1), max_height.max(1));
    let img = if img.width() > max_width || img.height() > max_height {
        img.thumbnail(max_width, max_height)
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

/// A picture as a JPEG (`quality` 1–100), dropping any transparency. Cover thumbnails are kept
/// on disk this way: small, and quick to decode.
pub fn encode_jpeg(picture: &Picture, quality: u8) -> Result<Vec<u8>> {
    let rgba = image::RgbaImage::from_raw(picture.width, picture.height, picture.rgba.clone())
        .ok_or_else(|| ReaderError::Malformed("picture size doesn't match its pixels".into()))?;
    let rgb = image::DynamicImage::ImageRgba8(rgba).to_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100))
        .encode_image(&rgb)
        .map_err(|e| ReaderError::Malformed(e.to_string()))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        image::RgbaImage::from_pixel(w, h, image::Rgba([10, 20, 30, 255]))
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn thumbnails_fit_and_keep_their_shape() {
        let pic = decode_fit(&png(1200, 1800), 400, 600).unwrap();
        assert_eq!((pic.width, pic.height), (400, 600));
        let pic = decode_fit(&png(2000, 1000), 400, 600).unwrap();
        assert_eq!((pic.width, pic.height), (400, 200));
        // Small pictures aren't enlarged.
        let pic = decode_fit(&png(100, 150), 400, 600).unwrap();
        assert_eq!((pic.width, pic.height), (100, 150));
    }

    #[test]
    fn jpeg_round_trip() {
        let pic = decode_fit(&png(300, 450), 400, 600).unwrap();
        let jpeg = encode_jpeg(&pic, 85).unwrap();
        assert!(jpeg.starts_with(&[0xFF, 0xD8]));
        let back = decode(&jpeg).unwrap();
        assert_eq!((back.width, back.height), (300, 450));
    }
}
