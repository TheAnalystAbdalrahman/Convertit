//! Converts and compresses JPEG, PNG and WebP images locally (#20).
//!
//! A job reads the source, decodes it within fixed limits, turns it the way it is meant to
//! be displayed, encodes it with the chosen preset, writes it into a reserved temporary
//! file next to the source, checks the result by decoding it again and only then publishes
//! it under a free name. The source is only ever read.
//!
//! Metadata policy: only the pixels and the embedded colour profile (ICC) carry over.
//! EXIF (including location and orientation, which is applied to the pixels first), XMP and
//! comments are dropped. JPEG cannot hold transparency, so transparent pixels are laid on
//! white. Animated WebP, and every other format, is refused with a reason.

use std::fs;
use std::io::{self, Cursor, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::codecs::webp::WebPDecoder;
use image::{DynamicImage, ImageBuffer, ImageDecoder, ImageEncoder, ImageReader, Limits};
use serde::{Deserialize, Serialize};

use crate::convert_job::JobEnd;
use crate::output_file::{PublishError, ReservedOutput};
use crate::output_path::OutputPlanner;

/// The most pixels an image may have: about a 12,000 by 8,000 photo.
pub const MAX_PIXELS: u64 = 100_000_000;
/// The largest source file read.
pub const MAX_SOURCE_BYTES: u64 = 256 * 1024 * 1024;
/// Memory the decoder may use, which covers 100 megapixels at 8 bits with alpha.
const MAX_ALLOC: u64 = 1024 * 1024 * 1024;

/// The formats Convertit reads and writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Format {
    Jpeg,
    Png,
    Webp,
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Webp => "webp",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Jpeg => "JPEG",
            Self::Png => "PNG",
            Self::Webp => "WebP",
        }
    }

    /// The widest or tallest image the format can hold.
    fn max_side(self) -> u32 {
        match self {
            Self::Jpeg => 65_535,
            Self::Png => u32::MAX,
            Self::Webp => 16_383,
        }
    }

    fn image_format(self) -> image::ImageFormat {
        match self {
            Self::Jpeg => image::ImageFormat::Jpeg,
            Self::Png => image::ImageFormat::Png,
            Self::Webp => image::ImageFormat::WebP,
        }
    }
}

/// How hard to compress. PNG is always lossless: `Small` only compresses harder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Quality {
    High,
    Balanced,
    Small,
}

impl Quality {
    /// The quality for the lossy encoders, out of 100.
    fn lossy(self) -> u8 {
        match self {
            Self::High => 90,
            Self::Balanced => 80,
            Self::Small => 65,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImagePreset {
    pub format: Format,
    pub quality: Quality,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageError {
    /// A format Convertit does not read, named when it is recognized.
    Unsupported(Option<&'static str>),
    Animated,
    TooLarge {
        width: u32,
        height: u32,
    },
    /// The image is wider or taller than the target format allows.
    TooLargeFor {
        format: Format,
    },
    FileTooLarge,
    /// The file is damaged, truncated or not what its contents claim.
    Unreadable,
    Encode,
    /// The written result did not decode to the expected image.
    CheckFailed,
}

impl std::fmt::Display for ImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported(Some(name)) => write!(
                f,
                "{name} images are not supported. Choose JPEG, PNG or WebP files."
            ),
            Self::Unsupported(None) => {
                f.write_str("This is not a JPEG, PNG or WebP image, so it cannot be converted.")
            }
            Self::Animated => f.write_str(
                "Animated WebP images are not supported: only the first frame would be kept.",
            ),
            Self::TooLarge { width, height } => write!(
                f,
                "This image is {width} by {height} pixels; images up to 100 megapixels are supported."
            ),
            Self::TooLargeFor { format } => write!(
                f,
                "This image is too wide or tall for {}, which allows up to {} pixels a side.",
                format.name(),
                format.max_side()
            ),
            Self::FileTooLarge => f.write_str("This file is larger than 256 MB."),
            Self::Unreadable => f.write_str("The image could not be read. It may be damaged."),
            Self::Encode => f.write_str("The image could not be encoded."),
            Self::CheckFailed => f.write_str("The result did not match the original image."),
        }
    }
}

/// What the first bytes of a file say it is.
pub fn sniff(bytes: &[u8]) -> Result<Format, ImageError> {
    let brand = bytes.get(8..12);
    match bytes {
        [0xFF, 0xD8, 0xFF, ..] => Ok(Format::Jpeg),
        [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n', ..] => Ok(Format::Png),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Ok(Format::Webp),
        [b'G', b'I', b'F', b'8', ..] => Err(ImageError::Unsupported(Some("GIF"))),
        [b'B', b'M', ..] => Err(ImageError::Unsupported(Some("BMP"))),
        [b'I', b'I', 42, 0, ..] | [b'M', b'M', 0, 42, ..] => {
            Err(ImageError::Unsupported(Some("TIFF")))
        }
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => Err(ImageError::Unsupported(match brand {
            Some(b"avif" | b"avis") => Some("AVIF"),
            Some(b"heic" | b"heix" | b"hevc" | b"heim" | b"heis" | b"mif1" | b"msf1") => {
                Some("HEIC")
            }
            _ => None,
        })),
        _ => Err(ImageError::Unsupported(None)),
    }
}

/// A decoded image, turned upright, with the colour profile it carried.
#[derive(Debug)]
pub struct Decoded {
    pub image: DynamicImage,
    pub icc: Option<Vec<u8>>,
}

/// Decodes `bytes` within [`MAX_PIXELS`] and applies its orientation.
pub fn decode(bytes: &[u8]) -> Result<Decoded, ImageError> {
    let format = sniff(bytes)?;
    // The JPEG decoder fills in a cut-off image instead of failing.
    if format == Format::Jpeg && !jpeg_is_complete(bytes) {
        return Err(ImageError::Unreadable);
    }
    // The WebP decoder sizes metadata buffers from chunk headers, and reads a little past
    // the RIFF data, so a damaged header could ask for gigabytes. It only sees the RIFF
    // data, once every chunk in it is known to fit.
    let bytes = match format {
        Format::Webp => webp_riff(bytes)?,
        Format::Jpeg | Format::Png => bytes,
    };
    if format == Format::Webp {
        let decoder = WebPDecoder::new(Cursor::new(bytes)).map_err(|_| ImageError::Unreadable)?;
        if decoder.has_animation() {
            return Err(ImageError::Animated);
        }
    }
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_ALLOC);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format.image_format());
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|_| ImageError::Unreadable)?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(ImageError::TooLarge { width, height });
    }
    let orientation = decoder.orientation().map_err(|_| ImageError::Unreadable)?;
    let icc = decoder.icc_profile().map_err(|_| ImageError::Unreadable)?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(|_| ImageError::Unreadable)?;
    image.apply_orientation(orientation);
    // A profile only describes pixels in its own colour space. The decoder turns CMYK into
    // RGB without it, so such a profile no longer fits and is left out.
    let icc = icc.filter(|profile| match profile_space(profile) {
        Some(ProfileSpace::Rgb) => !is_grey(&image),
        Some(ProfileSpace::Grey) => is_grey(&image),
        None => false,
    });
    if format == Format::Png
        && icc.is_none()
        && let Some(gamma) = png_gamma(bytes)
    {
        to_srgb(&mut image, gamma);
    }
    Ok(Decoded { image, icc })
}

