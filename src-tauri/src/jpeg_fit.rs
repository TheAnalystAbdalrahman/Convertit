//! Encodes an image as the best JPEG that fits a number of bytes (#258).
//!
//! The quality is searched by halving, from [`MIN_QUALITY`] to [`MAX_QUALITY`]: about seven
//! encodings an image. The result is the highest quality tried that fits, and the next quality
//! up was tried and did not fit, whether or not size grows steadily with quality. It is not
//! promised to be the highest of all ninety that fits: see [`fit`].
//!
//! A grey image is written with one component. Anything else is written in colour, without its
//! alpha: flatten a transparent image first. Colour is kept at half the size each way
//! (4:2:0), which on photos of documents takes about a twelfth fewer bytes at the same
//! quality than full-size colour.
//!
//! The Huffman tables are the standard ones. Tables made for the image would save about a
//! twentieth more, but this encoder then writes each colour channel as a scan of its own,
//! a layout so rare that some decoders, the `image` crate's among them, read it wrongly.
//! Every JPEG here is one scan, the layout every reader of a PDF knows.

use image::DynamicImage;
use jpeg_encoder::{ChromaSubsamplingMethod, ColorType, Encoder, SamplingFactor};

/// The lowest quality tried. Below about 5 a page is blocks of flat colour, but a small crop
/// can still be worth having at any quality, so the caller decides what is too low.
pub const MIN_QUALITY: u8 = 1;
/// The highest quality tried. Above this a JPEG grows quickly for a difference no reader of a
/// document sees.
pub const MAX_QUALITY: u8 = 90;

/// A JPEG that fits its budget, and the quality it was written at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fitted {
    pub jpeg: Vec<u8>,
    pub quality: u8,
}

/// Why no JPEG was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FitError {
    /// Even the lowest quality is larger than the budget: `smallest` bytes.
    TooSmall { smallest: usize },
    /// The image cannot be written as a JPEG, such as one with no pixels or a side over
    /// 65,535.
    Encode,
}

/// The pixels the encoder is given: grey as it is, anything else as 8-bit RGB.
struct Pixels<'a> {
    data: std::borrow::Cow<'a, [u8]>,
    width: u32,
    height: u32,
    color: ColorType,
}

impl<'a> Pixels<'a> {
    fn of(image: &'a DynamicImage) -> Self {
        let (width, height) = (image.width(), image.height());
        // A buffer may hold more bytes than its pixels take; the encoder wants exactly them.
        let used = |raw: &'a [u8], channels: usize| {
            let length = width as usize * height as usize * channels;
            std::borrow::Cow::Borrowed(&raw[..length])
        };
        match image {
            DynamicImage::ImageLuma8(grey) => Self {
                data: used(grey.as_raw(), 1),
                width,
                height,
                color: ColorType::Luma,
            },
            DynamicImage::ImageRgb8(rgb) => Self {
                data: used(rgb.as_raw(), 3),
                width,
                height,
                color: ColorType::Rgb,
            },
            other => Self {
                data: other.to_rgb8().into_raw().into(),
                width,
                height,
                color: ColorType::Rgb,
            },
        }
    }

    fn encode(&self, quality: u8) -> Result<Vec<u8>, FitError> {
        let side = |side: u32| u16::try_from(side).map_err(|_| FitError::Encode);
        let (width, height) = (side(self.width)?, side(self.height)?);
        let mut out = Vec::new();
        let mut encoder = Encoder::new(&mut out, quality);
        // Colour at half the size each way, averaged: the budget goes to the detail a reader
        // looks at. One scan with the standard tables: see the module's notes.
        encoder.set_sampling_factor(SamplingFactor::R_4_2_0);
        encoder.set_chroma_subsampling_method(ChromaSubsamplingMethod::Average);
        encoder.set_optimized_huffman_tables(false);
        encoder
            .encode(&self.data, width, height, self.color)
            .map_err(|_| FitError::Encode)?;
        Ok(out)
    }
}

/// `image` as a JPEG at `quality`, as [`fit`] would write it.
#[cfg(test)]
pub fn encode(image: &DynamicImage, quality: u8) -> Result<Vec<u8>, FitError> {
    Pixels::of(image).encode(quality)
}

