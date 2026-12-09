//! The size a HEIC or AVIF image is shown at, read from its boxes without decoding it (#130).
//!
//! Convert shows each image's type and size before converting. For HEIC and AVIF that size is
//! read here, from the file's `meta` box (ISO/IEC 23008-12): the primary item's `ispe` size,
//! then its `clap` crop and `irot` turn, in the order the item lists them, as the decoder
//! applies them. A file with no primary item, an image sequence alone, is shown at the size
//! of its first track (`tkhd`), the frame the helper decodes. Mirroring keeps the size.
//!
//! Only box headers and the `meta` box (or, without one, the `moov` box) are read, each at most
//! [`MAX_BOX`]. Anything malformed is [`ImageError::Unreadable`]; damage in the coded pictures
//! shows only when converting, as for the other formats.

use std::io::{Read, Seek, SeekFrom};

use crate::image_convert::ImageError;

/// The largest `meta` or `moov` box read: far more than any photo's item and track tables.
const MAX_BOX: u64 = 16 * 1024 * 1024;
/// The most top-level boxes walked before giving up.
const MAX_TOP_BOXES: usize = 4096;

/// The width and height `file` is shown at.
pub fn shown_size(file: &mut (impl Read + Seek)) -> Result<(u32, u32), ImageError> {
    let mut moov = None;
    let len = file
        .seek(SeekFrom::End(0))
        .map_err(|_| ImageError::Unreadable)?;
    let mut at = 0;
    for _ in 0..MAX_TOP_BOXES {
        if at >= len {
            break;
        }
        file.seek(SeekFrom::Start(at))
            .map_err(|_| ImageError::Unreadable)?;
        let (kind, header, size) = box_header(file, len - at)?;
        if kind == *b"meta" || kind == *b"moov" {
            let body = read_body(file, size - header)?;
            if kind == *b"meta" {
                return primary_size(&body);
            }
            moov.get_or_insert(body);
        }
        at += size;
    }
    let moov = moov.ok_or(ImageError::Unreadable)?;
    track_size(&moov)
}

/// A box's type, header length and whole size, at most `left` bytes, read from `file`.
fn box_header(file: &mut impl Read, left: u64) -> Result<([u8; 4], u64, u64), ImageError> {
    let mut head = [0; 8];
    file.read_exact(&mut head)
        .map_err(|_| ImageError::Unreadable)?;
    let kind = [head[4], head[5], head[6], head[7]];
    let (header, size) = match u32::from_be_bytes([head[0], head[1], head[2], head[3]]) {
        0 => (8, left),
        1 => {
            let mut large = [0; 8];
            file.read_exact(&mut large)
                .map_err(|_| ImageError::Unreadable)?;
            (16, u64::from_be_bytes(large))
        }
        size => (8, u64::from(size)),
    };
    if size < header || size > left {
        return Err(ImageError::Unreadable);
    }
    Ok((kind, header, size))
}

fn read_body(file: &mut impl Read, size: u64) -> Result<Vec<u8>, ImageError> {
    if size > MAX_BOX {
        return Err(ImageError::Unreadable);
    }
    let mut body = Vec::new();
    file.take(size)
        .read_to_end(&mut body)
        .map_err(|_| ImageError::Unreadable)?;
    if body.len() as u64 != size {
        return Err(ImageError::Unreadable);
    }
    Ok(body)
}

/// A box's type and body.
type Child<'a> = ([u8; 4], &'a [u8]);

/// The child boxes in `data`.
fn children(data: &[u8]) -> Result<Vec<Child<'_>>, ImageError> {
    let mut boxes = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let mut reader = rest;
        let (kind, header, size) = box_header(&mut reader, rest.len() as u64)?;
        // Both fit in `rest`, which is in memory.
        let (whole, after) = rest.split_at(size as usize);
        boxes.push((kind, &whole[header as usize..]));
        rest = after;
    }
    Ok(boxes)
}