/// A WebP file's RIFF data, without anything after it, when the file holds all of it and
/// every chunk in it lies within it. Animation chunks are refused here, before any decoder
/// runs: the decoder looks inside animation frames, whose nested chunks are not checked.
/// The one image chunk (VP8 or VP8L) must also be as large as the VP8X canvas says, if
/// there is one: the decoder sizes its buffers from the frame, but the pixel limit is
/// checked against the canvas.
fn webp_riff(bytes: &[u8]) -> Result<&[u8], ImageError> {
    let word = |at: u64| -> Option<u64> {
        let at = usize::try_from(at).ok()?;
        let &[a, b, c, d] = bytes.get(at..at.checked_add(4)?)? else {
            return None;
        };
        Some(u64::from(u32::from_le_bytes([a, b, c, d])))
    };
    let riff_end = 8 + word(4).ok_or(ImageError::Unreadable)?;
    if riff_end > bytes.len() as u64 {
        return Err(ImageError::Unreadable);
    }
    let mut at = 12_u64;
    let mut canvas = None;
    let mut frames = Vec::new();
    while at + 8 <= riff_end {
        let tag = &bytes[at as usize..at as usize + 4];
        if tag == b"ANIM" || tag == b"ANMF" {
            return Err(ImageError::Animated);
        }
        let size = word(at + 4).ok_or(ImageError::Unreadable)?;
        let end = at + 8 + size;
        if end > riff_end {
            return Err(ImageError::Unreadable);
        }
        let data = &bytes[at as usize + 8..end as usize];
        match tag {
            // The decoder reads a VP8X header only as the first chunk; another one later
            // would be checked here but ignored there.
            b"VP8X" if at != 12 => return Err(ImageError::Unreadable),
            b"VP8X" => canvas = Some(webp_size(tag, data).ok_or(ImageError::Unreadable)?),
            b"VP8 " | b"VP8L" => frames.push(webp_size(tag, data).ok_or(ImageError::Unreadable)?),
            _ => {}
        }
        at = end + (size & 1);
    }
    match (canvas, frames.as_slice()) {
        (None, [_]) => {}
        (Some(canvas), [frame]) if canvas == *frame => {}
        _ => return Err(ImageError::Unreadable),
    }
    Ok(&bytes[..riff_end as usize])
}

