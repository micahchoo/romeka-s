//! What a stored image says about itself before any pixel is decoded: its
//! upright size, and the memory a decode of it takes.

use std::io::{BufRead, Seek, SeekFrom};

use image::metadata::Orientation;
use image::{ImageDecoder as _, ImageFormat, ImageReader};

use super::{MAX_EDGE, is_svg};

/// The header of an image [`super::decode`] reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// The pixel size, upright as the EXIF orientation says.
    pub size: (u32, u32),
    /// Whether a pixel can be transparent.
    pub alpha: bool,
    /// The most bytes a decode holds at one time beside the file's own.
    pub decode_bytes: u64,
}

/// The header of the image in `reader`, `None` when [`super::decode`] does not
/// read it. A TIFF is read by seeking, wherever its directory lies; the other
/// formats keep their header at the start, and a JPEG or an SVG is read whole.
pub fn header<R: BufRead + Seek>(mut reader: R) -> Option<Header> {
    if is_svg(reader.fill_buf().ok()?) {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).ok()?;
        let (width, height) = crate::svg::size(&bytes, MAX_EDGE).ok()?;
        return Some(Header {
            size: (width, height),
            alpha: true,
            // The canvas and the picture made from it, four bytes a pixel.
            decode_bytes: u64::from(width) * u64::from(height) * 8,
        });
    }
    let progressive = is_progressive(&mut reader).unwrap_or(false);
    reader.rewind().ok()?;
    let reader = ImageReader::new(reader).with_guessed_format().ok()?;
    let copies = match reader.format()? {
        // Measured: the coefficients, or the frame a decoder builds first.
        ImageFormat::Jpeg if progressive => 3,
        ImageFormat::WebP => 3,
        ImageFormat::Tiff | ImageFormat::Gif => 2,
        _ => 1,
    };
    let mut decoder = reader.into_decoder().ok()?;
    let pixels = decoder.total_bytes();
    let alpha = decoder.color_type().has_alpha();
    let (width, height) = decoder.dimensions();
    let turned = matches!(
        decoder.orientation().unwrap_or(Orientation::NoTransforms),
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    );
    Some(if turned {
        // A quarter turn writes the pixels to a second buffer.
        Header {
            size: (height, width),
            alpha,
            decode_bytes: pixels.saturating_mul(copies.max(2)),
        }
    } else {
        Header {
            size: (width, height),
            alpha,
            decode_bytes: pixels.saturating_mul(copies),
        }
    })
}

/// Whether the file is a JPEG with a progressive frame, whose decoder holds
/// every coefficient of the picture until the last scan.
fn is_progressive<R: BufRead + Seek>(reader: &mut R) -> Option<bool> {
    if !reader.fill_buf().ok()?.starts_with(&[0xFF, 0xD8]) {
        return Some(false);
    }
    let mut at = 2;
    loop {
        let mut segment = [0_u8; 4];
        reader.seek(SeekFrom::Start(at)).ok()?;
        reader.read_exact(&mut segment).ok()?;
        match segment[1] {
            // A fill byte before the marker.
            0xFF => at += 1,
            0xC2 | 0xC6 | 0xCA | 0xCE => return Some(true),
            // Any other frame, the end of the image, or a scan.
            0xC0 | 0xC1 | 0xC3 | 0xC5 | 0xC7 | 0xC9 | 0xCB | 0xCD | 0xCF | 0xD9 | 0xDA => {
                return Some(false);
            }
            _ => at += 2 + u64::from(u16::from_be_bytes([segment[2], segment[3]])),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{DynamicImage, ImageFormat, RgbImage};

    use super::*;

    fn encoded(source: &DynamicImage, format: ImageFormat) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        source.write_to(&mut bytes, format).expect("encode");
        bytes.into_inner()
    }

    /// The memory follows the sample depth and the format's working copies.
    #[test]
    fn the_decode_memory_follows_the_format() {
        let rgb = DynamicImage::ImageRgb8(RgbImage::new(60, 40));
        let pixels = 60 * 40 * 3;
        for (source, format, wanted) in [
            (&rgb, ImageFormat::Png, pixels),
            (&rgb, ImageFormat::Jpeg, pixels),
            (&rgb, ImageFormat::Tiff, 2 * pixels),
            (&rgb.to_rgb16().into(), ImageFormat::Tiff, 4 * pixels),
        ] {
            let header = header(Cursor::new(encoded(source, format))).expect("a header");
            assert_eq!(header.size, (60, 40), "{format:?}");
            assert_eq!(header.decode_bytes, wanted, "{format:?}");
            assert!(!header.alpha, "{format:?}");
        }
        let clear = encoded(&rgb.to_rgba8().into(), ImageFormat::Png);
        assert!(header(Cursor::new(clear)).expect("a header").alpha);
    }

    /// The marker of the frame decides, behind other segments and fill bytes.
    #[test]
    fn a_progressive_frame_is_told_from_a_baseline_one() {
        let mut jpeg = b"\xFF\xD8\xFF\xE1\x00\x04ab\xFF\xFF\xC2\x00\x04cd".to_vec();
        assert_eq!(is_progressive(&mut Cursor::new(&jpeg)), Some(true));
        jpeg[10] = 0xC0;
        assert_eq!(is_progressive(&mut Cursor::new(&jpeg)), Some(false));
        assert_eq!(is_progressive(&mut Cursor::new(&jpeg[..8])), None);
    }
}
