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
use std::io::{self, BufRead, BufReader, Cursor, Read, Seek, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::codecs::webp::WebPDecoder;
use image::{DynamicImage, ImageBuffer, ImageDecoder, ImageEncoder, ImageReader, Limits};
use serde::{Deserialize, Serialize};

use crate::convert_job::JobEnd;
use crate::heif_decode;
use crate::heif_engine::HeifEngine;
use crate::output_file::{PublishError, ReservedOutput, drive_full};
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

/// Stored only as its format and quality: a stored object with any other field is some other
/// preset, never this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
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
    /// Over [`MAX_PIXELS`], or over the HEIC and AVIF helper's memory limits, refused before
    /// its size was read out.
    TooManyPixels,
    /// A HEIC or AVIF image that uses something Convertit cannot read, such as an unknown
    /// colour description.
    UnsupportedFeature,
    /// An HDR image, which needs tone mapping to convert.
    Hdr,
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
                "{name} images are not supported. Choose JPEG, PNG, WebP, HEIC or AVIF files."
            ),
            Self::Unsupported(None) => {
                f.write_str("This is not a JPEG, PNG, WebP, HEIC or AVIF image, so it cannot be converted.")
            }
            Self::Animated => f.write_str(
                "Animated WebP images are not supported: only the first frame would be kept.",
            ),
            Self::TooLarge { width, height } => write!(
                f,
                "This image is {width} by {height} pixels; images up to 100 megapixels are supported."
            ),
            Self::TooManyPixels => {
                f.write_str("This image is too large: it has more than 100 megapixels, or needs more memory than Convertit allows.")
            }
            Self::UnsupportedFeature => f.write_str(
                "This HEIC or AVIF image uses a feature Convertit cannot read, so it cannot be converted.",
            ),
            Self::Hdr => f.write_str(
                "HDR images are not supported yet: converting them needs tone mapping, which Convertit does not do.",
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
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => Err(ImageError::Unsupported(heif_kind(bytes))),
        _ => Err(ImageError::Unsupported(None)),
    }
}