/// The width and height a VP8X canvas, VP8 frame or VP8L frame chunk declares.
fn webp_size(tag: &[u8], data: &[u8]) -> Option<(u32, u32)> {
    let le = |at: usize, len: usize| -> Option<u32> {
        let mut value = 0_u32;
        for (shift, byte) in data.get(at..at + len)?.iter().enumerate() {
            value |= u32::from(*byte) << (8 * shift);
        }
        Some(value)
    };
    match tag {
        // Flags and reserved bytes, then the canvas width and height less one, 24 bits each.
        b"VP8X" => Some((le(4, 3)? + 1, le(7, 3)? + 1)),
        // A frame tag and start code, then 14 bits of width and of height (and 2 of scale).
        b"VP8 " => (data.get(3..6)? == [0x9D, 0x01, 0x2A])
            .then(|| Some((le(6, 2)? & 0x3FFF, le(8, 2)? & 0x3FFF)))?,
        // A signature byte, then 14 bits each of width and height less one.
        b"VP8L" => {
            let bits = (data.first()? == &0x2F).then(|| le(1, 4))??;
            Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProfileSpace {
    Rgb,
    Grey,
}

/// The colour space an ICC profile's header names; `None` for CMYK, others and damage.
fn profile_space(profile: &[u8]) -> Option<ProfileSpace> {
    match profile.get(16..20)? {
        b"RGB " => Some(ProfileSpace::Rgb),
        b"GRAY" => Some(ProfileSpace::Grey),
        _ => None,
    }
}

fn is_grey(image: &DynamicImage) -> bool {
    matches!(
        image.color(),
        image::ColorType::L8
            | image::ColorType::La8
            | image::ColorType::L16
            | image::ColorType::La16
    )
}

/// The gamma a PNG declares in its gAMA chunk, when it differs from sRGB's (about 1/2.2)
/// and no sRGB or colour profile chunk overrides it.
fn png_gamma(bytes: &[u8]) -> Option<f64> {
    let mut at = 8;
    let mut gamma = None;
    while let Some(&[a, b, c, d, t0, t1, t2, t3]) = bytes.get(at..at + 8) {
        let size = u32::from_be_bytes([a, b, c, d]) as usize;
        match &[t0, t1, t2, t3] {
            b"IDAT" | b"IEND" => break,
            b"sRGB" | b"iCCP" => return None,
            b"gAMA" => {
                let value = bytes.get(at + 8..at + 12)?;
                gamma = Some(f64::from(u32::from_be_bytes(value.try_into().ok()?)) / 100_000.0);
            }
            _ => {}
        }
        at = at.checked_add(12 + size)?;
    }
    gamma.filter(|gamma| *gamma > 0.0 && (gamma - 1.0 / 2.2).abs() > 0.01)
}

/// Re-encodes the colour samples of an image stored with `gamma` (sample = light ^ gamma)
/// as sRGB, so it looks the same once the gamma tag is gone. Alpha is left alone.
fn to_srgb(image: &mut DynamicImage, gamma: f64) {
    fn table(max: u32, gamma: f64) -> Vec<u16> {
        (0..=max)
            .map(|value| {
                let light = (f64::from(value) / f64::from(max)).powf(1.0 / gamma);
                let encoded = if light <= 0.003_130_8 {
                    12.92 * light
                } else {
                    1.055 * light.powf(1.0 / 2.4) - 0.055
                };
                (encoded.clamp(0.0, 1.0) * f64::from(max)).round() as u16
            })
            .collect()
    }
    fn apply<P: image::Pixel>(
        buffer: &mut ImageBuffer<P, Vec<P::Subpixel>>,
        colours: usize,
        map: impl Fn(P::Subpixel) -> P::Subpixel,
    ) {
        for pixel in buffer.pixels_mut() {
            for channel in pixel.channels_mut().iter_mut().take(colours) {
                *channel = map(*channel);
            }
        }
    }
    let narrow = table(u32::from(u8::MAX), gamma);
    let wide = || table(u32::from(u16::MAX), gamma);
    let byte = |value: u8| narrow[usize::from(value)] as u8;
    match image {
        DynamicImage::ImageLuma8(buffer) => apply(buffer, 1, byte),
        DynamicImage::ImageLumaA8(buffer) => apply(buffer, 1, byte),
        DynamicImage::ImageRgb8(buffer) => apply(buffer, 3, byte),
        DynamicImage::ImageRgba8(buffer) => apply(buffer, 3, byte),
        DynamicImage::ImageLuma16(buffer) => {
            let wide = wide();
            apply(buffer, 1, |value| wide[usize::from(value)]);
        }
        DynamicImage::ImageLumaA16(buffer) => {
            let wide = wide();
            apply(buffer, 1, |value| wide[usize::from(value)]);
        }
        DynamicImage::ImageRgb16(buffer) => {
            let wide = wide();
            apply(buffer, 3, |value| wide[usize::from(value)]);
        }
        DynamicImage::ImageRgba16(buffer) => {
            let wide = wide();
            apply(buffer, 3, |value| wide[usize::from(value)]);
        }
        _ => {}
    }
}

/// Whether a JPEG's segments and scans run all the way to its end-of-image marker. Data
/// after that marker, which some cameras add, does not matter.
fn jpeg_is_complete(bytes: &[u8]) -> bool {
    let mut at = 2; // After the start-of-image marker.
    loop {
        while bytes.get(at..at + 2) == Some(&[0xFF, 0xFF]) {
            at += 1; // Fill bytes before a marker.
        }
        let Some(&[0xFF, marker]) = bytes.get(at..at + 2) else {
            return false;
        };
        at += 2;
        match marker {
            0xD9 => return true,
            0x01 | 0xD0..=0xD7 => continue,
            _ => {}
        }
        let Some(&[high, low]) = bytes.get(at..at + 2) else {
            return false;
        };
        at += usize::from(u16::from_be_bytes([high, low]));
        if marker == 0xDA {
            // Coded data runs to the next marker that is neither a stuffed 0xFF nor a restart.
            loop {
                match bytes.get(at..at + 2) {
                    Some(&[0xFF, 0x00 | 0xD0..=0xD7]) => at += 2,
                    Some(&[0xFF, 0xFF]) => at += 1,
                    Some(&[0xFF, _]) => break,
                    Some(_) => at += 1,
                    None => return false,
                }
            }
        }
    }
}

/// Encodes `decoded` with `preset`.
pub fn encode(decoded: &Decoded, preset: ImagePreset) -> Result<Vec<u8>, ImageError> {
    let image = &decoded.image;
    let (width, height) = (image.width(), image.height());
    if width.max(height) > preset.format.max_side() {
        return Err(ImageError::TooLargeFor {
            format: preset.format,
        });
    }
    let mut out = Vec::new();
    match preset.format {
        Format::Jpeg => {
            let rgb = flatten_on_white(image);
            let mut encoder = JpegEncoder::new_with_quality(&mut out, preset.quality.lossy());
            if let Some(icc) = rgb_profile(decoded) {
                encoder
                    .set_icc_profile(icc.clone())
                    .map_err(|_| ImageError::Encode)?;
            }
            encoder
                .write_image(rgb.as_raw(), width, height, image::ExtendedColorType::Rgb8)
                .map_err(|_| ImageError::Encode)?;
        }
        Format::Png => {
            let compression = match preset.quality {
                Quality::Small => CompressionType::Best,
                Quality::High | Quality::Balanced => CompressionType::Default,
            };
            let mut encoder =
                PngEncoder::new_with_quality(&mut out, compression, FilterType::Adaptive);
            if let Some(icc) = &decoded.icc {
                encoder
                    .set_icc_profile(icc.clone())
                    .map_err(|_| ImageError::Encode)?;
            }
            // PNG keeps 16 bits and transparency as they are.
            image
                .write_with_encoder(encoder)
                .map_err(|_| ImageError::Encode)?;
        }
        Format::Webp => {
            let quality = f32::from(preset.quality.lossy());
            // An alpha channel with nothing transparent in it is left out.
            let encoded = if has_transparency(image) {
                let rgba = image.to_rgba8();
                webp::Encoder::from_rgba(rgba.as_raw(), width, height).encode(quality)
            } else {
                let rgb = image.to_rgb8();
                webp::Encoder::from_rgb(rgb.as_raw(), width, height).encode(quality)
            };
            out = match &decoded.icc {
                Some(_) if rgb_profile(decoded).is_none() => encoded.to_vec(),
                Some(icc) => with_icc(&encoded, icc, width, height).ok_or(ImageError::Encode)?,
                None => encoded.to_vec(),
            };
        }
    }
    Ok(out)
}

/// The profile, when it describes RGB: JPEG and WebP output is always RGB, so a grey
/// profile does not fit it. PNG keeps grey images grey, and with them a grey profile.
fn rgb_profile(decoded: &Decoded) -> Option<&Vec<u8>> {
    decoded
        .icc
        .as_ref()
        .filter(|profile| profile_space(profile) == Some(ProfileSpace::Rgb))
}

/// The image as 8-bit RGB, with any transparency laid on white.
fn flatten_on_white(image: &DynamicImage) -> image::RgbImage {
    if !image.color().has_alpha() {
        return image.to_rgb8();
    }
    let rgba = image.to_rgba8();
    image::RgbImage::from_fn(image.width(), image.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0;
        let blend = |c: u8| {
            let (c, a) = (u32::from(c), u32::from(a));
            ((c * a + 255 * (255 - a) + 127) / 255) as u8
        };
        image::Rgb([blend(r), blend(g), blend(b)])
    })
}

/// Adds `icc` to a simple WebP file (VP8, VP8L, or VP8X with ALPH and VP8) as the extended
/// format requires: a VP8X header with the ICC flag, then the ICCP chunk, then the image.
fn with_icc(webp: &[u8], icc: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let body = webp.get(12..)?;
    if webp.get(..4)? != b"RIFF" || webp.get(8..12)? != b"WEBP" {
        return None;
    }
    let mut chunks = Vec::new();
    let mut alpha = false;
    let mut at = 0;
    while at + 8 <= body.len() {
        let tag: [u8; 4] = body[at..at + 4].try_into().ok()?;
        let len = u32::from_le_bytes(body[at + 4..at + 8].try_into().ok()?) as usize;
        let end = at + 8 + len + (len & 1);
        let chunk = body.get(at..end.min(body.len()))?;
        match &tag {
            b"VP8X" => {}
            b"ALPH" => {
                alpha = true;
                chunks.push(chunk);
            }
            b"VP8L" => {
                // Lossless frames carry their own alpha flag; keep it.
                alpha |= chunk.get(8 + 4).is_some_and(|byte| byte & 0x10 != 0);
                chunks.push(chunk);
            }
            _ => chunks.push(chunk),
        }
        at = end;
    }
    let chunk = |tag: &[u8; 4], data: &[u8]| -> Option<Vec<u8>> {
        let mut out = tag.to_vec();
        out.extend_from_slice(&u32::try_from(data.len()).ok()?.to_le_bytes());
        out.extend_from_slice(data);
        if data.len() % 2 == 1 {
            out.push(0);
        }
        Some(out)
    };
    let mut vp8x = vec![0x20 | if alpha { 0x10 } else { 0 }, 0, 0, 0];
    vp8x.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
    vp8x.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
    let mut payload = b"WEBP".to_vec();
    payload.extend(chunk(b"VP8X", &vp8x)?);
    payload.extend(chunk(b"ICCP", icc)?);
    for piece in chunks {
        payload.extend_from_slice(piece);
    }
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&u32::try_from(payload.len()).ok()?.to_le_bytes());
    out.extend(payload);
    Some(out)
}

/// Whether any pixel of `image` is not fully opaque at 8 bits. A 16-bit alpha that rounds
/// to fully opaque, as JPEG and WebP store it, does not count.
pub fn has_transparency(image: &DynamicImage) -> bool {
    // The rounding `image` uses from 16 to 8 bits.
    let opaque16 = |alpha: u16| (u32::from(alpha) + 128) / 257 == 255;
    match image {
        DynamicImage::ImageLumaA8(buffer) => buffer.pixels().any(|pixel| pixel.0[1] != u8::MAX),
        DynamicImage::ImageRgba8(buffer) => buffer.pixels().any(|pixel| pixel.0[3] != u8::MAX),
        DynamicImage::ImageLumaA16(buffer) => buffer.pixels().any(|pixel| !opaque16(pixel.0[1])),
        DynamicImage::ImageRgba16(buffer) => buffer.pixels().any(|pixel| !opaque16(pixel.0[3])),
        DynamicImage::ImageRgba32F(buffer) => buffer
            .pixels()
            .any(|pixel| (pixel.0[3] * 255.0).round() < 255.0),
        _ => false,
    }
}

/// Cells across and down in [`look`].
const GRID: u32 = 8;
/// The fewest pixels a cell of [`look`] has a side, so that lossy formats' colour
/// subsampling, which spreads colour over 2 by 2 pixels, averages out within a cell.
const MIN_CELL: u32 = 4;
/// The most a cell's average brightness may differ, out of 255, before a result is refused.
const MAX_CELL_DIFFERENCE: f64 = 40.0;
/// The most the whole image's average red, green or blue may differ, out of 255. Looser,
/// because lossy formats store colour at half resolution and clip what they rebuild, which
/// moves the colour of tiny, saturated details; it still catches swapped or lost colours.
const MAX_MEAN_DIFFERENCE: f64 = 64.0;

/// How an image looks laid on white: the average brightness (luma) of each cell of a grid,
/// and the average colour of the whole image.
#[derive(Debug)]
struct Look {
    cells: Vec<f64>,
    mean: [f64; 3],
}

/// The [`Look`] of `image`, on a grid of up to [`GRID`] by [`GRID`] cells. Images of the
/// same size get the same grid. Brightness is compared cell by cell because lossy formats
/// keep it at full resolution, unlike colour.
fn look(image: &DynamicImage) -> Look {
    use image::GenericImageView;
    let (width, height) = image.dimensions();
    let across = (width / MIN_CELL).clamp(1, GRID) as usize;
    let down = (height / MIN_CELL).clamp(1, GRID) as usize;
    // Sums of up to 100 million values need f64: f32 stops adding once a sum is large.
    let mut cells = vec![(0.0_f64, 0_u64); across * down];
    let mut total = [0.0_f64; 3];
    for (x, y, pixel) in image.pixels() {
        let cell =
            (y as usize * down / height as usize) * across + x as usize * across / width as usize;
        let [r, g, b, a] = pixel.0.map(f64::from);
        let alpha = a / 255.0;
        let [r, g, b] = [r, g, b].map(|channel| channel * alpha + 255.0 * (1.0 - alpha));
        let (sum, count) = &mut cells[cell];
        *sum += 0.299 * r + 0.587 * g + 0.114 * b;
        *count += 1;
        for (total, channel) in total.iter_mut().zip([r, g, b]) {
            *total += channel;
        }
    }
    let pixels = (u64::from(width) * u64::from(height)).max(1) as f64;
    Look {
        cells: cells
            .into_iter()
            .map(|(sum, count)| sum / count.max(1) as f64)
            .collect(),
        mean: total.map(|sum| sum / pixels),
    }
}

/// Checks that `written` is an image of `format` that decodes to the size of `source`,
/// keeps its transparency when the format can hold it, and looks like it.
pub fn check(written: &[u8], source: &DynamicImage, format: Format) -> Result<(), ImageError> {
    let result = decode(written).map_err(|_| ImageError::CheckFailed)?;
    let keeps_transparency = format != Format::Jpeg && has_transparency(source);
    let same_size =
        (result.image.width(), result.image.height()) == (source.width(), source.height());
    if sniff(written) != Ok(format)
        || !same_size
        || has_transparency(&result.image) != keeps_transparency
    {
        return Err(ImageError::CheckFailed);
    }
    let (before, after) = (look(source), look(&result.image));
    let alike = before
        .cells
        .iter()
        .zip(&after.cells)
        .all(|(a, b)| (a - b).abs() <= MAX_CELL_DIFFERENCE)
        && before
            .mean
            .iter()
            .zip(after.mean)
            .all(|(a, b)| (a - b).abs() <= MAX_MEAN_DIFFERENCE);
    if !alike {
        return Err(ImageError::CheckFailed);
    }
    Ok(())
}

/// Reads `source`, at most [`MAX_SOURCE_BYTES`] of it.
fn read_source(source: &Path) -> Result<Vec<u8>, String> {
    let file = fs::File::open(source).map_err(|_| "The image could not be opened.".to_string())?;
    let mut bytes = Vec::new();
    file.take(MAX_SOURCE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "The image could not be read.".to_string())?;
    if bytes.len() as u64 > MAX_SOURCE_BYTES {
        return Err(ImageError::FileTooLarge.to_string());
    }
    Ok(bytes)
}

/// Converts `source` with `preset` into a new file next to it, like
/// [`crate::convert_job::run_job`] does for audio: `reserved` hears about the temporary
/// output before anything is written to it, and setting `cancel` stops the job at the next
/// step. Ends as finished (with whether the result is larger than the source), cancelled
/// or failed; a failure leaves no temporary file behind.
pub fn run_image_job(
    source: &Path,
    preset: ImagePreset,
    cancel: &AtomicBool,
    reserved: &mut dyn FnMut(&ReservedOutput) -> Result<(), String>,
) -> JobEnd {
    let cancelled = || cancel.load(Ordering::SeqCst);
    let stop = |message: String| {
        if cancelled() {
            JobEnd::Cancelled { cleaned: true }
        } else {
            JobEnd::Failed {
                message,
                cleaned: true,
            }
        }
    };
    let bytes = match read_source(source) {
        Ok(bytes) => bytes,
        Err(message) => return stop(message),
    };
    let decoded = match decode(&bytes) {
        Ok(decoded) => decoded,
        Err(error) => return stop(error.to_string()),
    };
    if cancelled() {
        return JobEnd::Cancelled { cleaned: true };
    }
    let encoded = match encode(&decoded, preset) {
        Ok(encoded) => encoded,
        Err(error) => return stop(error.to_string()),
    };
    if cancelled() {
        return JobEnd::Cancelled { cleaned: true };
    }
    let Some(dir) = source.parent() else {
        return stop("The source file has no folder.".into());
    };
    let not_created = |error: PublishError| {
        format!("The output could not be created next to the source. {error}")
    };
    let mut reservation = match ReservedOutput::create(dir) {
        Ok(reservation) => reservation,
        Err(error) => return stop(not_created(error)),
    };
    if let Err(message) = reserved(&reservation) {
        return discard(reservation, cancel, message);
    }
    if let Err(error) = reservation.keep() {
        return discard(reservation, cancel, not_created(error));
    }
    let written = write_all(reservation.temp_path(), &encoded)
        .map_err(|_| "The result could not be written.".to_string())
        .and_then(|()| {
            fs::read(reservation.temp_path())
                .map_err(|_| "The result could not be read back.".to_string())
        })
        .and_then(|written| {
            check(&written, &decoded.image, preset.format).map_err(|error| error.to_string())
        });
    if let Err(message) = written {
        return discard(reservation, cancel, message);
    }
    if cancelled() {
        return discard(reservation, cancel, String::new());
    }
    let larger = encoded.len() > bytes.len();
    let temp = reservation.temp_path().to_path_buf();
    let mut planner = OutputPlanner::new(dir, existing_names(dir));
    let candidates = std::iter::from_fn(|| planner.plan(source, preset.format.extension()).ok());
    match reservation.publish_first_free(candidates) {
        Ok(output) => JobEnd::Finished { output, larger },
        Err(error) => JobEnd::Failed {
            message: error.to_string(),
            cleaned: !matches!(
                error,
                PublishError::OwnershipLost | PublishError::DestinationChanged
            ) && fs::symlink_metadata(&temp)
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound),
        },
    }
}