/// `image` as a JPEG of at most `budget` bytes, at the quality the search stops at: it fits,
/// and one quality higher does not. Size nearly always grows with quality; where it does not
/// (a few bytes either way on a tiny or flat image), a still higher quality that happens to
/// fit is not looked for.
pub fn fit(image: &DynamicImage, budget: usize) -> Result<Fitted, FitError> {
    let pixels = Pixels::of(image);
    let lowest = pixels.encode(MIN_QUALITY)?;
    if lowest.len() > budget {
        return Err(FitError::TooSmall {
            smallest: lowest.len(),
        });
    }
    let mut best = Fitted {
        jpeg: lowest,
        quality: MIN_QUALITY,
    };
    // Every quality up to `best.quality` is settled, and so is every one above `high`.
    let mut high = MAX_QUALITY;
    while best.quality < high {
        let quality = best.quality + (high - best.quality).div_ceil(2);
        let jpeg = pixels.encode(quality)?;
        if jpeg.len() <= budget {
            best = Fitted { jpeg, quality };
        } else {
            high = quality - 1;
        }
    }
    Ok(best)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use image::{GrayImage, Rgb, RgbImage, Rgba, RgbaImage};

    /// A picture with smooth areas, edges and noise, so its size depends on the quality.
    pub(crate) fn photo(width: u32, height: u32) -> RgbImage {
        let mut seed = 0x2545_f491u32;
        RgbImage::from_fn(width, height, |x, y| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let noise = (seed % 48) as u8;
            let edge = if (x / 16 + y / 16) % 2 == 0 { 90 } else { 0 };
            Rgb([
                ((x * 255 / width) as u8 / 2).saturating_add(noise),
                ((y * 255 / height) as u8 / 2).saturating_add(edge),
                noise.saturating_add(edge),
            ])
        })
    }

    #[test]
    fn the_result_fits_and_the_next_quality_up_does_not() {
        let image = DynamicImage::ImageRgb8(photo(160, 120));
        let smallest = encode(&image, MIN_QUALITY).unwrap().len();
        let largest = encode(&image, MAX_QUALITY).unwrap().len();
        assert!(smallest < largest);
        for budget in [
            smallest,
            smallest + 1,
            (smallest + largest) / 2,
            largest - 1,
        ] {
            let fitted = fit(&image, budget).unwrap();
            assert!(fitted.jpeg.len() <= budget, "{budget}");
            assert!(fitted.quality < MAX_QUALITY, "{budget}");
            assert_eq!(fitted.jpeg, encode(&image, fitted.quality).unwrap());
            let above = encode(&image, fitted.quality + 1).unwrap();
            assert!(above.len() > budget, "{budget}: {}", fitted.quality);
        }
        // The lowest few qualities can give the same bytes; the highest of them is chosen.
        assert_eq!(fit(&image, smallest).unwrap().jpeg.len(), smallest);
        let middle = fit(&image, (smallest + largest) / 2).unwrap().quality;
        assert!(middle > MIN_QUALITY);
    }

    #[test]
    fn where_size_does_not_grow_with_quality_the_result_still_fits() {
        // A flat image's sizes go up and down by a byte or two from one quality to the next.
        for image in [
            DynamicImage::ImageLuma8(GrayImage::new(8, 1)),
            DynamicImage::ImageRgb8(RgbImage::from_pixel(9, 7, Rgb([255, 0, 128]))),
        ] {
            let sizes: Vec<usize> = (MIN_QUALITY..=MAX_QUALITY)
                .map(|quality| encode(&image, quality).unwrap().len())
                .collect();
            let smallest = sizes[0];
            for budget in smallest..=*sizes.iter().max().unwrap() {
                let fitted = fit(&image, budget).unwrap();
                assert!(fitted.jpeg.len() <= budget, "{budget}");
                let above = usize::from(fitted.quality - MIN_QUALITY) + 1;
                assert!(
                    sizes.get(above).is_none_or(|&size| size > budget),
                    "{budget}"
                );
            }
        }
    }

    #[test]
    fn a_buffer_with_spare_bytes_is_written_as_its_pixels() {
        let rgb = photo(8, 6);
        let mut spare = rgb.as_raw().clone();
        spare.extend([7; 5]);
        let padded = DynamicImage::ImageRgb8(RgbImage::from_raw(8, 6, spare).unwrap());
        let exact = DynamicImage::ImageRgb8(rgb);
        assert_eq!(encode(&padded, 50), encode(&exact, 50));
        assert_eq!(fit(&padded, usize::MAX), fit(&exact, usize::MAX));
        let padded = DynamicImage::ImageLuma8(GrayImage::from_raw(1, 1, vec![9, 0]).unwrap());
        let exact = DynamicImage::ImageLuma8(GrayImage::from_raw(1, 1, vec![9]).unwrap());
        assert_eq!(fit(&padded, usize::MAX), fit(&exact, usize::MAX));
    }

    #[test]
    fn a_generous_budget_stops_at_the_highest_quality() {
        let image = DynamicImage::ImageRgb8(photo(64, 48));
        let largest = encode(&image, MAX_QUALITY).unwrap();
        for budget in [largest.len(), usize::MAX] {
            let fitted = fit(&image, budget).unwrap();
            assert_eq!(fitted.quality, MAX_QUALITY);
            assert_eq!(fitted.jpeg, largest);
        }
    }

    #[test]
    fn a_budget_below_the_lowest_quality_is_reported() {
        let image = DynamicImage::ImageRgb8(photo(64, 48));
        let smallest = encode(&image, MIN_QUALITY).unwrap().len();
        for budget in [0, smallest - 1] {
            assert_eq!(fit(&image, budget), Err(FitError::TooSmall { smallest }));
        }
        let one = DynamicImage::ImageRgb8(RgbImage::new(1, 1));
        let fitted = fit(&one, usize::MAX).unwrap();
        assert_eq!(image::load_from_memory(&fitted.jpeg).unwrap().width(), 1);
        let none = DynamicImage::ImageRgb8(RgbImage::new(0, 0));
        assert_eq!(fit(&none, usize::MAX), Err(FitError::Encode));
    }

    /// The sampling factors of each component in the frame header, as (horizontal, vertical).
    fn sampling(jpeg: &[u8]) -> Vec<(u8, u8)> {
        let at = jpeg.windows(2).position(|pair| pair == [0xff, 0xc0]);
        let frame = &jpeg[at.expect("a baseline frame") + 4..];
        (0..usize::from(frame[5]))
            .map(|index| frame[7 + index * 3])
            .map(|factors| (factors >> 4, factors & 15))
            .collect()
    }

    #[test]
    fn colour_is_kept_at_half_size_and_grey_has_nothing_to_halve() {
        let rgb = photo(65, 47);
        let colour = fit(&DynamicImage::ImageRgb8(rgb.clone()), usize::MAX).unwrap();
        assert_eq!(sampling(&colour.jpeg), [(2, 2), (1, 1), (1, 1)]);
        let read = image::load_from_memory(&colour.jpeg).unwrap();
        assert_eq!((read.width(), read.height()), (65, 47));
        let grey = DynamicImage::ImageRgb8(rgb).into_luma8();
        let grey = fit(&DynamicImage::ImageLuma8(grey), usize::MAX).unwrap();
        assert_eq!(sampling(&grey.jpeg), [(1, 1)]);
    }

    #[test]
    fn what_is_written_reads_back_as_the_picture_in_one_scan() {
        // Odd sizes too: colour at half size has part blocks at the edges.
        for (width, height) in [(160, 120), (65, 47), (428, 309), (1, 1), (17, 8)] {
            let rgb = photo(width, height);
            let grey = DynamicImage::ImageRgb8(rgb.clone()).into_luma8();
            for image in [DynamicImage::ImageRgb8(rgb), DynamicImage::ImageLuma8(grey)] {
                let jpeg = encode(&image, MAX_QUALITY).unwrap();
                let scans = jpeg.windows(2).filter(|pair| pair == &[0xff, 0xda]);
                assert_eq!(scans.count(), 1, "{width} x {height}");
                let back = image::load_from_memory(&jpeg).unwrap();
                assert_eq!((back.width(), back.height()), (width, height));
                let (was, is) = (image.to_rgb8(), back.to_rgb8());
                let apart = was.as_raw().iter().zip(is.as_raw());
                let apart: u64 = apart.map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
                // The noise in the picture costs a few levels a sample; a wrong read, dozens.
                let mean = apart as f64 / was.as_raw().len() as f64;
                assert!(mean < 16.0, "{width} x {height}: {mean}");
            }
        }
    }

    #[test]
    fn a_side_too_long_for_a_jpeg_is_refused() {
        for (width, height) in [(65_536, 1), (1, 65_536)] {
            let image = DynamicImage::ImageLuma8(GrayImage::new(width, height));
            assert_eq!(fit(&image, usize::MAX), Err(FitError::Encode));
        }
        let longest = DynamicImage::ImageLuma8(GrayImage::new(65_535, 1));
        let fitted = fit(&longest, usize::MAX).unwrap();
        assert_eq!(
            image::load_from_memory(&fitted.jpeg).unwrap().width(),
            65_535
        );
    }

    #[test]
    fn grey_stays_one_component_and_other_kinds_are_written_as_rgb() {
        let rgb = photo(64, 48);
        let grey = DynamicImage::ImageLuma8(GrayImage::from_fn(64, 48, |x, y| {
            image::Luma([rgb.get_pixel(x, y).0[0]])
        }));
        let fitted = fit(&grey, usize::MAX).unwrap();
        let read = image::load_from_memory(&fitted.jpeg).unwrap();
        assert_eq!(read.color(), image::ColorType::L8);

        let rgba = DynamicImage::ImageRgba8(RgbaImage::from_fn(64, 48, |x, y| {
            let [r, g, b] = rgb.get_pixel(x, y).0;
            Rgba([r, g, b, 255])
        }));
        let from_rgba = fit(&rgba, usize::MAX).unwrap();
        let from_rgb = fit(&DynamicImage::ImageRgb8(rgb), usize::MAX).unwrap();
        assert_eq!(from_rgba, from_rgb);
        let read = image::load_from_memory(&from_rgba.jpeg).unwrap();
        assert_eq!(read.color(), image::ColorType::Rgb8);
    }
}
