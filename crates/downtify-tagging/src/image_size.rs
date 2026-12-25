//! Read an image's pixel size from its header bytes (`RES-05`).
//!
//! The library upgrade needs to know how big a cover already is before it
//! decides to replace it, and it asks that question once per track across a
//! whole library — so it reads the few header bytes that carry the size
//! instead of decoding the image. JPEG, PNG, WebP and GIF cover every cover
//! Downtify writes or finds. Ports `downtify/tagging/image_size.py`.

/// Start-of-frame markers that carry the size. SOF4/SOF8/SOF12 (0xC4, 0xC8,
/// 0xCC) are Huffman/arithmetic tables, not frames.
const JPEG_SOF: [u8; 13] = [
    0xC0, 0xC1, 0xC2, 0xC3, 0xC5, 0xC6, 0xC7, 0xC9, 0xCA, 0xCB, 0xCD, 0xCE, 0xCF,
];

/// `(width, height)` in pixels.
pub type Size = (u32, u32);

/// The `(width, height)` PNG records, or `None` when it isn't a PNG.
fn png_size(data: &[u8]) -> Option<Size> {
    if data.len() < 24 || &data[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
    let height = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
    Some((width, height))
}

/// The `(width, height)` GIF records, or `None` when it isn't a GIF.
fn gif_size(data: &[u8]) -> Option<Size> {
    if data.len() < 10 {
        return None;
    }
    let width = u16::from_le_bytes([data[6], data[7]]) as u32;
    let height = u16::from_le_bytes([data[8], data[9]]) as u32;
    Some((width, height))
}

/// The `(width, height)` a JPEG's start-of-frame segment records, or `None`.
///
/// Walks the segment chain: `0xFF`, marker, 2-byte length, payload.
fn jpeg_size(data: &[u8]) -> Option<Size> {
    let end = data.len();
    let mut pos = 2usize;
    while pos + 9 < end {
        if data[pos] != 0xFF {
            // Skip fill bytes; anything else means the chain is broken.
            pos += 1;
            continue;
        }
        let marker = data[pos + 1];
        pos += 2;
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if marker == 0xDA {
            // Start of scan: no size past this point.
            return None;
        }
        let length = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        if length < 2 {
            return None;
        }
        if JPEG_SOF.contains(&marker) {
            let height = u16::from_be_bytes([data[pos + 3], data[pos + 4]]) as u32;
            let width = u16::from_be_bytes([data[pos + 5], data[pos + 6]]) as u32;
            return Some((width, height));
        }
        pos += length;
    }
    None
}

/// The `(width, height)` a WebP records, or `None` when it isn't a WebP.
fn webp_size(data: &[u8]) -> Option<Size> {
    if data.len() < 30 {
        return None;
    }
    let chunk = &data[12..16];
    if chunk == b"VP8 " {
        if &data[23..26] != b"\x9d\x01\x2a" {
            return None;
        }
        let width = u16::from_le_bytes([data[26], data[27]]) as u32 & 0x3FFF;
        let height = u16::from_le_bytes([data[28], data[29]]) as u32 & 0x3FFF;
        return Some((width, height));
    }
    if chunk == b"VP8L" {
        if data[20] != 0x2F {
            return None;
        }
        let bits = u32::from_le_bytes([data[21], data[22], data[23], data[24]]);
        let width = (bits & 0x3FFF) + 1;
        let height = ((bits >> 14) & 0x3FFF) + 1;
        return Some((width, height));
    }
    if chunk == b"VP8X" {
        // 24-bit little-endian, stored as size - 1.
        let width = u32::from_le_bytes([data[24], data[25], data[26], 0]) + 1;
        let height = u32::from_le_bytes([data[27], data[28], data[29], 0]) + 1;
        return Some((width, height));
    }
    None
}

/// Return `(width, height)` for `data`, or `None` if unreadable.
pub fn image_dimensions(data: &[u8]) -> Option<Size> {
    if data.len() < 10 {
        return None;
    }
    let size = if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        png_size(data)
    } else if data.starts_with(b"\xff\xd8\xff") {
        jpeg_size(data)
    } else if data.starts_with(b"RIFF") && data.len() >= 12 && &data[8..12] == b"WEBP" {
        webp_size(data)
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        gif_size(data)
    } else {
        return None;
    };
    match size {
        Some((width, height)) if width > 0 && height > 0 => Some((width, height)),
        _ => None,
    }
}

