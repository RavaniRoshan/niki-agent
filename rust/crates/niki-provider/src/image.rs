//! An image a model can see.
//!
//! The type and the pixel size are read from the bytes, never from the file
//! name: a screenshot renamed by hand is common, and both wire formats reject a
//! declared type that disagrees with the payload.

use std::fmt;

/// Hard cap on one attached image.
pub const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;

/// Most images one prompt carries, in every surface that attaches them.
pub const MAX_IMAGES: usize = 20;

/// The four types both wire formats accept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaType {
    /// `image/png`
    Png,
    /// `image/jpeg`
    Jpeg,
    /// `image/gif`
    Gif,
    /// `image/webp`
    Webp,
}

impl MediaType {
    /// The MIME type as the wire formats spell it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }

    /// The conventional file extension, without the dot.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Gif => "gif",
            Self::Webp => "webp",
        }
    }

    /// The type a byte payload starts with, if it is one of the four.
    #[must_use]
    pub fn from_magic(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Some(Self::Png);
        }
        if bytes.starts_with(b"\xff\xd8\xff") {
            return Some(Self::Jpeg);
        }
        if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            return Some(Self::Gif);
        }
        if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
            return Some(Self::Webp);
        }
        None
    }
}

impl fmt::Display for MediaType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One image, with the type and size its bytes carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    /// Declared to the model.
    pub media_type: MediaType,
    /// Encoded bytes, exactly as the file held them.
    pub data: Vec<u8>,
    /// File name, for the chip and for error messages.
    pub name: String,
    /// Pixel width.
    pub width: u32,
    /// Pixel height.
    pub height: u32,
}

impl Image {
    /// Read the type and size from `data`.
    ///
    /// # Errors
    ///
    /// Returns [`ImageError::TooLarge`] before parsing anything when the
    /// payload is over [`MAX_IMAGE_BYTES`], and [`ImageError::Unsupported`]
    /// when the signature is not one of the four types or the header is too
    /// short to carry a size.
    pub fn from_bytes(name: impl Into<String>, data: Vec<u8>) -> Result<Self, ImageError> {
        let name = name.into();
        if data.len() > MAX_IMAGE_BYTES {
            return Err(ImageError::TooLarge(name, data.len()));
        }
        let media_type =
            MediaType::from_magic(&data).ok_or_else(|| ImageError::Unsupported(name.clone()))?;
        let (width, height) =
            size(media_type, &data).ok_or_else(|| ImageError::Unsupported(name.clone()))?;
        Ok(Self {
            media_type,
            data,
            name,
            width,
            height,
        })
    }

    /// Bytes the payload occupies.
    #[must_use]
    pub fn byte_size(&self) -> usize {
        self.data.len()
    }

    /// Estimated prompt tokens, by the area rule the providers publish.
    ///
    /// Both vendors document roughly one token per 750 pixels of area, with a
    /// floor near 85 and a ceiling near 1600 for a single image. This is an
    /// estimate for the context meter, not a measurement.
    #[must_use]
    pub fn token_cost(&self) -> usize {
        let area = u64::from(self.width) * u64::from(self.height);
        usize::try_from(area / 750)
            .unwrap_or(usize::MAX)
            .clamp(85, 1600)
    }

    /// Decode a declared-base64 payload and sniff the type from its bytes.
    ///
    /// The declared MIME type is not trusted: an editor that sends a PNG as
    /// `application/octet-stream` still produces a PNG image.
    ///
    /// # Errors
    ///
    /// Returns [`ImageError`] when the text is not base64, the type is not one
    /// of the four, or the payload is over the cap.
    pub fn from_base64(name: impl Into<String>, encoded: &str) -> Result<Self, ImageError> {
        let name = name.into();
        let data = decode_base64(encoded).ok_or_else(|| ImageError::Unsupported(name.clone()))?;
        Self::from_bytes(name, data)
    }

    /// The payload as standard base64 with padding.
    #[must_use]
    pub fn base64(&self) -> String {
        base64(&self.data)
    }

    /// The payload as a `data:` URL, which is how the OpenAI shape carries bytes.
    #[must_use]
    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.media_type.as_str(), self.base64())
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ImageError {
    /// The bytes are not one of the four types, or are too short to carry a size.
    #[error("{0}: not a PNG, JPEG, WebP or GIF image")]
    Unsupported(String),
    /// The payload is over [`MAX_IMAGE_BYTES`].
    #[error("{0}: {1} bytes is over the limit")]
    TooLarge(String, usize),
}