fn child<'a>(boxes: &[Child<'a>], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes
        .iter()
        .find(|(found, _)| found == kind)
        .map(|(_, body)| *body)
}

/// Reads big-endian numbers from a box body, failing on a short one.
struct Fields<'a>(&'a [u8]);

impl Fields<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], ImageError> {
        let (bytes, rest) = self
            .0
            .split_first_chunk::<N>()
            .ok_or(ImageError::Unreadable)?;
        self.0 = rest;
        Ok(*bytes)
    }
    fn u8(&mut self) -> Result<u8, ImageError> {
        Ok(self.take::<1>()?[0])
    }
    fn u16(&mut self) -> Result<u16, ImageError> {
        Ok(u16::from_be_bytes(self.take()?))
    }
    fn u32(&mut self) -> Result<u32, ImageError> {
        Ok(u32::from_be_bytes(self.take()?))
    }
    /// A full box's version and flags.
    fn version(&mut self) -> Result<(u8, u32), ImageError> {
        let [version, a, b, c] = self.take()?;
        Ok((version, u32::from_be_bytes([0, a, b, c])))
    }
}

/// The primary item's size after its crop and turn, from the `meta` box's body.
fn primary_size(meta: &[u8]) -> Result<(u32, u32), ImageError> {
    let mut fields = Fields(meta);
    fields.version()?;
    let boxes = children(fields.0)?;
    let mut pitm = Fields(child(&boxes, b"pitm").ok_or(ImageError::Unreadable)?);
    let primary = match pitm.version()?.0 {
        0 => u32::from(pitm.u16()?),
        _ => pitm.u32()?,
    };
    let iprp = children(child(&boxes, b"iprp").ok_or(ImageError::Unreadable)?)?;
    let properties = children(child(&iprp, b"ipco").ok_or(ImageError::Unreadable)?)?;
    let mut size = None;
    for (_, ipma) in iprp.iter().filter(|(kind, _)| kind == b"ipma") {
        for index in associations(ipma, primary)? {
            let Some(&(kind, body)) = index.checked_sub(1).and_then(|i| properties.get(i)) else {
                return Err(ImageError::Unreadable);
            };
            size = apply(size, &kind, body)?;
        }
    }
    let (width, height) = size.ok_or(ImageError::Unreadable)?;
    if width == 0 || height == 0 {
        return Err(ImageError::Unreadable);
    }
    Ok((width, height))
}

/// The property indices (from 1) an `ipma` box associates with `item`, in order.
fn associations(ipma: &[u8], item: u32) -> Result<Vec<usize>, ImageError> {
    let mut fields = Fields(ipma);
    let (version, flags) = fields.version()?;
    let mut found = Vec::new();
    for _ in 0..fields.u32()? {
        let id = if version < 1 {
            u32::from(fields.u16()?)
        } else {
            fields.u32()?
        };
        for _ in 0..fields.u8()? {
            // The top bit marks an essential property.
            let index = if flags & 1 == 1 {
                usize::from(fields.u16()? & 0x7FFF)
            } else {
                usize::from(fields.u8()? & 0x7F)
            };
            if id == item {
                found.push(index);
            }
        }
    }
    Ok(found)
}

/// The size after property `kind`: `ispe` sets it, `clap` crops it and `irot` turns it.
fn apply(
    size: Option<(u32, u32)>,
    kind: &[u8; 4],
    body: &[u8],
) -> Result<Option<(u32, u32)>, ImageError> {
    let mut fields = Fields(body);
    Ok(match kind {
        b"ispe" => {
            fields.version()?;
            Some((fields.u32()?, fields.u32()?))
        }
        b"irot" => {
            let turns = fields.u8()? & 3;
            size.map(|(w, h)| if turns % 2 == 1 { (h, w) } else { (w, h) })
        }
        b"clap" => {
            let width = rational(&mut fields)?;
            let height = rational(&mut fields)?;
            let (w, h) = size.ok_or(ImageError::Unreadable)?;
            // The crop lies within the image; a larger one is ignored, as libheif does.
            Some((width.min(w), height.min(h)))
        }
        _ => size,
    })
}