fn write_all(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn discard(reserved: ReservedOutput, cancel: &AtomicBool, message: String) -> JobEnd {
    let cleaned = reserved.discard().is_ok();
    if cancel.load(Ordering::SeqCst) {
        JobEnd::Cancelled { cleaned }
    } else {
        JobEnd::Failed { message, cleaned }
    }
}

fn existing_names(dir: &Path) -> Vec<std::ffi::OsString> {
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name())
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb, RgbImage, Rgba, RgbaImage};
    use std::path::PathBuf;

    const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../fixtures/images");

    fn fixture(name: &str) -> Vec<u8> {
        fs::read(Path::new(FIXTURES).join(name)).unwrap()
    }

    /// A fresh folder in the system temp folder, removed afterwards.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "convertit-image-{name}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&dir).unwrap();
            // Reservation wants the canonical drive path, not an 8.3 alias.
            let dir = fs::canonicalize(&dir).unwrap();
            let plain = dir
                .to_str()
                .and_then(|s| s.strip_prefix(r"\\?\"))
                .map(PathBuf::from)
                .unwrap_or(dir);
            Self(plain)
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(&self.0)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A smooth, busy picture: colour gradients with a pattern on top.
    fn photo(width: u32, height: u32) -> RgbImage {
        ImageBuffer::from_fn(width, height, |x, y| {
            let wave = ((x * 7 + y * 3) % 32) as u8;
            Rgb([
                (x * 255 / width) as u8 / 2 + wave,
                (y * 255 / height) as u8 / 2 + wave,
                128_u8.wrapping_add(wave * 2),
            ])
        })
    }

    /// The picture with a fully transparent left third and a half transparent middle.
    fn with_holes(width: u32, height: u32) -> RgbaImage {
        let rgb = photo(width, height);
        ImageBuffer::from_fn(width, height, |x, y| {
            let [r, g, b] = rgb.get_pixel(x, y).0;
            let alpha = match x * 3 / width {
                0 => 0,
                1 => 128,
                _ => 255,
            };
            Rgba([r, g, b, alpha])
        })
    }

    fn encoded(image: &DynamicImage, format: Format) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, format.image_format()).unwrap();
        out.into_inner()
    }

    const FORMATS: [Format; 3] = [Format::Jpeg, Format::Png, Format::Webp];
    const QUALITIES: [Quality; 3] = [Quality::High, Quality::Balanced, Quality::Small];

    fn run(source: &Path, preset: ImagePreset) -> JobEnd {
        run_image_job(source, preset, &AtomicBool::new(false), &mut |_| Ok(()))
    }

    fn near(actual: [u8; 3], expected: [u8; 3]) -> bool {
        actual
            .iter()
            .zip(expected)
            .all(|(a, e)| a.abs_diff(e) <= 40)
    }

    #[test]
    fn other_formats_are_refused_by_name() {
        let cases: [(&[u8], Option<&str>); 8] = [
            (b"GIF89a\x01\x00\x01\x00", Some("GIF")),
            (b"BM\x3a\x00\x00\x00", Some("BMP")),
            (b"II*\x00\x08\x00\x00\x00", Some("TIFF")),
            (b"MM\x00*\x00\x00\x00\x08", Some("TIFF")),
            (b"\x00\x00\x00\x1cftypavif\x00\x00", Some("AVIF")),
            (b"\x00\x00\x00\x18ftypheic\x00\x00", Some("HEIC")),
            (b"\x00\x00\x00\x18ftypisom\x00\x00", None),
            (b"%PDF-1.7", None),
        ];
        for (bytes, name) in cases {
            assert_eq!(sniff(bytes), Err(ImageError::Unsupported(name)));
            assert_eq!(decode(bytes).unwrap_err(), ImageError::Unsupported(name));
        }
        assert_eq!(
            ImageError::Unsupported(Some("HEIC")).to_string(),
            "HEIC images are not supported. Choose JPEG, PNG or WebP files."
        );
        assert_eq!(sniff(&[]), Err(ImageError::Unsupported(None)));
    }

    #[test]
    fn presets_use_the_camel_case_names_the_page_sends() {
        let preset: ImagePreset =
            serde_json::from_str(r#"{"format":"webp","quality":"small"}"#).unwrap();
        assert_eq!(
            preset,
            ImagePreset {
                format: Format::Webp,
                quality: Quality::Small
            }
        );
        assert_eq!(
            serde_json::to_string(&ImagePreset {
                format: Format::Jpeg,
                quality: Quality::High
            })
            .unwrap(),
            r#"{"format":"jpeg","quality":"high"}"#
        );
    }

    #[test]
    fn every_format_and_quality_converts_and_keeps_transparency_where_it_can() {
        let sources = [
            (
                "opaque.jpg",
                DynamicImage::ImageRgb8(photo(96, 64)),
                Format::Jpeg,
            ),
            (
                "opaque.webp",
                DynamicImage::ImageRgb8(photo(96, 64)),
                Format::Webp,
            ),
            (
                "holes.png",
                DynamicImage::ImageRgba8(with_holes(96, 64)),
                Format::Png,
            ),
            (
                "holes.webp",
                DynamicImage::ImageRgba8(with_holes(96, 64)),
                Format::Webp,
            ),
        ];
        for (name, image, source_format) in sources {
            let tmp = TempDir::new("matrix");
            let source = tmp.0.join(name);
            let bytes = if source_format == Format::Webp {
                encode(
                    &Decoded {
                        image: image.clone(),
                        icc: None,
                    },
                    ImagePreset {
                        format: Format::Webp,
                        quality: Quality::High,
                    },
                )
                .unwrap()
            } else {
                encoded(&image, source_format)
            };
            fs::write(&source, &bytes).unwrap();
            let transparent = has_transparency(&decode(&bytes).unwrap().image);
            for format in FORMATS {
                for quality in QUALITIES {
                    let preset = ImagePreset { format, quality };
                    let JobEnd::Finished { output, .. } = run(&source, preset) else {
                        panic!("{name} to {preset:?} did not finish");
                    };
                    assert_eq!(output.extension().unwrap(), format.extension());
                    let result = decode(&fs::read(&output).unwrap()).unwrap().image;
                    assert_eq!(
                        (result.width(), result.height()),
                        (96, 64),
                        "{name} {preset:?}"
                    );
                    assert_eq!(
                        has_transparency(&result),
                        transparent && format != Format::Jpeg,
                        "{name} {preset:?}"
                    );
                    if transparent && format == Format::Jpeg {
                        // The transparent third is laid on white.
                        assert!(near(result.to_rgb8().get_pixel(5, 30).0, [255, 255, 255]));
                    }
                    fs::remove_file(&output).unwrap();
                }
            }
            assert_eq!(fs::read(&source).unwrap(), bytes, "{name} changed");
            assert_eq!(tmp.names(), vec![name.to_string()]);
        }
    }

    #[test]
    fn orientation_is_applied_and_exif_with_location_is_dropped() {
        let bytes = fixture("orientation-6.jpg");
        assert!(bytes.windows(4).any(|window| window == b"Exif"));
        let decoded = decode(&bytes).unwrap();
        // Stored 32 by 16 and shown turned clockwise: 16 by 32, with the stored bottom left
        // (blue) now at the top left and the stored top left (red) at the top right.
        assert_eq!((decoded.image.width(), decoded.image.height()), (16, 32));
        let rgb = decoded.image.to_rgb8();
        assert!(near(rgb.get_pixel(3, 3).0, [40, 60, 220]));
        assert!(near(rgb.get_pixel(12, 3).0, [220, 30, 30]));
        assert!(near(rgb.get_pixel(3, 28).0, [255, 255, 255]));
        assert!(near(rgb.get_pixel(12, 28).0, [30, 200, 60]));
        for format in FORMATS {
            let out = encode(
                &decoded,
                ImagePreset {
                    format,
                    quality: Quality::High,
                },
            )
            .unwrap();
            check(&out, &decoded.image, format).unwrap();
            for marker in [&b"Exif"[..], b"fixture camera", b"eXIf"] {
                assert!(
                    !out.windows(marker.len()).any(|window| window == marker),
                    "{format:?} kept {marker:?}"
                );
            }
            let again = decode(&out).unwrap().image;
            assert_eq!((again.width(), again.height()), (16, 32));
            assert!(near(again.to_rgb8().get_pixel(3, 3).0, [40, 60, 220]));
        }
    }

    #[test]
    fn a_cmyk_jpeg_is_read_as_its_colours() {
        let bytes = fixture("cmyk.jpg");
        assert!(bytes.windows(11).any(|window| window == b"ICC_PROFILE"));
        let decoded = decode(&bytes).unwrap();
        // The CMYK profile does not describe the RGB pixels the decoder made.
        assert_eq!(decoded.icc, None);
        assert_eq!((decoded.image.width(), decoded.image.height()), (32, 16));
        let rgb = decoded.image.to_rgb8();
        assert!(
            near(rgb.get_pixel(3, 3).0, [220, 30, 30]),
            "{:?}",
            rgb.get_pixel(3, 3)
        );
        assert!(near(rgb.get_pixel(28, 3).0, [30, 200, 60]));
        assert!(near(rgb.get_pixel(3, 12).0, [40, 60, 220]));
        assert!(near(rgb.get_pixel(28, 12).0, [255, 255, 255]));
    }

    #[test]
    fn animated_webp_is_refused() {
        assert_eq!(
            decode(&fixture("animated.webp")).unwrap_err(),
            ImageError::Animated
        );
    }

    #[test]
    fn sixteen_bit_png_stays_sixteen_bit_and_transparent() {
        let image = DynamicImage::ImageRgba16(ImageBuffer::from_fn(40, 30, |x, y| {
            Rgba([
                x as u16 * 1600,
                y as u16 * 2100,
                40_000,
                if x < 10 { 0 } else { 65_535 },
            ])
        }));
        let decoded = decode(&encoded(&image, Format::Png)).unwrap();
        assert_eq!(decoded.image.color(), image::ColorType::Rgba16);
        for format in FORMATS {
            let preset = ImagePreset {
                format,
                quality: Quality::Small,
            };
            let out = encode(&decoded, preset).unwrap();
            check(&out, &decoded.image, format).unwrap();
            let result = decode(&out).unwrap().image;
            if format == Format::Png {
                assert_eq!(result, decoded.image, "PNG is lossless");
            }
            assert_eq!(has_transparency(&result), format != Format::Jpeg);
        }
    }

    #[test]
    fn an_opaque_alpha_channel_is_not_required_to_survive() {
        let image = DynamicImage::ImageRgba8(ImageBuffer::from_fn(32, 32, |x, y| {
            Rgba([x as u8 * 8, y as u8 * 8, 90, 255])
        }));
        let decoded = Decoded { image, icc: None };
        for format in FORMATS {
            let preset = ImagePreset {
                format,
                quality: Quality::Balanced,
            };
            let out = encode(&decoded, preset).unwrap();
            check(&out, &decoded.image, format).unwrap();
        }
    }

    #[test]
    fn colour_profiles_carry_over() {
        // Decoders hand the profile back as stored; only its header's colour space matters.
        let icc = profile(b"RGB ", 3_001);
        let sources = [
            DynamicImage::ImageRgb8(photo(48, 32)),
            DynamicImage::ImageRgba8(with_holes(48, 32)),
        ];
        for image in sources {
            let decoded = Decoded {
                image,
                icc: Some(icc.clone()),
            };
            for format in FORMATS {
                let out = encode(
                    &decoded,
                    ImagePreset {
                        format,
                        quality: Quality::Balanced,
                    },
                )
                .unwrap();
                check(&out, &decoded.image, format).unwrap();
                assert_eq!(
                    decode(&out).unwrap().icc.as_deref(),
                    Some(&icc[..]),
                    "{format:?}"
                );
            }
        }
    }

    #[test]
    fn damaged_files_fail_and_leave_nothing_behind() {
        let tmp = TempDir::new("damaged");
        let image = DynamicImage::ImageRgb8(photo(64, 64));
        for format in [Format::Png, Format::Webp, Format::Jpeg] {
            let bytes = if format == Format::Webp {
                encode(
                    &Decoded {
                        image: image.clone(),
                        icc: None,
                    },
                    ImagePreset {
                        format,
                        quality: Quality::High,
                    },
                )
                .unwrap()
            } else {
                encoded(&image, format)
            };
            let name = format!("cut.{}", format.extension());
            let source = tmp.0.join(&name);
            fs::write(&source, &bytes[..bytes.len() / 2]).unwrap();
            let end = run(
                &source,
                ImagePreset {
                    format: Format::Png,
                    quality: Quality::High,
                },
            );
            assert!(
                matches!(&end, JobEnd::Failed { cleaned: true, .. }),
                "{format:?}: {end:?}"
            );
            fs::remove_file(&source).unwrap();
        }
        // Data after the end of a JPEG is allowed.
        let mut trailed = encoded(&image, Format::Jpeg);
        trailed.extend_from_slice(b"camera trailer");
        assert!(jpeg_is_complete(&trailed));
        assert!(jpeg_is_complete(&fixture("orientation-6.jpg")));
        assert!(jpeg_is_complete(&fixture("cmyk.jpg")));
        let source = tmp.0.join("notes.gif");
        fs::write(&source, b"GIF89a\x01\x00\x01\x00\x00\x00\x00;").unwrap();
        let JobEnd::Failed { message, cleaned } = run(
            &source,
            ImagePreset {
                format: Format::Png,
                quality: Quality::High,
            },
        ) else {
            panic!("a GIF converted");
        };
        assert!(cleaned);
        assert_eq!(message, ImageError::Unsupported(Some("GIF")).to_string());
        assert_eq!(tmp.names(), vec!["notes.gif".to_string()]);
    }

    /// A stand-in ICC profile of `len` bytes for colour space `space`.
    fn profile(space: &[u8; 4], len: usize) -> Vec<u8> {
        let mut profile: Vec<u8> = (0..=255).cycle().take(len).collect();
        profile[16..20].copy_from_slice(space);
        profile
    }

    fn png_with_profile(image: &DynamicImage, icc: Vec<u8>) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = PngEncoder::new(&mut out);
        encoder.set_icc_profile(icc).unwrap();
        image.write_with_encoder(encoder).unwrap();
        out
    }

    #[test]
    fn a_profile_is_kept_only_for_pixels_in_its_colour_space() {
        let rgb = DynamicImage::ImageRgb8(photo(32, 32));
        let grey = DynamicImage::ImageLuma8(rgb.to_luma8());
        let cmyk = decode(&png_with_profile(&rgb, profile(b"CMYK", 400))).unwrap();
        assert_eq!(cmyk.icc, None);
        let mismatched = decode(&png_with_profile(&grey, profile(b"RGB ", 400))).unwrap();
        assert_eq!(mismatched.icc, None);
        let grey_profile = profile(b"GRAY", 400);
        let decoded = decode(&png_with_profile(&grey, grey_profile.clone())).unwrap();
        assert_eq!(decoded.icc.as_ref(), Some(&grey_profile));
        for format in FORMATS {
            let preset = ImagePreset {
                format,
                quality: Quality::High,
            };
            let out = encode(&decoded, preset).unwrap();
            check(&out, &decoded.image, format).unwrap();
            // Only PNG keeps a grey image grey; JPEG and WebP write RGB.
            let expected = (format == Format::Png).then_some(&grey_profile);
            assert_eq!(decode(&out).unwrap().icc.as_ref(), expected, "{format:?}");
        }
    }

    #[test]
    fn webp_chunks_that_overrun_the_file_are_refused() {
        let decoded = Decoded {
            image: DynamicImage::ImageRgb8(photo(16, 16)),
            icc: Some(profile(b"RGB ", 300)),
        };
        let preset = ImagePreset {
            format: Format::Webp,
            quality: Quality::High,
        };
        let good = encode(&decoded, preset).unwrap();
        assert_eq!(webp_riff(&good), Ok(&good[..]));
        let iccp = good
            .windows(4)
            .position(|window| window == b"ICCP")
            .unwrap();
        let mut huge = good.clone();
        huge[iccp + 4..iccp + 8].copy_from_slice(&0xF000_0000_u32.to_le_bytes());
        assert_eq!(webp_riff(&huge), Err(ImageError::Unreadable));
        assert_eq!(decode(&huge).unwrap_err(), ImageError::Unreadable);
        let mut long_riff = good.clone();
        long_riff[4..8].copy_from_slice(&(good.len() as u32).to_le_bytes());
        assert_eq!(decode(&long_riff).unwrap_err(), ImageError::Unreadable);
        // Trailing bytes after the RIFF data are allowed, but the decoder never sees them,
        // not even a chunk header claiming gigabytes.
        let mut trailed = good.clone();
        trailed.extend_from_slice(b"pad");
        assert_eq!(webp_riff(&trailed), Ok(&good[..]));
        let mut trap = good.clone();
        trap.extend_from_slice(b"ICCP");
        trap.extend_from_slice(&0xF000_0000_u32.to_le_bytes());
        trap.extend_from_slice(&[0; 16]);
        let again = decode(&trap).unwrap();
        assert_eq!(again.icc, decoded.icc);
        assert_eq!(again.image.width(), 16);
        // An animation frame hiding a huge chunk in a file not marked animated: the
        // decoder would look inside the frame, so the file is refused first.
        let mut nested = good.clone();
        nested.extend_from_slice(b"ANMF");
        nested.extend_from_slice(&24_u32.to_le_bytes());
        nested.extend_from_slice(&[0; 16]);
        nested.extend_from_slice(b"EXIF");
        nested.extend_from_slice(&0xF000_0000_u32.to_le_bytes());
        let riff = (nested.len() - 8) as u32;
        nested[4..8].copy_from_slice(&riff.to_le_bytes());
        assert_eq!(webp_riff(&nested), Err(ImageError::Animated));
        assert_eq!(decode(&nested).unwrap_err(), ImageError::Animated);
        // A frame larger than its canvas, or smaller, is refused before decoding.
        let vp8 = good
            .windows(4)
            .position(|window| window == b"VP8 ")
            .unwrap();
        let mut big_frame = good.clone();
        big_frame[vp8 + 14..vp8 + 16].copy_from_slice(&16_383_u16.to_le_bytes());
        big_frame[vp8 + 16..vp8 + 18].copy_from_slice(&16_383_u16.to_le_bytes());
        assert_eq!(webp_riff(&big_frame), Err(ImageError::Unreadable));
        assert_eq!(decode(&big_frame).unwrap_err(), ImageError::Unreadable);
        let vp8x = good
            .windows(4)
            .position(|window| window == b"VP8X")
            .unwrap();
        let mut small_canvas = good.clone();
        small_canvas[vp8x + 12..vp8x + 18].copy_from_slice(&[0; 6]);
        assert_eq!(webp_riff(&small_canvas), Err(ImageError::Unreadable));
        // Without VP8X, the frame's own size meets the pixel limit before decoding.
        let simple = encode(
            &Decoded {
                image: DynamicImage::ImageRgb8(photo(16, 16)),
                icc: None,
            },
            preset,
        )
        .unwrap();
        assert_eq!(&simple[12..16], b"VP8 ");
        let mut huge_simple = simple.clone();
        huge_simple[26..28].copy_from_slice(&16_383_u16.to_le_bytes());
        huge_simple[28..30].copy_from_slice(&16_383_u16.to_le_bytes());
        assert_eq!(
            decode(&huge_simple).unwrap_err(),
            ImageError::TooLarge {
                width: 16_383,
                height: 16_383
            }
        );
        // A second VP8X header, after the image, is refused: the decoder would use the
        // first canvas and the check the second.
        let mut second = good.clone();
        let header = good[vp8x..vp8x + 18].to_vec();
        second.extend_from_slice(&header);
        let riff = (second.len() - 8) as u32;
        second[4..8].copy_from_slice(&riff.to_le_bytes());
        assert_eq!(webp_riff(&second), Err(ImageError::Unreadable));
        // No image chunk at all.
        let mut empty = b"RIFF".to_vec();
        empty.extend_from_slice(&4_u32.to_le_bytes());
        empty.extend_from_slice(b"WEBP");
        assert_eq!(webp_riff(&empty), Err(ImageError::Unreadable));
    }

    #[test]
    fn nearly_opaque_sixteen_bit_alpha_converts_to_eight_bits() {
        let image = DynamicImage::ImageRgba16(ImageBuffer::from_fn(24, 24, |x, y| {
            Rgba([x as u16 * 2_000, y as u16 * 2_000, 30_000, 65_534])
        }));
        assert!(!has_transparency(&image));
        let decoded = decode(&encoded(&image, Format::Png)).unwrap();
        for format in FORMATS {
            let preset = ImagePreset {
                format,
                quality: Quality::Balanced,
            };
            let out = encode(&decoded, preset).unwrap();
            check(&out, &decoded.image, format).unwrap();
        }
        let half =
            DynamicImage::ImageRgba16(ImageBuffer::from_fn(4, 4, |_, _| Rgba([0, 0, 0, 65_406])));
        assert!(has_transparency(&half), "65,406 rounds to 254");
    }

    /// `png` with a chunk of `tag` and `data` added right after IHDR.
    fn with_chunk(png: &[u8], tag: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut chunk = (data.len() as u32).to_be_bytes().to_vec();
        chunk.extend_from_slice(tag);
        chunk.extend_from_slice(data);
        let crc = crc32(&chunk[4..]);
        chunk.extend_from_slice(&crc.to_be_bytes());
        let after_ihdr = 8 + 25;
        [&png[..after_ihdr], &chunk, &png[after_ihdr..]].concat()
    }

    #[test]
    fn a_png_gamma_tag_is_applied_to_the_pixels() {
        let grey = DynamicImage::ImageRgb8(RgbImage::from_pixel(8, 8, Rgb([128, 128, 128])));
        let plain = encoded(&grey, Format::Png);
        let value = |png: &[u8]| decode(png).unwrap().image.to_rgb8().get_pixel(0, 0).0;
        // Gamma 1.0: linear light. Mid grey 128 shows as about 188 in sRGB.
        let linear = with_chunk(&plain, b"gAMA", &100_000_u32.to_be_bytes());
        assert_eq!(value(&linear), [188, 188, 188]);
        // sRGB's own gamma, and an sRGB chunk, leave the pixels alone.
        let usual = with_chunk(&plain, b"gAMA", &45_455_u32.to_be_bytes());
        assert_eq!(value(&usual), [128, 128, 128]);
        let marked = with_chunk(&linear, b"sRGB", &[0]);
        assert_eq!(value(&marked), [128, 128, 128]);
        // Sixteen bits are mapped too, and alpha is not.
        let wide = DynamicImage::ImageRgba16(ImageBuffer::from_pixel(
            4,
            4,
            Rgba([32_896, 0, 65_535, 32_896]),
        ));
        let tagged = with_chunk(
            &encoded(&wide, Format::Png),
            b"gAMA",
            &100_000_u32.to_be_bytes(),
        );
        let DynamicImage::ImageRgba16(buffer) = decode(&tagged).unwrap().image else {
            panic!("not 16-bit RGBA");
        };
        let [r, g, b, a] = buffer.get_pixel(0, 0).0;
        assert_eq!((g, b, a), (0, 65_535, 32_896));
        assert!(r.abs_diff(188 * 257) < 257, "{r}");
        // The converted PNG has no gamma tag and looks the same.
        let out = encode(
            &decode(&linear).unwrap(),
            ImagePreset {
                format: Format::Png,
                quality: Quality::High,
            },
        )
        .unwrap();
        assert!(!out.windows(4).any(|window| window == b"gAMA"));
        assert_eq!(value(&out), [188, 188, 188]);
    }

    #[test]
    fn small_saturated_images_survive_lossy_colour_subsampling() {
        let red = Rgb([255, 0, 0]);
        let blue = Rgb([0, 0, 255]);
        let checker = |width, height| {
            DynamicImage::ImageRgb8(RgbImage::from_fn(width, height, |x, y| {
                if (x + y) % 2 == 0 { red } else { blue }
            }))
        };
        let stripes = DynamicImage::ImageRgb8(RgbImage::from_fn(17, 2, |x, _| {
            if x % 2 == 0 {
                Rgb([0, 255, 0])
            } else {
                Rgb([255, 0, 255])
            }
        }));
        let pair = |a: [u8; 3], b: [u8; 3], across: bool| {
            let (width, height) = if across { (2, 1) } else { (1, 2) };
            DynamicImage::ImageRgb8(RgbImage::from_fn(width, height, |x, y| {
                Rgb(if x + y == 0 { a } else { b })
            }))
        };
        let images = [
            pair([255, 255, 0], [255, 0, 0], false),
            pair([255, 255, 0], [255, 0, 0], true),
            pair([0, 0, 255], [255, 0, 0], false),
            pair([0, 255, 255], [255, 0, 255], true),
            pair([0, 0, 255], [255, 255, 0], false),
            checker(8, 8),
            checker(3, 3),
            checker(1, 1),
            checker(9, 5),
            stripes,
        ];
        for image in images {
            let decoded = Decoded { image, icc: None };
            for format in FORMATS {
                for quality in QUALITIES {
                    let preset = ImagePreset { format, quality };
                    let out = encode(&decoded, preset).unwrap();
                    let size = (decoded.image.width(), decoded.image.height());
                    check(&out, &decoded.image, format)
                        .unwrap_or_else(|error| panic!("{size:?} {preset:?}: {error}"));
                }
            }
        }
    }

    #[test]
    fn large_images_are_measured_without_losing_precision() {
        // 36 million pixels: an f32 sum of the red channel would stop growing at 2^31.
        let flat = DynamicImage::ImageRgb8(RgbImage::from_pixel(6_000, 6_000, Rgb([128, 0, 0])));
        let seen = look(&flat);
        assert!((seen.mean[0] - 128.0).abs() < 0.01, "{:?}", seen.mean);
        assert!(
            seen.cells
                .iter()
                .all(|cell| (cell - 0.299 * 128.0).abs() < 0.01)
        );
    }

    /// The CRC-32 PNG chunks carry.
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = u32::MAX;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    #[test]
    fn images_over_the_pixel_limit_are_refused_before_decoding() {
        let mut png = encoded(&DynamicImage::ImageRgb8(photo(4, 4)), Format::Png);
        // IHDR's width and height follow the 8-byte signature and the chunk's length and tag.
        png[16..20].copy_from_slice(&20_000_u32.to_be_bytes());
        png[20..24].copy_from_slice(&20_000_u32.to_be_bytes());
        let crc = crc32(&png[12..29]);
        png[29..33].copy_from_slice(&crc.to_be_bytes());
        assert_eq!(
            decode(&png).unwrap_err(),
            ImageError::TooLarge {
                width: 20_000,
                height: 20_000
            }
        );
    }

    #[test]
    fn a_target_format_too_small_for_the_image_is_named() {
        let decoded = Decoded {
            image: DynamicImage::ImageRgb8(RgbImage::new(16_384, 1)),
            icc: None,
        };
        let preset = ImagePreset {
            format: Format::Webp,
            quality: Quality::High,
        };
        let error = encode(&decoded, preset).unwrap_err();
        assert_eq!(
            error,
            ImageError::TooLargeFor {
                format: Format::Webp
            }
        );
        assert_eq!(
            error.to_string(),
            "This image is too wide or tall for WebP, which allows up to 16383 pixels a side."
        );
    }

    #[test]
    fn a_result_that_does_not_look_like_the_source_is_refused() {
        // Swapped red and blue keep the brightness pattern but not the colour.
        let warm = DynamicImage::ImageRgb8(RgbImage::from_fn(32, 32, |x, _| {
            Rgb([230, 120 + x as u8, 20])
        }));
        let mut swapped = warm.to_rgb8();
        for pixel in swapped.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        let swapped = encoded(&DynamicImage::ImageRgb8(swapped), Format::Png);
        assert_eq!(
            check(&swapped, &warm, Format::Png),
            Err(ImageError::CheckFailed)
        );
        let source = DynamicImage::ImageRgb8(photo(64, 64));
        let mut flipped = source.clone();
        flipped.apply_orientation(image::metadata::Orientation::Rotate180);
        let out = encoded(&flipped, Format::Png);
        assert_eq!(
            check(&out, &source, Format::Png),
            Err(ImageError::CheckFailed)
        );
        assert_eq!(
            check(&encoded(&source, Format::Png), &source, Format::Jpeg),
            Err(ImageError::CheckFailed),
            "a PNG is not a JPEG"
        );
        check(&encoded(&source, Format::Png), &source, Format::Png).unwrap();
    }

    #[test]
    fn a_larger_result_says_so() {
        let tmp = TempDir::new("larger");
        // A flat PNG compresses to almost nothing; JPEG headers alone outweigh it.
        let flat = tmp.0.join("flat.png");
        fs::write(
            &flat,
            encoded(
                &DynamicImage::ImageRgb8(RgbImage::from_pixel(64, 64, Rgb([9, 9, 9]))),
                Format::Png,
            ),
        )
        .unwrap();
        let preset = ImagePreset {
            format: Format::Jpeg,
            quality: Quality::High,
        };
        let JobEnd::Finished { output, larger } = run(&flat, preset) else {
            panic!("did not finish");
        };
        assert!(larger);
        assert!(fs::metadata(&output).unwrap().len() > fs::metadata(&flat).unwrap().len());
        // A busy PNG turned into a small JPEG shrinks.
        let busy = tmp.0.join("busy.png");
        fs::write(
            &busy,
            encoded(&DynamicImage::ImageRgb8(photo(256, 256)), Format::Png),
        )
        .unwrap();
        let small = ImagePreset {
            format: Format::Jpeg,
            quality: Quality::Small,
        };
        let JobEnd::Finished { output, larger } = run(&busy, small) else {
            panic!("did not finish");
        };
        assert!(!larger);
        assert!(fs::metadata(&output).unwrap().len() < fs::metadata(&busy).unwrap().len());
        assert_eq!(output.file_name().unwrap(), "busy.jpg");
    }

    #[test]
    fn an_existing_name_is_not_overwritten() {
        let tmp = TempDir::new("names");
        let source = tmp.0.join("photo.png");
        fs::write(
            &source,
            encoded(&DynamicImage::ImageRgb8(photo(32, 32)), Format::Png),
        )
        .unwrap();
        fs::write(tmp.0.join("photo.webp"), b"someone else's file").unwrap();
        let preset = ImagePreset {
            format: Format::Webp,
            quality: Quality::Balanced,
        };
        let JobEnd::Finished { output, .. } = run(&source, preset) else {
            panic!("did not finish");
        };
        assert_ne!(output.file_name().unwrap(), "photo.webp");
        assert_eq!(
            fs::read(tmp.0.join("photo.webp")).unwrap(),
            b"someone else's file"
        );
    }

    #[test]
    fn cancelling_stops_the_job_without_leaving_files() {
        let tmp = TempDir::new("cancel");
        let source = tmp.0.join("photo.png");
        fs::write(
            &source,
            encoded(&DynamicImage::ImageRgb8(photo(32, 32)), Format::Png),
        )
        .unwrap();
        let preset = ImagePreset {
            format: Format::Jpeg,
            quality: Quality::High,
        };
        let cancel = AtomicBool::new(true);
        let end = run_image_job(&source, preset, &cancel, &mut |_| Ok(()));
        assert!(matches!(end, JobEnd::Cancelled { cleaned: true }));
        // Cancelled once the temporary file exists.
        let cancel = AtomicBool::new(false);
        let end = run_image_job(&source, preset, &cancel, &mut |reserved| {
            assert!(reserved.temp_path().exists());
            cancel.store(true, Ordering::SeqCst);
            Ok(())
        });
        assert!(
            matches!(end, JobEnd::Cancelled { cleaned: true }),
            "{end:?}"
        );
        assert_eq!(tmp.names(), vec!["photo.png".to_string()]);
    }
}