/// Pixel size from the header, per format.
fn size(media_type: MediaType, bytes: &[u8]) -> Option<(u32, u32)> {
    match media_type {
        MediaType::Png => {
            let width = u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
            let height = u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
            Some((width, height))
        }
        MediaType::Gif => {
            let width = u16::from_le_bytes(bytes.get(6..8)?.try_into().ok()?);
            let height = u16::from_le_bytes(bytes.get(8..10)?.try_into().ok()?);
            Some((u32::from(width), u32::from(height)))
        }
        MediaType::Webp => webp_size(bytes),
        MediaType::Jpeg => jpeg_size(bytes),
    }
}

fn webp_size(bytes: &[u8]) -> Option<(u32, u32)> {
    match bytes.get(12..16)? {
        b"VP8 " => {
            // 3-byte frame tag, then the 9d 01 2a start code, then two 16-bit
            // values whose low 14 bits are the dimensions.
            let start = bytes.get(20..30)?;
            if start.get(3..6)? != [0x9d, 0x01, 0x2a] {
                return None;
            }
            let width = u16::from_le_bytes(start.get(6..8)?.try_into().ok()?) & 0x3fff;
            let height = u16::from_le_bytes(start.get(8..10)?.try_into().ok()?) & 0x3fff;
            Some((u32::from(width), u32::from(height)))
        }
        b"VP8L" => {
            // One signature byte, then 14 bits of width-1 and 14 of height-1.
            let data = bytes.get(21..25)?;
            if data[0] != 0x2f {
                return None;
            }
            let bits = u32::from_le_bytes(data.try_into().ok()?);
            let width = (bits & 0x3fff) + 1;
            let height = ((bits >> 14) & 0x3fff) + 1;
            Some((width, height))
        }
        b"VP8X" => {
            // One flags byte and three reserved, then canvas width-1 and
            // height-1 as 24-bit little-endian values.
            let data = bytes.get(24..30)?;
            let width = u32::from_le_bytes([data[0], data[1], data[2], 0]) + 1;
            let height = u32::from_le_bytes([data[3], data[4], data[5], 0]) + 1;
            Some((width, height))
        }
        _ => None,
    }
}

fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut index = 2;
    while index + 4 <= bytes.len() {
        if bytes[index] != 0xff {
            index += 1;
            continue;
        }
        let marker = *bytes.get(index + 1)?;
        // Standalone markers carry no length.
        if matches!(marker, 0xd8 | 0xd9 | 0x01 | 0xd0..=0xd7) {
            index += 2;
            continue;
        }
        let length = usize::from(u16::from_be_bytes(
            bytes.get(index + 2..index + 4)?.try_into().ok()?,
        ));
        // SOF0..SOF15, minus the four markers that are not frame headers.
        let frame = matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc);
        if frame {
            let height = u16::from_be_bytes(bytes.get(index + 5..index + 7)?.try_into().ok()?);
            let width = u16::from_be_bytes(bytes.get(index + 7..index + 9)?.try_into().ok()?);
            return Some((u32::from(width), u32::from(height)));
        }
        index += 2 + length;
    }
    None
}

/// Decode standard base64 with optional padding, ignoring whitespace.
///
/// Returns `None` on any character outside the alphabet, so a truncated or
/// mangled payload is refused rather than silently shortened.
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut output = Vec::with_capacity(text.len() / 4 * 3);
    let mut buffer = 0u32;
    let mut bits = 0u32;
    let mut padding = 0usize;
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                padding += 1;
                continue;
            }
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        };
        if padding > 0 {
            return None;
        }
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push(u8::try_from(buffer >> bits & 0xff).ok()?);
        }
    }
    Some(output)
}