/// "AVIF" or "HEIC" when the first bytes of a file say it is one, by its major brand. These
/// are read by the HEIC and AVIF helper (`heif_decode`), not by [`decode`].
pub(crate) fn heif_kind(bytes: &[u8]) -> Option<&'static str> {
    if bytes.get(4..8) != Some(b"ftyp") {
        return None;
    }
    match bytes.get(8..12) {
        Some(b"avif" | b"avis") => Some("AVIF"),
        Some(b"heic" | b"heix" | b"hevc" | b"heim" | b"heis" | b"mif1" | b"msf1") => Some("HEIC"),
        _ => None,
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
    // The JPEG decoder fills in missing data instead of failing.
    if format == Format::Jpeg && !jpeg_is_complete(bytes) {
        return Err(ImageError::Unreadable);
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
pub(crate) enum ProfileSpace {
    Rgb,
    Grey,
}

/// The colour space an ICC profile's header names; `None` for CMYK, others and damage.
pub(crate) fn profile_space(profile: &[u8]) -> Option<ProfileSpace> {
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

/// Whether a JPEG holds everything its headers promise: every segment in full, in every
/// scan the coded data of every block, and for every colour component at least its DC
/// coefficients, up to the end-of-image marker. The JPEG decoder notices neither a file cut
/// short, nor a scan whose data stops before its last block, nor a component no scan sends;
/// it fills what is missing with grey. The DC rule is the one libjpeg's encoder applies to
/// scan scripts: a sequential file sends every component, and a progressive file may stop
/// refining early, so one that ends after a whole scan is a valid, coarser image. The coded
/// data is walked here: each block's Huffman codes are read, without computing any pixels,
/// and the data must not run into a marker or the end of the file first. What libjpeg tolerates is tolerated here:
/// bytes after a scan's last block or after the end-of-image marker, and coefficient runs
/// past the end of a block. Baseline, extended and progressive Huffman JPEGs are walked;
/// other kinds, which the decoder does not read either, are refused.
fn jpeg_is_complete(bytes: &[u8]) -> bool {
    walk_jpeg(bytes).is_some()
}

fn walk_jpeg(bytes: &[u8]) -> Option<()> {
    let mut tables = HuffmanTables::default();
    let mut frame: Option<JpegFrame> = None;
    let mut restart_interval = 0;
    let mut at = 2; // After the start-of-image marker.
    loop {
        while bytes.get(at..at + 2) == Some(&[0xFF, 0xFF]) {
            at += 1; // Fill bytes before a marker.
        }
        let &[0xFF, marker] = bytes.get(at..at + 2)? else {
            return None;
        };
        at += 2;
        match marker {
            0xD9 => return frame?.complete().then_some(()),
            0x01 | 0xD0..=0xD7 => continue,
            _ => {}
        }
        let &[high, low] = bytes.get(at..at + 2)? else {
            return None;
        };
        let length = usize::from(u16::from_be_bytes([high, low]));
        let segment = bytes.get(at + 2..at + length)?;
        at += length;
        match marker {
            0xC4 => tables.define(segment)?,
            0xDD => {
                let &[high, low, ..] = segment else {
                    return None;
                };
                restart_interval = usize::from(u16::from_be_bytes([high, low]));
            }
            0xC0..=0xC2 => frame = Some(JpegFrame::new(segment, marker == 0xC2)?),
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return None,
            0xDA => {
                let mut coded = CodedBits::new(bytes, at);
                frame
                    .as_mut()?
                    .walk_scan(segment, &tables, restart_interval, &mut coded)?;
                at = coded.next_marker()?;
            }
            _ => {}
        }
    }
}

/// The coded data of a scan, read a bit at a time. Each 0xFF data byte is followed by a
/// stuffed zero; any other byte after 0xFF makes a marker, where the data ends.
struct CodedBits<'a> {
    bytes: &'a [u8],
    at: usize,
    byte: u8,
    left: u8,
}

impl<'a> CodedBits<'a> {
    fn new(bytes: &'a [u8], at: usize) -> Self {
        Self {
            bytes,
            at,
            byte: 0,
            left: 0,
        }
    }

    /// The next bit, or `None` when the data has run into a marker or the end of the file.
    fn bit(&mut self) -> Option<u32> {
        if self.left == 0 {
            let byte = *self.bytes.get(self.at)?;
            if byte == 0xFF {
                if *self.bytes.get(self.at + 1)? != 0 {
                    return None;
                }
                self.at += 2;
            } else {
                self.at += 1;
            }
            self.byte = byte;
            self.left = 8;
        }
        self.left -= 1;
        Some(u32::from(self.byte >> self.left & 1))
    }

    /// The next `count` bits as a number.
    fn value(&mut self, count: u8) -> Option<u32> {
        (0..count).try_fold(0, |value, _| Some(value << 1 | self.bit()?))
    }

    /// Where the next marker starts, skipping what is left of the current byte and any
    /// bytes before the marker.
    fn next_marker(&mut self) -> Option<usize> {
        self.left = 0;
        loop {
            match self.bytes.get(self.at..self.at + 2)? {
                [0xFF, 0x00] => self.at += 2,
                [0xFF, 0xFF] => self.at += 1,
                [0xFF, _] => return Some(self.at),
                _ => self.at += 1,
            }
        }
    }

    /// Moves past the restart marker that must come next.
    fn restart(&mut self) -> Option<()> {
        let at = self.next_marker()?;
        let &[0xFF, 0xD0..=0xD7] = self.bytes.get(at..at + 2)? else {
            return None;
        };
        self.at = at + 2;
        Some(())
    }
}

/// A Huffman table, as a count of codes of each length from 1 to 16 bits and the symbols
/// they stand for, in code order.
struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u8>,
}

impl Huffman {
    /// Reads one code and returns its symbol, or `None` for a code the table lacks.
    fn decode(&self, coded: &mut CodedBits) -> Option<u8> {
        // Canonical codes: those of each length follow on from the shorter ones.
        let (mut code, mut first, mut index) = (0_u32, 0_u32, 0_usize);
        for &count in &self.counts {
            code |= coded.bit()?;
            let count = u32::from(count);
            if code - first < count {
                return self.symbols.get(index + (code - first) as usize).copied();
            }
            index += count as usize;
            first = (first + count) << 1;
            code <<= 1;
        }
        None
    }
}

#[derive(Default)]
struct HuffmanTables {
    dc: [Option<Huffman>; 4],
    ac: [Option<Huffman>; 4],
}

impl HuffmanTables {
    fn define(&mut self, mut segment: &[u8]) -> Option<()> {
        while let Some((&class_and_id, rest)) = segment.split_first() {
            let mut counts = [0; 16];
            for (count, &stored) in counts.iter_mut().zip(rest.get(..16)?) {
                *count = u16::from(stored);
            }
            let total = counts
                .iter()
                .map(|&count| usize::from(count))
                .sum::<usize>();
            let symbols = rest.get(16..16 + total)?.to_vec();
            let table = Some(Huffman { counts, symbols });
            let id = usize::from(class_and_id & 0x0F);
            match class_and_id >> 4 {
                0 => *self.dc.get_mut(id)? = table,
                1 => *self.ac.get_mut(id)? = table,
                _ => return None,
            }
            segment = &rest[16 + total..];
        }
        Some(())
    }
}

struct JpegComponent {
    id: u8,
    across: usize,
    down: usize,
    /// Blocks across and down in the component's own grid.
    blocks_wide: usize,
    blocks_high: usize,
    /// For progressive frames: which coefficients (1 to 63) of each block are not zero
    /// so far, which decides how many bits a refinement scan holds for the block.
    nonzero: Vec<u64>,
    /// Whether a scan has sent the component's DC coefficients.
    dc_sent: bool,
}

struct JpegFrame {
    progressive: bool,
    mcus_wide: usize,
    mcus_high: usize,
    components: Vec<JpegComponent>,
}

/// What a scan holds for each block.
#[derive(Clone, Copy)]
enum ScanPass {
    /// Every coefficient, in a baseline or extended frame.
    Sequential,
    DcFirst,
    DcRefine,
    AcFirst,
    AcRefine,
}

impl JpegFrame {
    fn new(segment: &[u8], progressive: bool) -> Option<Self> {
        let &[_precision, h1, h0, w1, w0, count, ref specs @ ..] = segment else {
            return None;
        };
        let height = usize::from(u16::from_be_bytes([h1, h0]));
        let width = usize::from(u16::from_be_bytes([w1, w0]));
        // The pixel limit also bounds the memory a progressive walk needs.
        if width == 0 || height == 0 || (width * height) as u64 > MAX_PIXELS || count == 0 {
            return None;
        }
        let specs = specs.get(..3 * usize::from(count))?;
        let sampling = |spec: &[u8]| (usize::from(spec[1] >> 4), usize::from(spec[1] & 0x0F));
        if specs
            .chunks(3)
            .map(sampling)
            .any(|(across, down)| !(1..=4).contains(&across) || !(1..=4).contains(&down))
        {
            return None;
        }
        let most_across = specs.chunks(3).map(|spec| sampling(spec).0).max()?;
        let most_down = specs.chunks(3).map(|spec| sampling(spec).1).max()?;
        let components = specs
            .chunks(3)
            .map(|spec| {
                let (across, down) = sampling(spec);
                JpegComponent {
                    id: spec[0],
                    across,
                    down,
                    blocks_wide: (width * across).div_ceil(most_across).div_ceil(8),
                    blocks_high: (height * down).div_ceil(most_down).div_ceil(8),
                    nonzero: Vec::new(),
                    dc_sent: false,
                }
            })
            .collect();
        Some(Self {
            progressive,
            mcus_wide: width.div_ceil(8 * most_across),
            mcus_high: height.div_ceil(8 * most_down),
            components,
        })
    }

    /// Whether scans have sent the DC coefficients of every component.
    fn complete(&self) -> bool {
        self.components.iter().all(|component| component.dc_sent)
    }

    /// Reads the coded data of every block of the scan the `segment` header describes.
    fn walk_scan(
        &mut self,
        segment: &[u8],
        tables: &HuffmanTables,
        restart_interval: usize,
        coded: &mut CodedBits,
    ) -> Option<()> {
        let (&count, rest) = segment.split_first()?;
        let count = usize::from(count);
        let &[start, end, approximation] = rest.get(2 * count..2 * count + 3)? else {
            return None;
        };
        let (start, end, refining) = (u32::from(start), u32::from(end), approximation >> 4 != 0);
        let pass = match (self.progressive, start, refining) {
            (false, _, _) => ScanPass::Sequential,
            (true, 0, false) if end == 0 => ScanPass::DcFirst,
            (true, 0, true) if end == 0 => ScanPass::DcRefine,
            (true, 1.., false) if end <= 63 && start <= end && count == 1 => ScanPass::AcFirst,
            (true, 1.., true) if end <= 63 && start <= end && count == 1 => ScanPass::AcRefine,
            _ => return None,
        };
        let needs_dc = matches!(pass, ScanPass::Sequential | ScanPass::DcFirst);
        let needs_ac = matches!(
            pass,
            ScanPass::Sequential | ScanPass::AcFirst | ScanPass::AcRefine
        );
        let mut members = Vec::with_capacity(count);
        for spec in rest.get(..2 * count)?.chunks(2) {
            let index = self.components.iter().position(|c| c.id == spec[0])?;
            let dc = tables.dc.get(usize::from(spec[1] >> 4))?.as_ref();
            let ac = tables.ac.get(usize::from(spec[1] & 0x0F))?.as_ref();
            if (needs_dc && dc.is_none()) || (needs_ac && ac.is_none()) {
                return None;
            }
            members.push((index, dc, ac));
        }
        // Sequential and DC scans send DC; a short scan fails the whole walk anyway.
        if matches!(pass, ScanPass::Sequential | ScanPass::DcFirst) {
            for &(index, ..) in &members {
                self.components[index].dc_sent = true;
            }
        }
        let &[(first, ..)] = members.as_slice() else {
            // Several components: interleaved, in whole MCUs.
            if members.is_empty() {
                return None;
            }
            let mut walk = BlockWalk::new(pass, start, end);
            for mcu in 0..self.mcus_wide * self.mcus_high {
                if restart_interval > 0 && mcu > 0 && mcu % restart_interval == 0 {
                    coded.restart()?;
                    walk.eob_run = 0;
                }
                for &(index, dc, ac) in &members {
                    let component = &self.components[index];
                    for _ in 0..component.across * component.down {
                        walk.block(coded, dc, ac, &mut 0)?;
                    }
                }
            }
            return Some(());
        };
        // One component: its own grid of blocks, one block per MCU.
        let (_, dc, ac) = members[0];
        let component = &mut self.components[first];
        let blocks = component.blocks_wide * component.blocks_high;
        if matches!(pass, ScanPass::AcFirst | ScanPass::AcRefine) && component.nonzero.is_empty() {
            component.nonzero = vec![0; blocks];
        }
        let mut walk = BlockWalk::new(pass, start, end);
        let mut unused = 0;
        for block in 0..blocks {
            if restart_interval > 0 && block > 0 && block % restart_interval == 0 {
                coded.restart()?;
                walk.eob_run = 0;
            }
            let nonzero = component.nonzero.get_mut(block).unwrap_or(&mut unused);
            walk.block(coded, dc, ac, nonzero)?;
        }
        Some(())
    }
}

/// Reads blocks of one scan, following libjpeg's Huffman decoding.
struct BlockWalk {
    pass: ScanPass,
    start: u32,
    end: u32,
    /// Blocks still to come that have no more coefficients in this scan.
    eob_run: u32,
}

impl BlockWalk {
    fn new(pass: ScanPass, start: u32, end: u32) -> Self {
        Self {
            pass,
            start,
            end,
            eob_run: 0,
        }
    }

    fn block(
        &mut self,
        coded: &mut CodedBits,
        dc: Option<&Huffman>,
        ac: Option<&Huffman>,
        nonzero: &mut u64,
    ) -> Option<()> {
        match self.pass {
            ScanPass::Sequential => {
                Self::dc(coded, dc?)?;
                let ac = ac?;
                let mut k = 1;
                while k < 64 {
                    let symbol = ac.decode(coded)?;
                    let (run, size) = (u32::from(symbol >> 4), symbol & 0x0F);
                    if size == 0 && run != 15 {
                        break;
                    }
                    coded.value(size)?;
                    k += run + 1;
                }
            }
            ScanPass::DcFirst => Self::dc(coded, dc?)?,
            ScanPass::DcRefine => {
                coded.bit()?;
            }
            ScanPass::AcFirst => {
                if self.eob_run > 0 {
                    self.eob_run -= 1;
                    return Some(());
                }
                let ac = ac?;
                let mut k = self.start;
                while k <= self.end {
                    let symbol = ac.decode(coded)?;
                    let (run, size) = (u32::from(symbol >> 4), symbol & 0x0F);
                    if size == 0 && run != 15 {
                        self.eob_run = (1 << run) - 1 + coded.value(run as u8)?;
                        break;
                    }
                    k += run;
                    coded.value(size)?;
                    if size != 0 && k <= 63 {
                        *nonzero |= 1 << k;
                    }
                    k += 1;
                }
            }
            ScanPass::AcRefine => {
                let is_set = |nonzero: u64, k: u32| k <= 63 && nonzero >> k & 1 == 1;
                let mut k = self.start;
                if self.eob_run == 0 {
                    let ac = ac?;
                    while k <= self.end {
                        let symbol = ac.decode(coded)?;
                        let (mut run, size) = (i32::from(symbol >> 4), symbol & 0x0F);
                        if size != 0 {
                            coded.bit()?; // The new coefficient's sign.
                        } else if run != 15 {
                            self.eob_run = (1 << run) + coded.value(run as u8)?;
                            break;
                        }
                        // Skip `run` zero coefficients; each nonzero one passed has a
                        // correction bit.
                        while k <= self.end {
                            if is_set(*nonzero, k) {
                                coded.bit()?;
                            } else {
                                run -= 1;
                                if run < 0 {
                                    break;
                                }
                            }
                            k += 1;
                        }
                        if size != 0 && k <= 63 {
                            *nonzero |= 1 << k;
                        }
                        k += 1;
                    }
                }
                if self.eob_run > 0 {
                    for k in k..=self.end {
                        if is_set(*nonzero, k) {
                            coded.bit()?;
                        }
                    }
                    self.eob_run -= 1;
                }
            }
        }
        Some(())
    }

    /// A DC difference: its size, then that many bits.
    fn dc(coded: &mut CodedBits, table: &Huffman) -> Option<()> {
        let size = table.decode(coded)?;
        if size > 16 {
            return None;
        }
        coded.value(size).map(drop)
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
pub(crate) fn flatten_on_white(image: &DynamicImage) -> image::RgbImage {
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

/// The formats Convertit reads: those it writes, and HEIC and AVIF.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SourceFormat {
    Jpeg,
    Png,
    Webp,
    Heic,
    Avif,
}

impl From<Format> for SourceFormat {
    fn from(format: Format) -> Self {
        match format {
            Format::Jpeg => Self::Jpeg,
            Format::Png => Self::Png,
            Format::Webp => Self::Webp,
        }
    }
}

/// What Convert shows about an image before converting it: its type and the size it is
/// shown at, after its orientation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageSummary {
    pub format: SourceFormat,
    pub width: u32,
    pub height: u32,
}

/// Reads what [`ImageSummary`] needs from `path` without decoding the pixels, and refuses
/// what a conversion would refuse before decoding: other formats, animation, and files
/// over the size limits. Damage in the pixel data shows only when converting. WebP files
/// are read whole, so their chunks can be checked first; others only as far as their
/// headers, HEIC and AVIF as far as their item or track tables (`heif_header`).
pub fn inspect(path: &Path) -> Result<ImageSummary, ImageError> {
    let mut file = fs::File::open(path).map_err(|_| ImageError::Unreadable)?;
    let len = file.metadata().map_err(|_| ImageError::Unreadable)?.len();
    if len > MAX_SOURCE_BYTES {
        return Err(ImageError::FileTooLarge);
    }
    let mut head = Vec::new();
    (&mut file)
        .take(16)
        .read_to_end(&mut head)
        .map_err(|_| ImageError::Unreadable)?;
    if let Some(kind) = heif_kind(&head) {
        let (width, height) = crate::heif_header::shown_size(&mut file)?;
        let format = match kind {
            "AVIF" => SourceFormat::Avif,
            _ => SourceFormat::Heic,
        };
        return shown(
            format,
            width,
            height,
            image::metadata::Orientation::NoTransforms,
        );
    }
    let format = sniff(&head)?;
    file.rewind().map_err(|_| ImageError::Unreadable)?;
    if format == Format::Webp {
        let mut bytes = Vec::new();
        file.take(MAX_SOURCE_BYTES)
            .read_to_end(&mut bytes)
            .map_err(|_| ImageError::Unreadable)?;
        let riff = webp_riff(&bytes)?;
        let decoder = WebPDecoder::new(Cursor::new(riff)).map_err(|_| ImageError::Unreadable)?;
        if decoder.has_animation() {
            return Err(ImageError::Animated);
        }
        return summarize(Cursor::new(riff), format);
    }
    if format == Format::Jpeg {
        // The decoder would read the whole file first; the header alone says enough.
        let (width, height, orientation) = jpeg_header(BufReader::new(file))?;
        return shown(format, width, height, orientation);
    }
    // The decoder would also unpack metadata such as an ICC profile.
    let (width, height, orientation) = png_header(BufReader::new(file))?;
    shown(format, width, height, orientation)
}

/// The most EXIF a PNG's header may hold: far more than cameras write.
const MAX_PNG_EXIF: u32 = 1 << 20;

/// The size and EXIF orientation a PNG declares, read from the chunks before its image
/// data. Only IHDR and eXIf (at most [`MAX_PNG_EXIF`]) are read; every other chunk, such
/// as a compressed ICC profile, is skipped unread, and reading stops at the first IDAT.
/// As for JPEG, the last eXIf decides the orientation.
fn png_header(
    mut reader: impl Read + Seek,
) -> Result<(u32, u32, image::metadata::Orientation), ImageError> {
    use image::metadata::Orientation;
    let unreadable = |_| ImageError::Unreadable;
    let mut signature = [0; 8];
    reader.read_exact(&mut signature).map_err(unreadable)?;
    if signature != *b"\x89PNG\r\n\x1a\n" {
        return Err(ImageError::Unreadable);
    }
    let mut size = None;
    let mut orientation = Orientation::NoTransforms;
    loop {
        let mut head = [0; 8];
        reader.read_exact(&mut head).map_err(unreadable)?;
        let [l0, l1, l2, l3, t0, t1, t2, t3] = head;
        let length = u32::from_be_bytes([l0, l1, l2, l3]);
        let tag = [t0, t1, t2, t3];
        if length > i32::MAX as u32 || (size.is_none() && tag != *b"IHDR") {
            return Err(ImageError::Unreadable);
        }
        let body = match &tag {
            b"IDAT" => break,
            b"IEND" => return Err(ImageError::Unreadable),
            b"IHDR" if size.is_some() || length != 13 => return Err(ImageError::Unreadable),
            b"eXIf" if length > MAX_PNG_EXIF => return Err(ImageError::Unreadable),
            b"IHDR" | b"eXIf" => {
                let mut body = vec![0; length as usize];
                reader.read_exact(&mut body).map_err(unreadable)?;
                body
            }
            _ => {
                reader
                    .seek_relative(i64::from(length))
                    .map_err(unreadable)?;
                Vec::new()
            }
        };
        if &tag == b"IHDR" {
            let width = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
            let height = u32::from_be_bytes([body[4], body[5], body[6], body[7]]);
            if width == 0 || height == 0 {
                return Err(ImageError::Unreadable);
            }
            size = Some((width, height));
        } else if &tag == b"eXIf" {
            orientation = Orientation::from_exif_chunk(&body).unwrap_or(Orientation::NoTransforms);
        }
        // The chunk's CRC.
        reader.seek_relative(4).map_err(unreadable)?;
    }
    let (width, height) = size.ok_or(ImageError::Unreadable)?;
    Ok((width, height, orientation))
}

/// The size and EXIF orientation a JPEG declares, read from its header segments alone.
/// Only the frame header and EXIF segments are read, each at most 64 KiB; every other
/// segment is skipped, and reading stops at the first scan, before any image data. As in
/// the decoder, the last EXIF segment decides the orientation.
fn jpeg_header(
    mut reader: impl Read + Seek,
) -> Result<(u32, u32, image::metadata::Orientation), ImageError> {
    use image::metadata::Orientation;
    let unreadable = |_| ImageError::Unreadable;
    let mut two = [0; 2];
    reader.read_exact(&mut two).map_err(unreadable)?;
    if two != [0xFF, 0xD8] {
        return Err(ImageError::Unreadable);
    }
    let mut size = None;
    let mut orientation = Orientation::NoTransforms;
    loop {
        let mut byte = [0; 1];
        reader.read_exact(&mut byte).map_err(unreadable)?;
        if byte[0] != 0xFF {
            return Err(ImageError::Unreadable);
        }
        while byte[0] == 0xFF {
            // Fill bytes before a marker.
            reader.read_exact(&mut byte).map_err(unreadable)?;
        }
        let marker = byte[0];
        match marker {
            0x01 | 0xD0..=0xD7 => continue,
            0xDA => break,
            0x00 | 0xD8 | 0xD9 => return Err(ImageError::Unreadable),
            _ => {}
        }
        reader.read_exact(&mut two).map_err(unreadable)?;
        let length = u16::from_be_bytes(two)
            .checked_sub(2)
            .ok_or(ImageError::Unreadable)?;
        match marker {
            0xC0..=0xC2 | 0xE1 => {
                let mut segment = vec![0; usize::from(length)];
                reader.read_exact(&mut segment).map_err(unreadable)?;
                if marker != 0xE1 {
                    let &[_, h1, h0, w1, w0, ..] = segment.as_slice() else {
                        return Err(ImageError::Unreadable);
                    };
                    let (width, height) =
                        (u16::from_be_bytes([w1, w0]), u16::from_be_bytes([h1, h0]));
                    size = Some((u32::from(width), u32::from(height)));
                } else if let Some(exif) = segment.strip_prefix(b"Exif\0\0")
                    && !exif.is_empty()
                {
                    orientation =
                        Orientation::from_exif_chunk(exif).unwrap_or(Orientation::NoTransforms);
                }
            }
            // Lossless and arithmetic-coded JPEGs, which the decoder does not read.
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return Err(ImageError::Unreadable),
            _ => {
                reader
                    .seek_relative(i64::from(length))
                    .map_err(unreadable)?;
            }
        }
    }
    match size {
        Some((width, height)) if width > 0 && height > 0 => Ok((width, height, orientation)),
        _ => Err(ImageError::Unreadable),
    }
}

fn summarize(reader: impl BufRead + Seek, format: Format) -> Result<ImageSummary, ImageError> {
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_ALLOC);
    let mut reader = ImageReader::with_format(reader, format.image_format());
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|_| ImageError::Unreadable)?;
    let (width, height) = decoder.dimensions();
    let orientation = decoder.orientation().map_err(|_| ImageError::Unreadable)?;
    shown(format, width, height, orientation)
}