/// A `clap` width or height (numerator over denominator), rounded to whole pixels.
fn rational(fields: &mut Fields) -> Result<u32, ImageError> {
    let numerator = u64::from(fields.u32()?);
    let denominator = u64::from(fields.u32()?);
    if denominator == 0 {
        return Err(ImageError::Unreadable);
    }
    u32::try_from((numerator + denominator / 2) / denominator).map_err(|_| ImageError::Unreadable)
}

/// The size of the first track with one, from the `moov` box's body (`tkhd`: 16.16 fixed
/// point width and height at its end).
fn track_size(moov: &[u8]) -> Result<(u32, u32), ImageError> {
    for (_, trak) in children(moov)?.iter().filter(|(kind, _)| kind == b"trak") {
        let tkhd = child(&children(trak)?, b"tkhd").ok_or(ImageError::Unreadable)?;
        let (Some(width), Some(height)) = (
            tkhd.len()
                .checked_sub(8)
                .and_then(|at| tkhd.get(at..at + 4)),
            tkhd.len().checked_sub(4).and_then(|at| tkhd.get(at..)),
        ) else {
            return Err(ImageError::Unreadable);
        };
        let fixed = |bytes: &[u8]| u32::from_be_bytes(bytes.try_into().unwrap_or([0; 4])) >> 16;
        let (width, height) = (fixed(width), fixed(height));
        if width > 0 && height > 0 {
            return Ok((width, height));
        }
    }
    Err(ImageError::Unreadable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::path::Path;

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../fixtures/heif")
                .join(name),
        )
        .unwrap()
    }

    fn size_of(bytes: Vec<u8>) -> Result<(u32, u32), ImageError> {
        shown_size(&mut Cursor::new(bytes))
    }

    #[test]
    fn reads_the_shown_size_of_every_fixture() {
        // fixtures/HEIF.md: sizes as shown, after the crop and quarter turn.
        for (name, size) in [
            ("grid-rotated.heic", (112, 176)),
            ("mirrored.heic", (48, 64)),
            ("gain-map.heic", (64, 48)),
            ("alpha-10bit.avif", (64, 48)),
            ("p3-nclx.avif", (64, 48)),
            ("several.avif", (64, 48)),
            ("hdr-pq.avif", (64, 48)),
            ("animated.avif", (64, 48)),
            ("damaged.avif", (64, 48)),
            ("oversized.heic", (10_000, 20_000)),
        ] {
            assert_eq!(size_of(fixture(name)), Ok(size), "{name}");
        }
    }

    fn sized(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn a_sequence_without_a_primary_image_is_shown_at_its_track_size() {
        let mut tkhd = vec![0; 76];
        tkhd.extend_from_slice(&(640u32 << 16).to_be_bytes());
        tkhd.extend_from_slice(&(360u32 << 16).to_be_bytes());
        let moov = sized(b"moov", &sized(b"trak", &sized(b"tkhd", &tkhd)));
        let mut file = sized(b"ftyp", b"avisavis");
        file.extend(moov);
        file.extend(sized(b"mdat", &[1, 2, 3]));
        assert_eq!(size_of(file), Ok((640, 360)));
    }

    #[test]
    fn malformed_boxes_are_unreadable() {
        let good = fixture("mirrored.heic");
        // Cut inside the meta box, a box running past the end, and no meta or moov at all.
        let meta = good.windows(4).position(|w| w == b"meta").unwrap();
        let mut past_end = good.clone();
        past_end[meta - 4..meta].copy_from_slice(&u32::MAX.to_be_bytes());
        for bytes in [
            good[..meta + 40].to_vec(),
            past_end,
            sized(b"ftyp", b"heicmif1"),
            Vec::new(),
        ] {
            assert_eq!(size_of(bytes), Err(ImageError::Unreadable));
        }
    }
}
