//! The one resize behind every derivative and every IIIF answer.
//!
//! `fast_image_resize` runs the `image` crate's triangle filter with the SIMD
//! instructions the processor has, or without them, and gives the same pixels to
//! within one level of 255. The decoders' limits on size and memory have already
//! acted: this module only sees a decoded picture.

use fast_image_resize::images::CroppedImage;
use fast_image_resize::{FilterType as Fast, ResizeAlg, ResizeError, ResizeOptions, Resizer};
use image::DynamicImage;
use image::imageops::FilterType;

/// The part `(x, y, width, height)` of `source` at the size
/// `(to_width, to_height)`. A picture type `fast_image_resize` does not take is
/// resized by the `image` crate.
pub(crate) fn part(
    source: &DynamicImage,
    area: (u32, u32, u32, u32),
    (to_width, to_height): (u32, u32),
) -> DynamicImage {
    fast(source, area, (to_width, to_height)).unwrap_or_else(|_| {
        let (x, y, width, height) = area;
        source
            .crop_imm(x, y, width, height)
            .resize_exact(to_width, to_height, FilterType::Triangle)
    })
}

fn fast(
    source: &DynamicImage,
    (x, y, width, height): (u32, u32, u32, u32),
    (to_width, to_height): (u32, u32),
) -> Result<DynamicImage, ResizeError> {
    // Not `ResizeOptions::crop`: its filter reads past the edge of the crop, so
    // the border of a square would show pixels from outside it.
    let area = CroppedImage::new(source, x, y, width, height)?;
    // Alpha is resized as one more channel, as the `image` crate does.
    let options = ResizeOptions::new()
        .resize_alg(ResizeAlg::Convolution(Fast::Bilinear))
        .use_alpha(false);
    let mut resized = DynamicImage::new(to_width, to_height, source.color());
    Resizer::new().resize(&area, &mut resized, &options)?;
    Ok(resized)
}

#[cfg(test)]
mod tests {
    use image::{DynamicImage, ImageBuffer, Rgba};

    use super::super::{derivatives, encode_jpeg, scale_to_fit, square};
    use super::*;

    /// Turns a picture into one source type.
    type Shape = fn(DynamicImage) -> DynamicImage;

    /// A made-up picture with an edge at every pixel, different in each
    /// channel and with a different transparency: the hardest case for two
    /// filters to agree on. `shape` turns it into the source type under test.
    fn busy(width: u32, height: u32, shape: Shape) -> DynamicImage {
        let mut state = 0x2545_f491_u32;
        shape(DynamicImage::ImageRgba16(ImageBuffer::from_fn(
            width,
            height,
            |_, _| {
                Rgba([(); 4].map(|()| {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    (state >> 8) as u16
                }))
            },
        )))
    }

    /// Each source type a decoder of the thumbnailer produces.
    const SHAPES: [(&str, Shape); 10] = [
        ("L8", |image| image.to_luma8().into()),
        ("LA8", |image| image.to_luma_alpha8().into()),
        ("RGB8", |image| image.to_rgb8().into()),
        ("RGBA8", |image| image.to_rgba8().into()),
        ("L16", |image| image.to_luma16().into()),
        ("LA16", |image| image.to_luma_alpha16().into()),
        ("RGB16", |image| image.to_rgb16().into()),
        ("RGBA16", |image| image.to_rgba16().into()),
        ("RGB32F", |image| image.to_rgb32f().into()),
        ("RGBA32F", |image| image.to_rgba32f().into()),
    ];

    /// Large, medium and square of `source` as the `image` crate alone makes
    /// them, at the sizes given.
    fn reference(source: &DynamicImage, sizes: [(u32, u32); 2]) -> [DynamicImage; 3] {
        let (width, height) = (source.width(), source.height());
        let side = width.min(height);
        let centre = source.crop_imm((width - side) / 2, (height - side) / 2, side, side);
        let [large, medium] =
            sizes.map(|(width, height)| source.resize_exact(width, height, FilterType::Triangle));
        [
            large,
            medium,
            centre.resize_exact(200, 200, FilterType::Triangle),
        ]
    }

    /// The largest difference between two pictures in 8-bit levels, the
    /// depth the JPEG encoder is given.
    fn levels_apart(one: &DynamicImage, other: &DynamicImage) -> u8 {
        assert_eq!(one.color(), other.color());
        assert_eq!(
            (one.width(), one.height()),
            (other.width(), other.height()),
            "size"
        );
        let (one, other) = (one.to_rgba8(), other.to_rgba8());
        one.as_raw()
            .iter()
            .zip(other.as_raw())
            .map(|(one, other)| one.abs_diff(*other))
            .max()
            .unwrap_or(0)
    }

    /// Every source type and awkward shape gets the pixels the `image`
    /// crate's triangle filter gives, before JPEG, to within one level. The
    /// square is where a filter that looks past the crop would show.
    #[test]
    fn every_source_type_matches_the_image_crate_to_one_level() {
        for (width, height, sizes) in [
            (900, 450, [(800, 400), (400, 200)]),
            (4000, 100, [(800, 20), (400, 10)]),
            (150, 90, [(150, 90), (150, 90)]),
            (1, 900, [(1, 800), (1, 400)]),
            (900, 1, [(800, 1), (400, 1)]),
            (1, 1, [(1, 1), (1, 1)]),
        ] {
            for (name, shape) in SHAPES {
                let source = busy(width, height, shape);
                let made = [
                    scale_to_fit(&source, 800),
                    scale_to_fit(&source, 400),
                    square(&source, 200),
                ];
                let kinds = ["large", "medium", "square"];
                for ((made, wanted), kind) in made.iter().zip(reference(&source, sizes)).zip(kinds)
                {
                    let apart = levels_apart(made, &wanted);
                    assert!(
                        apart <= 1,
                        "{name} {width}x{height} {kind}: {apart} levels apart"
                    );
                }
            }
        }
    }

    /// Each derivative is made from the original. A medium made from the large
    /// one would be 294 wide: 1100 * 400 / 1500 is 293.3, half of 587 is not.
    #[test]
    fn every_size_comes_from_the_original() {
        let source = DynamicImage::new_luma8(1100, 1500);
        let sizes: Vec<_> = derivatives(&source)
            .expect("derivatives")
            .iter()
            .map(|(_, jpeg)| image::load_from_memory(jpeg).expect("decode"))
            .map(|made| (made.width(), made.height()))
            .collect();
        assert_eq!(sizes, [(587, 800), (293, 400), (200, 200)]);
    }

    /// Transparent pixels hold black in this source; each derivative shows
    /// white there, and the opaque part keeps its colour.
    #[test]
    fn transparent_pixels_turn_white() {
        let source = DynamicImage::ImageRgba8(ImageBuffer::from_fn(1000, 1000, |_, y| {
            if y < 500 {
                Rgba([0, 0, 0, 0])
            } else {
                Rgba([200, 30, 30, 255])
            }
        }));
        for made in [scale_to_fit(&source, 400), square(&source, 200)] {
            let jpeg = encode_jpeg(&made).expect("encode");
            let shown = image::load_from_memory(&jpeg).expect("decode").to_rgb8();
            let (x, height) = (shown.width() / 2, shown.height());
            let [above, below] = [height / 4, height * 3 / 4].map(|y| shown.get_pixel(x, y).0);
            assert!(above.iter().all(|level| *level >= 253), "{above:?}");
            assert!(
                below
                    .iter()
                    .zip([200, 30, 30])
                    .all(|(level, wanted)| level.abs_diff(wanted) <= 4),
                "{below:?}"
            );
        }
    }
}