/// The summary of an image `width` by `height` that `orientation` turns for display.
fn shown(
    format: impl Into<SourceFormat>,
    width: u32,
    height: u32,
    orientation: image::metadata::Orientation,
) -> Result<ImageSummary, ImageError> {
    use image::metadata::Orientation;
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(ImageError::TooLarge { width, height });
    }
    let turned = matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    );
    let (width, height) = if turned {
        (height, width)
    } else {
        (width, height)
    };
    Ok(ImageSummary {
        format: format.into(),
        width,
        height,
    })
}

/// Reads `source`, at most [`MAX_SOURCE_BYTES`] of it.
pub(crate) fn read_source(source: &Path) -> Result<Vec<u8>, String> {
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
/// step. HEIC and AVIF sources are read by the helper `heif` finds, which is looked up only
/// for them. Ends as finished (with whether the result is larger than the source, and a
/// note of what the source held that the result leaves out), cancelled or failed; a failure
/// leaves no temporary file behind.
pub fn run_image_job(
    source: &Path,
    preset: ImagePreset,
    cancel: &AtomicBool,
    reserved: &mut dyn FnMut(&ReservedOutput) -> Result<(), String>,
    heif: &dyn Fn() -> Result<HeifEngine, String>,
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
    let source_len = bytes.len();
    let read = if heif_kind(&bytes).is_some() {
        // The helper reads the file itself.
        drop(bytes);
        heif().and_then(|engine| heif_decode::decode_file(&engine.helper(), source, cancel))
    } else {
        decode(&bytes)
            .map(|decoded| (decoded, None))
            .map_err(|error| error.to_string())
    };
    let (decoded, note) = match read {
        Ok(read) => read,
        Err(message) => return stop(message),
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
    if let Err(message) = crate::free_space::check(dir, Some(encoded.len() as u64)) {
        return stop(message);
    }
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
        .map_err(|error| not_written(error.kind()))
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
    let larger = encoded.len() > source_len;
    let temp = reservation.temp_path().to_path_buf();
    let mut planner = OutputPlanner::new(dir, existing_names(dir));
    let candidates = std::iter::from_fn(|| planner.plan(source, preset.format.extension()).ok());
    match reservation.publish_first_free(candidates) {
        Ok(output) => JobEnd::Finished {
            output,
            larger,
            note,
        },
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

/// Why the result could not be written to its temporary file: the drive's fault when it
/// is full or read-only, and otherwise not blamed on anything in particular.
pub(crate) fn not_written(kind: io::ErrorKind) -> String {
    match drive_full(kind) {
        Some(reason) => format!("The result could not be written. {reason}"),
        None => "The result could not be written.".to_string(),
    }
}

pub(crate) fn write_all(path: &Path, bytes: &[u8]) -> io::Result<()> {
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

    #[test]
    fn a_result_that_cannot_be_written_blames_the_drive_only_when_it_is_full() {
        assert_eq!(
            not_written(io::ErrorKind::StorageFull),
            "The result could not be written. The drive is full. Free up some space and try again."
        );
        // A temporary file moved away or made read-only is not the folder's fault.
        for kind in [io::ErrorKind::NotFound, io::ErrorKind::PermissionDenied] {
            assert_eq!(
                not_written(kind),
                "The result could not be written.",
                "{kind:?}"
            );
        }
    }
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

    fn no_heif() -> Result<HeifEngine, String> {
        panic!("only HEIC and AVIF need the helper")
    }

    fn run(source: &Path, preset: ImagePreset) -> JobEnd {
        run_image_job(
            source,
            preset,
            &AtomicBool::new(false),
            &mut |_| Ok(()),
            &no_heif,
        )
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
            ImageError::Unsupported(Some("GIF")).to_string(),
            "GIF images are not supported. Choose JPEG, PNG, WebP, HEIC or AVIF files."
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

    #[test]
    fn inspection_reads_the_shown_size_and_refuses_what_conversion_would() {
        let tmp = TempDir::new("inspect");
        let write = |name: &str, bytes: &[u8]| {
            let path = tmp.0.join(name);
            fs::write(&path, bytes).unwrap();
            path
        };
        let turned = write("turned.jpg", &fixture("orientation-6.jpg"));
        assert_eq!(
            inspect(&turned),
            Ok(ImageSummary {
                format: SourceFormat::Jpeg,
                width: 16,
                height: 32
            })
        );
        let png = write(
            "named.webp",
            &encoded(&DynamicImage::ImageRgba8(with_holes(40, 30)), Format::Png),
        );
        // The contents decide the type, not the name.
        assert_eq!(
            inspect(&png),
            Ok(ImageSummary {
                format: SourceFormat::Png,
                width: 40,
                height: 30
            })
        );
        let webp_bytes = encode(
            &Decoded {
                image: DynamicImage::ImageRgb8(photo(24, 12)),
                icc: None,
            },
            ImagePreset {
                format: Format::Webp,
                quality: Quality::High,
            },
        )
        .unwrap();
        let webp = write("still.webp", &webp_bytes);
        assert_eq!(inspect(&webp).unwrap().width, 24);
        let animated = write("moving.webp", &fixture("animated.webp"));
        assert_eq!(inspect(&animated), Err(ImageError::Animated));
        let gif = write("old.png", b"GIF89a\x01\x00\x01\x00\x00\x00\x00;");
        assert_eq!(inspect(&gif), Err(ImageError::Unsupported(Some("GIF"))));
        let mut huge = webp_bytes.clone();
        huge[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        let huge = write("huge.webp", &huge);
        assert_eq!(inspect(&huge), Err(ImageError::Unreadable));
        assert_eq!(
            inspect(&tmp.0.join("missing.png")),
            Err(ImageError::Unreadable)
        );

        // A JPEG's size comes from its header: nothing after the first scan's marker is read.
        let bytes = fixture("orientation-6.jpg");
        let scan = bytes
            .windows(2)
            .position(|pair| pair == [0xFF, 0xDA])
            .unwrap()
            + 2;
        let mut reader = Cursor::new(&bytes);
        let (width, height, orientation) = jpeg_header(&mut reader).unwrap();
        assert_eq!((width, height), (32, 16));
        assert_eq!(orientation, image::metadata::Orientation::Rotate90);
        assert_eq!(reader.position(), scan as u64);
        let header_only = write("header.jpg", &bytes[..scan]);
        assert_eq!(inspect(&header_only).unwrap().height, 32);
        for broken in [
            &bytes[..scan - 2],
            &bytes[2..],
            &[0xFF, 0xD8, 0xFF, 0xD9][..],
        ] {
            assert_eq!(
                jpeg_header(Cursor::new(broken)),
                Err(ImageError::Unreadable)
            );
        }
        // The header reads every fixture as the decoder does.
        for name in [
            "cmyk.jpg",
            "orientation-6.jpg",
            "progressive-grey.jpg",
            "progressive-restarts.jpg",
            "progressive.jpg",
            "restarts.jpg",
        ] {
            let bytes = fixture(name);
            let (width, height, orientation) = jpeg_header(Cursor::new(&bytes)).unwrap();
            assert_eq!(
                shown(Format::Jpeg, width, height, orientation),
                summarize(Cursor::new(&bytes), Format::Jpeg),
                "{name}"
            );
        }
        // A PNG's size and orientation come from its chunks before the image data. A large
        // ICC profile is skipped unread, and nothing from the first IDAT on is read.
        let png = encoded(&DynamicImage::ImageRgb8(photo(4, 2)), Format::Png);
        // Big-endian TIFF with one entry: orientation (0x0112), SHORT, 6.
        let exif = [
            b'M', b'M', 0, 42, 0, 0, 0, 8, 0, 1, 0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0, 0, 0, 0,
            0,
        ];
        let rotated = with_chunk(&png, b"eXIf", &exif);
        assert_eq!(
            png_header(Cursor::new(&rotated)).unwrap(),
            (4, 2, image::metadata::Orientation::Rotate90)
        );
        for bytes in [&png, &rotated] {
            let (width, height, orientation) = png_header(Cursor::new(bytes)).unwrap();
            assert_eq!(
                shown(Format::Png, width, height, orientation),
                summarize(Cursor::new(bytes), Format::Png)
            );
        }
        let profile = [&b"big\0\0"[..], &vec![0x78; 4 << 20]].concat();
        let large = with_chunk(&rotated, b"iCCP", &profile);
        let data = large.windows(4).position(|tag| tag == b"IDAT").unwrap() + 4;
        let mut reader = Cursor::new(&large);
        assert_eq!(png_header(&mut reader).unwrap().0, 4);
        assert_eq!(reader.position(), data as u64);
        let header_only = write("header.png", &large[..data]);
        assert_eq!(inspect(&header_only).unwrap().height, 4);
        let mut stretched = png.clone();
        stretched[16..20].copy_from_slice(&20_000_u32.to_be_bytes());
        stretched[20..24].copy_from_slice(&20_000_u32.to_be_bytes());
        assert_eq!(
            shown_png(&stretched),
            Err(ImageError::TooLarge {
                width: 20_000,
                height: 20_000
            })
        );
        let mut no_header = png.clone();
        no_header[12..16].copy_from_slice(b"IHDX");
        let long_exif = with_chunk(&png, b"eXIf", &vec![0; MAX_PNG_EXIF as usize + 1]);
        for broken in [
            &no_header,
            &long_exif,
            &png[..20].to_vec(),
            &png[8..].to_vec(),
        ] {
            assert_eq!(png_header(Cursor::new(broken)), Err(ImageError::Unreadable));
        }
        // Lossless JPEGs are refused, as conversion refuses them.
        let mut lossless = bytes.clone();
        let frame = lossless
            .windows(2)
            .position(|pair| pair == [0xFF, 0xC0])
            .unwrap();
        lossless[frame + 1] = 0xC3;
        assert_eq!(
            jpeg_header(Cursor::new(&lossless)),
            Err(ImageError::Unreadable)
        );
        // Nothing is written.
        assert_eq!(
            tmp.names(),
            [
                "header.jpg",
                "header.png",
                "huge.webp",
                "moving.webp",
                "named.webp",
                "old.png",
                "still.webp",
                "turned.jpg"
            ]
        );
    }

    /// What inspection shows for the PNG `bytes`.
    fn shown_png(bytes: &[u8]) -> Result<ImageSummary, ImageError> {
        let (width, height, orientation) = png_header(Cursor::new(bytes))?;
        shown(Format::Png, width, height, orientation)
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

    /// A flat 16x16 colour JPEG with each of its three components in its own sequential
    /// scan, and where each scan starts. Every block holds only a zero DC difference and an
    /// end-of-block code, of one bit each.
    fn separate_scans_jpeg() -> (Vec<u8>, Vec<usize>) {
        fn segment(jpeg: &mut Vec<u8>, marker: u8, body: &[u8]) {
            jpeg.extend_from_slice(&[0xFF, marker]);
            jpeg.extend_from_slice(&(body.len() as u16 + 2).to_be_bytes());
            jpeg.extend_from_slice(body);
        }
        let mut jpeg = vec![0xFF, 0xD8];
        let mut quantization = vec![0];
        quantization.extend_from_slice(&[1; 64]);
        segment(&mut jpeg, 0xDB, &quantization);
        let frame = [8, 0, 16, 0, 16, 3, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0];
        segment(&mut jpeg, 0xC0, &frame);
        for class in [0x00, 0x10] {
            // One code, of one bit, for symbol 0: a zero DC size, or end of block.
            let mut table = vec![class, 1];
            table.extend_from_slice(&[0; 15]);
            table.push(0);
            segment(&mut jpeg, 0xC4, &table);
        }
        let mut scans = Vec::new();
        for id in 1..=3 {
            scans.push(jpeg.len());
            segment(&mut jpeg, 0xDA, &[1, id, 0x00, 0, 63, 0]);
            jpeg.push(0x00); // Four blocks of two zero bits.
        }
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        (jpeg, scans)
    }

    #[test]
    fn jpegs_whose_scans_end_early_are_refused() {
        let grey = DynamicImage::ImageLuma8(DynamicImage::ImageRgb8(photo(45, 37)).to_luma8());
        let mut jpegs = vec![
            (
                "baseline".to_string(),
                encoded(&DynamicImage::ImageRgb8(photo(64, 48)), Format::Jpeg),
            ),
            (
                "odd size".to_string(),
                encoded(&DynamicImage::ImageRgb8(photo(17, 9)), Format::Jpeg),
            ),
            (
                "one pixel".to_string(),
                encoded(&DynamicImage::ImageRgb8(photo(1, 1)), Format::Jpeg),
            ),
            ("grey".to_string(), encoded(&grey, Format::Jpeg)),
        ];
        for name in [
            "orientation-6.jpg",
            "cmyk.jpg",
            "progressive.jpg",
            "progressive-grey.jpg",
            "progressive-restarts.jpg",
            "restarts.jpg",
        ] {
            jpegs.push((name.to_string(), fixture(name)));
        }
        for (name, whole) in &jpegs {
            assert!(jpeg_is_complete(whole), "{name}");
            decode(whole).unwrap();
            // Cut each scan short, keeping the end marker: the markers all line up, but
            // the scan lacks data for its last blocks.
            let scans: Vec<usize> = (2..whole.len() - 1)
                .filter(|&at| whole[at - 1] != 0xFF && whole[at] == 0xFF && whole[at + 1] == 0xDA)
                .collect();
            assert!(!scans.is_empty(), "{name}");
            for (number, &scan) in scans.iter().enumerate() {
                let header = usize::from(u16::from_be_bytes([whole[scan + 2], whole[scan + 3]]));
                let data = scan + 2 + header;
                let next = scans.get(number + 1).copied().unwrap_or(whole.len() - 2);
                let mut early = whole[..data + (next - data) / 3].to_vec();
                while early.last() == Some(&0xFF) {
                    early.pop();
                }
                early.extend_from_slice(&[0xFF, 0xD9]);
                assert!(!jpeg_is_complete(&early), "{name}, scan {number}");
                assert_eq!(
                    decode(&early).unwrap_err(),
                    ImageError::Unreadable,
                    "{name}"
                );
                // The same data followed by the rest of the file's markers.
                let mut gap = whole[..data + (next - data) / 3].to_vec();
                while gap.last() == Some(&0xFF) {
                    gap.pop();
                }
                gap.extend_from_slice(&whole[next..]);
                assert!(!jpeg_is_complete(&gap), "{name}, scan {number} with a gap");
            }
        }
        // Files that end, with an end marker, before a whole scan. Without their first
        // scan, no component's DC is sent: refused. A progressive file that stops after a
        // later scan is a valid, coarser image, as a progression may stop refining early.
        for (name, whole) in &jpegs {
            let scans: Vec<usize> = (2..whole.len() - 1)
                .filter(|&at| whole[at - 1] != 0xFF && whole[at] == 0xFF && whole[at + 1] == 0xDA)
                .collect();
            for (number, &scan) in scans.iter().enumerate() {
                let mut ended = whole[..scan].to_vec();
                ended.extend_from_slice(&[0xFF, 0xD9]);
                if number == 0 {
                    assert!(!jpeg_is_complete(&ended), "{name} without scans");
                } else {
                    // Every progressive fixture sends all its DC in its first scan.
                    assert!(name.starts_with("progressive"), "{name}");
                    assert!(jpeg_is_complete(&ended), "{name} up to scan {number}");
                    let coarser = decode(&ended).unwrap();
                    assert_eq!(coarser.image.width(), 45, "{name}");
                }
            }
        }
        // Colour components in separate sequential scans, as libjpeg's scan scripts allow.
        let (separate, scans) = separate_scans_jpeg();
        assert!(jpeg_is_complete(&separate));
        let flat = decode(&separate).unwrap();
        assert_eq!((flat.image.width(), flat.image.height()), (16, 16));
        for &scan in &scans[1..] {
            let mut missing = separate[..scan].to_vec();
            missing.extend_from_slice(&[0xFF, 0xD9]);
            assert!(!jpeg_is_complete(&missing));
            assert_eq!(decode(&missing).unwrap_err(), ImageError::Unreadable);
        }
        // A restart marker that comes too early ends that interval's data.
        let restarts = fixture("restarts.jpg");
        let first = (2..restarts.len() - 1)
            .find(|&at| restarts[at] == 0xFF && (0xD0..=0xD7).contains(&restarts[at + 1]))
            .unwrap();
        let mut short = restarts[..first - 3].to_vec();
        short.extend_from_slice(&restarts[first..]);
        assert!(!jpeg_is_complete(&short));
        // Arithmetic-coded and lossless JPEGs are not read.
        let mut arithmetic = encoded(&DynamicImage::ImageRgb8(photo(16, 16)), Format::Jpeg);
        let frame = arithmetic
            .windows(2)
            .position(|pair| pair == [0xFF, 0xC0])
            .unwrap();
        arithmetic[frame + 1] = 0xC9;
        assert!(!jpeg_is_complete(&arithmetic));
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
        let JobEnd::Finished { output, larger, .. } = run(&flat, preset) else {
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
        let JobEnd::Finished { output, larger, .. } = run(&busy, small) else {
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
        let end = run_image_job(&source, preset, &cancel, &mut |_| Ok(()), &no_heif);
        assert!(matches!(end, JobEnd::Cancelled { cleaned: true }));
        // Cancelled once the temporary file exists.
        let cancel = AtomicBool::new(false);
        let end = run_image_job(
            &source,
            preset,
            &cancel,
            &mut |reserved| {
                assert!(reserved.temp_path().exists());
                cancel.store(true, Ordering::SeqCst);
                Ok(())
            },
            &no_heif,
        );
        assert!(
            matches!(end, JobEnd::Cancelled { cleaned: true }),
            "{end:?}"
        );
        assert_eq!(tmp.names(), vec!["photo.png".to_string()]);
    }

    #[test]
    fn heic_and_avif_are_inspected_from_their_boxes() {
        let heif = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/heif");
        let summary = |format, width, height| {
            Ok(ImageSummary {
                format,
                width,
                height,
            })
        };
        assert_eq!(
            inspect(&heif.join("grid-rotated.heic")),
            summary(SourceFormat::Heic, 112, 176)
        );
        assert_eq!(
            inspect(&heif.join("alpha-10bit.avif")),
            summary(SourceFormat::Avif, 64, 48)
        );
        assert_eq!(
            inspect(&heif.join("oversized.heic")),
            Err(ImageError::TooLarge {
                width: 10_000,
                height: 20_000
            })
        );
    }

    #[test]
    fn heic_and_avif_are_read_by_the_helper_with_a_note() {
        let tmp = TempDir::new("heif");
        let source = tmp.0.join("photo ü.HEIC");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/heif/gain-map.heic");
        fs::copy(fixture, &source).unwrap();
        assert_eq!(heif_kind(&fs::read(&source).unwrap()), Some("HEIC"));
        let preset = ImagePreset {
            format: Format::Png,
            quality: Quality::High,
        };
        let missing = || Err("The HEIC and AVIF reader is missing.".to_string());
        let end = run_image_job(
            &source,
            preset,
            &AtomicBool::new(false),
            &mut |_| Ok(()),
            &missing,
        );
        assert!(
            matches!(&end, JobEnd::Failed { message, cleaned: true } if message == "The HEIC and AVIF reader is missing."),
            "{end:?}"
        );
        assert_eq!(tmp.names(), vec!["photo ü.HEIC".to_string()]);
        let Some(engine) = crate::heif_engine::development_engine() else {
            eprintln!("skipped the conversion: CONVERTIT_HEIF_ENGINE_DIR is not set");
            return;
        };
        let end = run_image_job(
            &source,
            preset,
            &AtomicBool::new(false),
            &mut |_| Ok(()),
            &|| Ok(engine.clone()),
        );
        let JobEnd::Finished { output, note, .. } = end else {
            panic!("the HEIC did not convert: {end:?}");
        };
        assert_eq!(output, tmp.0.join("photo ü.png"));
        assert_eq!(
            note.as_deref(),
            Some("Its HDR gain map was left out, so the result is the standard-range image.")
        );
        let png = image::open(&output).unwrap().to_rgb8();
        assert_eq!(png.dimensions(), (64, 48));
        assert!(near(png.get_pixel(10, 10).0, [255, 0, 0]));
        assert!(near(png.get_pixel(54, 38).0, [255, 255, 255]));
    }
}