/// The smaller of the two sides, or `0` when the size is unknown.
///
/// Covers are square in practice; using the short side keeps a wide banner
/// from counting as high-resolution art.
pub fn image_short_side(data: &[u8]) -> u32 {
    match image_dimensions(data) {
        Some(size) => size.0.min(size.1),
        None => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal 1x1 PNG.
    fn png_1x1() -> Vec<u8> {
        let mut bytes = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
        bytes.extend_from_slice(&[0, 0, 0, 13]);
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&3u32.to_be_bytes()); // width 3
        bytes.extend_from_slice(&5u32.to_be_bytes()); // height 5
        bytes
    }

    #[test]
    fn reads_a_png_size() {
        let data = png_1x1();
        assert_eq!(image_dimensions(&data), Some((3, 5)));
        assert_eq!(image_short_side(&data), 3);
    }

    #[test]
    fn reads_a_gif_size() {
        let mut data = b"GIF89a".to_vec();
        data.extend_from_slice(&7u16.to_le_bytes());
        data.extend_from_slice(&9u16.to_le_bytes());
        assert_eq!(image_dimensions(&data), Some((7, 9)));
        assert_eq!(image_short_side(&data), 7);
    }

    #[test]
    fn reads_a_jpeg_size_from_the_start_of_frame() {
        // SOI, then an SOF0 segment carrying 11x13.
        let mut data = vec![0xFF, 0xD8];
        data.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
        data.extend_from_slice(&13u16.to_be_bytes()); // height
        data.extend_from_slice(&11u16.to_be_bytes()); // width
        data.extend_from_slice(&[0; 16]);
        assert_eq!(image_dimensions(&data), Some((11, 13)));
        assert_eq!(image_short_side(&data), 11);
    }

    #[test]
    fn reads_a_webp_vp8x_size() {
        let mut data = b"RIFF".to_vec();
        data.extend_from_slice(&[0, 0, 0, 0]);
        data.extend_from_slice(b"WEBP");
        data.extend_from_slice(b"VP8X");
        data.extend_from_slice(&[0, 0, 0, 0]); // chunk size
        data.extend_from_slice(&[0u8]); // flags
        data.extend_from_slice(&[0, 0, 0]); // reserved
        data.extend_from_slice(&[19, 0, 0]); // width - 1 = 19
        data.extend_from_slice(&[29, 0, 0]); // height - 1 = 29
        assert_eq!(image_dimensions(&data), Some((20, 30)));
        assert_eq!(image_short_side(&data), 20);
    }

    #[test]
    fn unknown_bytes_report_no_size() {
        assert_eq!(image_dimensions(b"not an image"), None);
        assert_eq!(image_short_side(b"not an image"), 0);
        assert_eq!(image_dimensions(&[]), None);
    }

    // ---- `tests/test_image_size.py` (mirror) ----

    /// The JPEG the Python suite builds: a JFIF APP0 segment ahead of the
    /// SOF0 that carries the size.
    fn jpeg(width: u16, height: u16) -> Vec<u8> {
        let mut data = vec![0xFF, 0xD8];
        data.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x10]);
        data.extend_from_slice(b"JFIF\x00");
        data.extend_from_slice(&[0; 9]);
        data.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
        data.extend_from_slice(&height.to_be_bytes());
        data.extend_from_slice(&width.to_be_bytes());
        data.extend_from_slice(&[0x03; 10]);
        data.extend_from_slice(&[0xFF, 0xDA]);
        data.extend_from_slice(&[0; 32]);
        data
    }

    /// A PNG with real (not 1x1) dimensions.
    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut data = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
        data.extend_from_slice(&13u32.to_be_bytes());
        data.extend_from_slice(b"IHDR");
        data.extend_from_slice(&width.to_be_bytes());
        data.extend_from_slice(&height.to_be_bytes());
        data.extend_from_slice(&[0x08, 0x06, 0, 0, 0]);
        data
    }

    #[test]
    fn jpeg_dimensions_from_start_of_frame() {
        assert_eq!(image_dimensions(&jpeg(640, 640)), Some((640, 640)));
    }

    #[test]
    fn jpeg_skips_application_segments() {
        // The size lives behind a JFIF segment, so a parser that reads a
        // fixed offset instead of walking the chain gets this wrong.
        assert_eq!(image_dimensions(&jpeg(300, 200)), Some((300, 200)));
    }

    #[test]
    fn gif_dimensions_are_little_endian() {
        let mut data = b"GIF89a".to_vec();
        data.extend_from_slice(&500u16.to_le_bytes());
        data.extend_from_slice(&400u16.to_le_bytes());
        data.extend_from_slice(&[0; 8]);
        assert_eq!(image_dimensions(&data), Some((500, 400)));
    }

    #[test]
    fn unknown_and_truncated_data_has_no_size() {
        assert_eq!(image_dimensions(&png(800, 800)[..20]), None);
    }

    #[test]
    fn jpeg_without_a_frame_header_has_no_size() {
        // Only a scan marker: nothing declares the size.
        let mut data = vec![0xFF, 0xD8, 0xFF, 0xDA];
        data.extend_from_slice(&[0; 40]);
        assert_eq!(image_dimensions(&data), None);
    }

    #[test]
    fn short_side_is_the_smaller_dimension() {
        assert_eq!(image_short_side(&png(1200, 600)), 600);
        assert_eq!(image_short_side(&png(300, 300)), 300);
        assert_eq!(image_short_side(b"junk"), 0);
    }
}