/// Standard base64 with padding.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = u32::from(chunk[0]);
        let second = chunk.get(1).copied().map(u32::from);
        let third = chunk.get(2).copied().map(u32::from);
        let group = (first << 16) | (second.unwrap_or(0) << 8) | third.unwrap_or(0);
        out.push(char::from(
            ALPHABET[usize::try_from((group >> 18) & 0x3f).unwrap_or(0)],
        ));
        out.push(char::from(
            ALPHABET[usize::try_from((group >> 12) & 0x3f).unwrap_or(0)],
        ));
        out.push(match second {
            Some(_) => char::from(ALPHABET[usize::try_from((group >> 6) & 0x3f).unwrap_or(0)]),
            None => '=',
        });
        out.push(match third {
            Some(_) => char::from(ALPHABET[usize::try_from(group & 0x3f).unwrap_or(0)]),
            None => '=',
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2×1 PNG: signature, IHDR with the size, then no further chunks. The
    /// parser reads the header only, so nothing after IHDR is needed.
    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes
    }

    /// A minimal JPEG: SOI, an APP0 segment, then SOF0 carrying the size.
    fn jpeg(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = vec![0xff, 0xd8];
        bytes.extend_from_slice(&[0xff, 0xe0, 0x00, 0x04, 0x00, 0x00]);
        bytes.extend_from_slice(&[0xff, 0xc0, 0x00, 0x11, 0x08]);
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&[0x03, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
        bytes
    }

    fn gif(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = b"GIF89a".to_vec();
        bytes.extend_from_slice(&width.to_le_bytes());
        bytes.extend_from_slice(&height.to_le_bytes());
        bytes.extend_from_slice(&[0; 8]);
        bytes
    }

    #[test]
    fn sniffs_each_supported_signature_and_ignores_the_name() {
        let png = Image::from_bytes("shot.jpg", png(2, 1)).unwrap();
        assert_eq!(png.media_type, MediaType::Png);
        assert_eq!((png.width, png.height), (2, 1));

        let jpeg = Image::from_bytes("shot.png", jpeg(2, 2)).unwrap();
        assert_eq!(jpeg.media_type, MediaType::Jpeg);
        assert_eq!((jpeg.width, jpeg.height), (2, 2));

        let gif = Image::from_bytes("shot.gif", gif(320, 200)).unwrap();
        assert_eq!(gif.media_type, MediaType::Gif);
        assert_eq!((gif.width, gif.height), (320, 200));
    }

    #[test]
    fn reads_an_extended_webp_canvas() {
        let mut bytes = b"RIFF\x00\x00\x00\x00WEBPVP8X\x00\x00\x00\x00".to_vec();
        bytes.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
        bytes.extend_from_slice(&[0x3f, 0x02, 0x00]); // width 576
        bytes.extend_from_slice(&[0x87, 0x01, 0x00]); // height 392
        let webp = Image::from_bytes("shot.webp", bytes).unwrap();
        assert_eq!(webp.media_type, MediaType::Webp);
        assert_eq!((webp.width, webp.height), (576, 392));
    }

    #[test]
    fn refuses_bytes_it_cannot_name_and_says_so() {
        let error = Image::from_bytes("notes.txt", b"hello".to_vec()).unwrap_err();
        assert!(matches!(error, ImageError::Unsupported(_)));
        assert!(error.to_string().contains("notes.txt"));
    }

    #[test]
    fn refuses_an_image_over_the_cap_before_parsing_it() {
        let error = Image::from_bytes("huge.png", vec![0u8; MAX_IMAGE_BYTES + 1]).unwrap_err();
        assert!(matches!(error, ImageError::TooLarge(_, size) if size == MAX_IMAGE_BYTES + 1));
    }

    #[test]
    fn token_cost_follows_the_area_rule_and_is_clamped_on_both_ends() {
        let tiny = Image::from_bytes("a.png", png(2, 1)).unwrap();
        assert_eq!(tiny.token_cost(), 85);
        let wide = Image::from_bytes("b.png", png(1600, 1200)).unwrap();
        assert_eq!(wide.token_cost(), 1600);
        let middling = Image::from_bytes("c.png", png(1000, 750)).unwrap();
        assert_eq!(middling.token_cost(), 1000);
    }

    #[test]
    fn base64_matches_the_standard_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"a"), "YQ==");
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b"abc"), "YWJj");
        assert_eq!(base64("✓".as_bytes()), "4pyT");
    }

    #[test]
    fn a_data_url_names_the_sniffed_type() {
        let image = Image::from_bytes("x.jpg", png(2, 1)).unwrap();
        assert!(image.data_url().starts_with("data:image/png;base64,"));
    }
}
