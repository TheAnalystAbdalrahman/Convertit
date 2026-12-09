//! The size a HEIC or AVIF image is shown at, read from its boxes without decoding it (#130).
//!
//! Convert shows each image's type and size before converting. For HEIC and AVIF that size is
//! read here, as libheif 1.23.7, inside the helper, works it out (ISO/IEC 23008-12):
//!
//! - The primary item's size is its last `ispe`. Its `clap` crops and `irot` turns then apply
//!   in the order the item lists them. A crop is placed by its offsets from the centre, with
//!   libheif's own fraction arithmetic ([`Fraction`]), and clipped to the image.
//! - Before decoding, libheif sizes the image with each crop rounded but not clipped, and the
//!   helper refuses that size, or the `ispe` size, over [`MAX_PIXELS`]; so does this.
//! - A file whose `meta` box does not describe images (its handler is not `pict`), or that has
//!   none, an image sequence alone, is shown at the size its first visual (`pict` or `vide`)
//!   track's frames have, the frame the helper decodes. An image `meta` box with no primary
//!   item, or a hidden one, is refused, as libheif refuses it.
//!
//! Only box headers and the first `meta` and `moov` boxes are read, each at most [`MAX_BOX`].
//! Anything malformed is [`ImageError::Unreadable`]; damage in the coded pictures shows only
//! when converting, as for the other formats. Mirroring keeps the size.

use std::io::{Read, Seek, SeekFrom};

use crate::image_convert::{ImageError, MAX_PIXELS};

/// The largest `meta` or `moov` box read: far more than any photo's item and track tables.
const MAX_BOX: u64 = 16 * 1024 * 1024;
/// The most top-level boxes walked before giving up.
const MAX_TOP_BOXES: usize = 4096;

/// The width and height `file` is shown at, or why converting it would be refused.
pub fn shown_size(file: &mut (impl Read + Seek)) -> Result<(u32, u32), ImageError> {
    let (mut meta, mut moov) = (None, None);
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
        // A box cut short, such as the coded data at the end of a damaged file, ends the
        // walk; the tables before it can still be read.
        let Ok((kind, header, size)) = box_header(file, len - at) else {
            break;
        };
        let slot = match &kind {
            b"meta" => Some(&mut meta),
            b"moov" => Some(&mut moov),
            _ => None,
        };
        if let Some(slot) = slot.filter(|slot| slot.is_none()) {
            *slot = Some(read_body(file, size - header)?);
        }
        at += size;
    }
    if let Some(meta) = &meta
        && let Some(size) = primary_size(meta)?
    {
        return Ok(size);
    }
    track_size(&moov.ok_or(ImageError::Unreadable)?)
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

/// The body of the box at `path` below `data`, each step its first child of that type.
fn descend<'a>(data: &'a [u8], path: &[&[u8; 4]]) -> Result<&'a [u8], ImageError> {
    path.iter().try_fold(data, |body, kind| {
        child(&children(body)?, kind).ok_or(ImageError::Unreadable)
    })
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
    fn skip(&mut self, count: usize) -> Result<(), ImageError> {
        self.0 = self.0.get(count..).ok_or(ImageError::Unreadable)?;
        Ok(())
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

/// The primary item's shown size, from the `meta` box's body; `None` when the `meta` box does
/// not describe images (its handler is not `pict`), so libheif looks for a track instead. An
/// image `meta` box without a primary item, or with a hidden one, fails in libheif, and here.
fn primary_size(meta: &[u8]) -> Result<Option<(u32, u32)>, ImageError> {
    let mut fields = Fields(meta);
    fields.version()?;
    let boxes = children(fields.0)?;
    let Some(hdlr) = child(&boxes, b"hdlr") else {
        return Ok(None);
    };
    let mut hdlr = Fields(hdlr);
    hdlr.version()?;
    hdlr.skip(4)?;
    if hdlr.take::<4>()? != *b"pict" {
        return Ok(None);
    }
    let mut pitm = Fields(child(&boxes, b"pitm").ok_or(ImageError::Unreadable)?);
    let primary = match pitm.version()?.0 {
        0 => u32::from(pitm.u16()?),
        1 => pitm.u32()?,
        _ => return Err(ImageError::Unreadable),
    };
    child(&boxes, b"iloc").ok_or(ImageError::Unreadable)?;
    if hidden(
        child(&boxes, b"iinf").ok_or(ImageError::Unreadable)?,
        primary,
    )? {
        return Err(ImageError::Unreadable);
    }
    let iprp = children(child(&boxes, b"iprp").ok_or(ImageError::Unreadable)?)?;
    let properties = children(child(&iprp, b"ipco").ok_or(ImageError::Unreadable)?)?;
    // libheif joins the ipma boxes in order and takes the item's first entry.
    let mut entry = None;
    for (_, ipma) in iprp.iter().filter(|(kind, _)| kind == b"ipma") {
        let found = associations(ipma, primary)?;
        entry = entry.or(found);
    }
    let mut associated = Vec::new();
    for index in entry.ok_or(ImageError::Unreadable)? {
        // Index 0 means no property.
        if index > 0 {
            associated.push(*properties.get(index - 1).ok_or(ImageError::Unreadable)?);
        }
    }
    sized(&associated).map(Some)
}

/// Whether item `item` is hidden, from the `iinf` box's body; an item it does not list is
/// refused, as libheif then has no primary image.
fn hidden(iinf: &[u8], item: u32) -> Result<bool, ImageError> {
    let mut fields = Fields(iinf);
    let count = match fields.version()?.0 {
        0 => u32::from(fields.u16()?),
        _ => fields.u32()?,
    };
    for (_, infe) in children(fields.0)?.iter().take(count as usize) {
        let mut infe = Fields(infe);
        let (version, flags) = infe.version()?;
        let id = match version {
            2 => u32::from(infe.u16()?),
            3 => infe.u32()?,
            _ => continue,
        };
        if id == item {
            return Ok(flags & 1 == 1);
        }
    }
    Err(ImageError::Unreadable)
}

/// The property indices (from 1, 0 meaning none) of `item`'s first entry in an `ipma` box,
/// in order. Every entry is read, so a damaged one is refused as libheif refuses it.
fn associations(ipma: &[u8], item: u32) -> Result<Option<Vec<usize>>, ImageError> {
    let mut fields = Fields(ipma);
    let (version, flags) = fields.version()?;
    if version > 1 {
        return Err(ImageError::Unreadable);
    }
    let mut found = None;
    for _ in 0..fields.u32()? {
        let id = if version < 1 {
            u32::from(fields.u16()?)
        } else {
            fields.u32()?
        };
        let mut indices = Vec::new();
        for _ in 0..fields.u8()? {
            // The top bit marks an essential property.
            indices.push(if flags & 1 == 1 {
                usize::from(fields.u16()? & 0x7FFF)
            } else {
                usize::from(fields.u8()? & 0x7F)
            });
        }
        if id == item && found.is_none() {
            found = Some(indices);
        }
    }
    Ok(found)
}

/// The shown size of an item with these properties, or the refusal its conversion would
/// meet. `ispe` comes first, whatever its place; `clap` and `irot` follow in order.
fn sized(properties: &[Child]) -> Result<(u32, u32), ImageError> {
    let mut coded = None;
    for (_, body) in properties.iter().filter(|(kind, _)| kind == b"ispe") {
        let mut fields = Fields(body);
        if fields.version()?.0 != 0 {
            return Err(ImageError::Unreadable);
        }
        coded = Some((fields.u32()?, fields.u32()?));
    }
    let coded = coded.ok_or(ImageError::Unreadable)?;
    // `handle` is the size libheif reports before decoding; `shown` the decoded image's.
    let (mut handle, mut shown) = (coded, coded);
    for (kind, body) in properties {
        match kind {
            b"irot" if Fields(body).u8()? % 2 == 1 => {
                handle = (handle.1, handle.0);
                shown = (shown.1, shown.0);
            }
            b"clap" => {
                let clap = Clap::parse(body)?;
                handle = clap.rounded()?;
                shown = clap.crop(shown)?;
            }
            _ => {}
        }
    }
    for (width, height) in [handle, coded] {
        if u64::from(width) * u64::from(height) > MAX_PIXELS {
            return Err(ImageError::TooLarge { width, height });
        }
    }
    if shown.0 == 0 || shown.1 == 0 {
        return Err(ImageError::Unreadable);
    }
    Ok(shown)
}

/// The largest numerator or denominator libheif keeps in a reduced [`Fraction`]
/// (`MAX_FRACTION_VALUE`).
const MAX_FRACTION: i32 = 0x10000;

/// libheif's `Fraction` (libheif/box.cc), with its rounding and reductions, so that a crop is
/// placed exactly as the helper places it.
#[derive(Debug, Clone, Copy)]
struct Fraction {
    numerator: i32,
    denominator: i32,
}

impl Fraction {
    /// `Fraction(int32_t, int32_t)`: halved until both parts are in a safe range.
    fn reduced(mut numerator: i32, mut denominator: i32) -> Self {
        while !(-MAX_FRACTION..=MAX_FRACTION).contains(&denominator) {
            numerator /= 2;
            denominator /= 2;
        }
        while denominator > 1 && !(-MAX_FRACTION..=MAX_FRACTION).contains(&numerator) {
            numerator /= 2;
            denominator /= 2;
        }
        Self {
            numerator,
            denominator,
        }
    }

    /// `Fraction(int64_t, int64_t)`: halved, rounding away from zero, until both fit 32 bits.
    fn wide(mut numerator: i64, mut denominator: i64) -> Self {
        let away = |value: i64| if value >= 0 { 1 } else { -1 };
        while i32::try_from(numerator).is_err() || i32::try_from(denominator).is_err() {
            numerator = (numerator + away(numerator)) / 2;
            denominator = (denominator + away(denominator)) / 2;
        }
        Self {
            numerator: numerator as i32,
            denominator: denominator as i32,
        }
    }

    /// `Fraction::from_signed`: refused outside 32 bits or with a zero denominator.
    fn checked(numerator: i64, denominator: i64) -> Result<Self, ImageError> {
        let numerator = i32::try_from(numerator).map_err(|_| ImageError::Unreadable)?;
        let denominator = i32::try_from(denominator).map_err(|_| ImageError::Unreadable)?;
        let fraction = Self::reduced(numerator, denominator);
        if fraction.denominator == 0 {
            return Err(ImageError::Unreadable);
        }
        Ok(fraction)
    }

    fn plus(self, other: Self) -> Self {
        let (a, b) = (i64::from(self.numerator), i64::from(self.denominator));
        let (c, d) = (i64::from(other.numerator), i64::from(other.denominator));
        if b == d {
            Self::wide(a + c, b)
        } else {
            Self::wide(a * d + c * b, b * d)
        }
    }

    fn minus(self, other: Self) -> Self {
        let (a, b) = (i64::from(self.numerator), i64::from(self.denominator));
        let (c, d) = (i64::from(other.numerator), i64::from(other.denominator));
        if b == d {
            Self::wide(a - c, b)
        } else {
            Self::wide(a * d - c * b, b * d)
        }
    }

    fn plus_int(self, value: i32) -> Self {
        let denominator = i64::from(self.denominator);
        Self::wide(
            i64::from(self.numerator) + i64::from(value) * denominator,
            denominator,
        )
    }

    fn half(self) -> Self {
        Self::wide(i64::from(self.numerator), i64::from(self.denominator) * 2)
    }

    /// `round_down`: truncated toward zero.
    fn round_down(self) -> Result<i32, ImageError> {
        self.numerator
            .checked_div(self.denominator)
            .ok_or(ImageError::Unreadable)
    }

    /// `round`: half added, then truncated toward zero.
    fn round(self) -> Result<i32, ImageError> {
        let denominator = i64::from(self.denominator);
        if denominator == 0 {
            return Err(ImageError::Unreadable);
        }
        i32::try_from((i64::from(self.numerator) + denominator / 2) / denominator)
            .map_err(|_| ImageError::Unreadable)
    }
}

/// A `clap` box: the clean aperture's size and its offset from the image's centre.
struct Clap {
    width: Fraction,
    height: Fraction,
    horizontal: Fraction,
    vertical: Fraction,
}

impl Clap {
    fn parse(body: &[u8]) -> Result<Self, ImageError> {
        let mut fields = Fields(body);
        let mut values = [0u32; 8];
        for value in &mut values {
            *value = fields.u32()?;
        }
        let [
            width,
            width_d,
            height,
            height_d,
            horizontal,
            horizontal_d,
            vertical,
            vertical_d,
        ] = values;
        // The offsets' numerators are signed; everything else is unsigned.
        Ok(Self {
            width: Fraction::checked(width.into(), width_d.into())?,
            height: Fraction::checked(height.into(), height_d.into())?,
            horizontal: Fraction::checked((horizontal as i32).into(), horizontal_d.into())?,
            vertical: Fraction::checked((vertical as i32).into(), vertical_d.into())?,
        })
    }

    /// The size libheif reports before decoding: the aperture rounded, not clipped.
    fn rounded(&self) -> Result<(u32, u32), ImageError> {
        let side = |fraction: Fraction| {
            u32::try_from(fraction.round()?)
                .ok()
                .filter(|&side| side > 0)
                .ok_or(ImageError::Unreadable)
        };
        Ok((side(self.width)?, side(self.height)?))
    }

    /// The size of an image `width` by `height` once cropped: `Box_clap::get_crop`, then
    /// clipped to the image as the decoder does.
    fn crop(&self, (width, height): (u32, u32)) -> Result<(u32, u32), ImageError> {
        if width == 0 || height == 0 {
            return Err(ImageError::Unreadable);
        }
        let half = |side: u32| Fraction::checked(i64::from(side) - 1, 2);
        let centre_x = self.horizontal.plus(half(width)?);
        let centre_y = self.vertical.plus(half(height)?);
        let left = centre_x
            .minus(self.width.plus_int(-1).half())
            .round_down()?;
        let top = centre_y.minus(self.height.plus_int(-1).half()).round()?;
        let right = self.width.plus_int(-1).plus_int(left).round()?;
        let bottom = self.height.plus_int(-1).plus_int(top).round()?;
        let clip = |low: i32, high: i32, side: u32| -> Result<u32, ImageError> {
            let low = i64::from(low.max(0));
            // A negative edge, read as unsigned as libheif reads it, is past the image too.
            let high = match u32::try_from(high) {
                Ok(high) if high < side => i64::from(high),
                _ => i64::from(side) - 1,
            };
            u32::try_from(high - low + 1)
                .ok()
                .filter(|&side| side > 0)
                .ok_or(ImageError::Unreadable)
        };
        Ok((clip(left, right, width)?, clip(top, bottom, height)?))
    }
}

/// The size of the first visual track's frames, from the `moov` box's body: the frame the
/// helper decodes from a sequence with no still image. As libheif reads it (track_visual.cc),
/// that is the size in the sample entry chunk 1 uses, and the track must have chunks.
fn track_size(moov: &[u8]) -> Result<(u32, u32), ImageError> {
    for (_, trak) in children(moov)?.iter().filter(|(kind, _)| kind == b"trak") {
        let mdia = descend(trak, &[b"mdia"])?;
        let mut hdlr = Fields(descend(mdia, &[b"hdlr"])?);
        hdlr.version()?;
        hdlr.skip(4)?;
        if !matches!(&hdlr.take::<4>()?, b"pict" | b"vide") {
            continue;
        }
        let stbl = children(descend(mdia, &[b"minf", b"stbl"])?)?;
        let mut chunks = Fields(
            child(&stbl, b"stco")
                .or_else(|| child(&stbl, b"co64"))
                .ok_or(ImageError::Unreadable)?,
        );
        chunks.version()?;
        if chunks.u32()? == 0 {
            return Err(ImageError::Unreadable);
        }
        let entry = chunk_one_entry(child(&stbl, b"stsc").ok_or(ImageError::Unreadable)?)?;
        let mut stsd = Fields(child(&stbl, b"stsd").ok_or(ImageError::Unreadable)?);
        stsd.version()?;
        stsd.u32()?;
        let (_, entry) = *entry
            .checked_sub(1)
            .and_then(|index| children(stsd.0).ok()?.get(index as usize).copied())
            .as_ref()
            .ok_or(ImageError::Unreadable)?;
        // VisualSampleEntry: 6 reserved bytes, the data reference, 16 more bytes, the size.
        let mut entry = Fields(entry);
        entry.skip(24)?;
        let (width, height) = (u32::from(entry.u16()?), u32::from(entry.u16()?));
        if width == 0 || height == 0 {
            return Err(ImageError::Unreadable);
        }
        return Ok((width, height));
    }
    Err(ImageError::Unreadable)
}

/// The sample description index (from 1) of chunk 1, from an `stsc` box's body: that of the
/// last entry starting at or before it. Entries must be in order, as libheif requires.
fn chunk_one_entry(stsc: &[u8]) -> Result<u32, ImageError> {
    let mut fields = Fields(stsc);
    if fields.version()?.0 > 0 {
        return Err(ImageError::Unreadable);
    }
    let (mut previous, mut found) = (0, None);
    for _ in 0..fields.u32()? {
        let (first_chunk, _samples, description) = (fields.u32()?, fields.u32()?, fields.u32()?);
        if first_chunk <= previous {
            return Err(ImageError::Unreadable);
        }
        previous = first_chunk;
        if first_chunk <= 1 {
            found = Some(description);
        }
    }
    found.ok_or(ImageError::Unreadable)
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
        // fixtures/HEIF.md: sizes as shown, after the quarter turn.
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
        ] {
            assert_eq!(size_of(fixture(name)), Ok(size), "{name}");
        }
        // animated.avif with no still image, as check_heif_helper.py makes it: its frames' size.
        let mut sequence = fixture("animated.avif");
        let meta = sequence.windows(4).position(|w| w == b"meta").unwrap();
        sequence[meta..meta + 4].copy_from_slice(b"free");
        assert_eq!(size_of(sequence), Ok((64, 48)));
        assert_eq!(
            size_of(fixture("oversized.heic")),
            Err(ImageError::TooLarge {
                width: 10_000,
                height: 20_000
            })
        );
    }

    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    fn full(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
        let mut out = flags.to_be_bytes().to_vec();
        out[0] = version;
        out.extend_from_slice(body);
        boxed(kind, &out)
    }

    fn ispe(width: u32, height: u32) -> Vec<u8> {
        let mut body = width.to_be_bytes().to_vec();
        body.extend(height.to_be_bytes());
        full(b"ispe", 0, 0, &body)
    }

    fn clap(width: u32, height: u32, horizontal: i32, vertical: i32) -> Vec<u8> {
        let body: Vec<u8> = [
            width,
            1,
            height,
            1,
            horizontal as u32,
            1,
            vertical as u32,
            1,
        ]
        .iter()
        .flat_map(|value| value.to_be_bytes())
        .collect();
        boxed(b"clap", &body)
    }

    fn turn() -> Vec<u8> {
        boxed(b"irot", &[1])
    }

    /// An `ipma` body giving item 1 `indices`, each marked essential.
    fn ipma_entry(indices: &[u8]) -> Vec<u8> {
        let mut entry = vec![0, 1, indices.len() as u8];
        entry.extend(indices.iter().map(|index| index | 0x80));
        entry
    }

    /// A file with a `meta` box of handler `handler` whose item 1, the primary, has the
    /// properties `ipma` (bodies of entries) gives it from `properties`.
    fn image_file(
        handler: &[u8; 4],
        properties: &[Vec<u8>],
        entries: &[Vec<u8>],
        hidden: bool,
    ) -> Vec<u8> {
        let infe = full(
            b"infe",
            2,
            u32::from(hidden),
            &[0, 1, 0, 0, b'a', b'v', b'0', b'1'],
        );
        let mut iinf = 1u16.to_be_bytes().to_vec();
        iinf.extend(infe);
        let mut ipma = (entries.len() as u32).to_be_bytes().to_vec();
        ipma.extend(entries.concat());
        let iprp = [
            boxed(b"ipco", &properties.concat()),
            full(b"ipma", 0, 0, &ipma),
        ]
        .concat();
        let mut hdlr = vec![0; 4];
        hdlr.extend_from_slice(handler);
        hdlr.extend([0; 13]);
        let meta = [
            full(b"hdlr", 0, 0, &hdlr),
            full(b"pitm", 0, 0, &[0, 1]),
            full(b"iloc", 0, 0, &[0, 0, 0, 0]),
            full(b"iinf", 0, 0, &iinf),
            boxed(b"iprp", &iprp),
        ]
        .concat();
        [
            boxed(b"ftyp", b"heic\0\0\0\0mif1"),
            full(b"meta", 0, 0, &meta),
        ]
        .concat()
    }

    /// An image file whose primary item has `properties` in that order.
    fn still(properties: &[Vec<u8>], hidden: bool) -> Vec<u8> {
        let indices: Vec<u8> = (1..=properties.len() as u8).collect();
        image_file(b"pict", properties, &[ipma_entry(&indices)], hidden)
    }

    #[test]
    fn the_size_comes_first_then_crops_and_turns_in_order() {
        assert_eq!(size_of(still(&[turn(), ispe(64, 48)], false)), Ok((48, 64)));
        // A later ispe replaces the size, not the turn.
        let both = [ispe(10, 10), turn(), ispe(64, 48)];
        assert_eq!(size_of(still(&both, false)), Ok((48, 64)));
        // A centred crop, then a turn; and a turn, then the crop of the turned image.
        let centred = [ispe(100, 80), clap(60, 40, 0, 0), turn()];
        assert_eq!(size_of(still(&centred, false)), Ok((40, 60)));
        let turned = [ispe(100, 80), turn(), clap(60, 40, 0, 0)];
        assert_eq!(size_of(still(&turned, false)), Ok((60, 40)));
    }

    #[test]
    fn a_crop_is_placed_by_its_offsets_and_clipped_to_the_image() {
        // 100 by 100, an 80 by 80 aperture moved 30 right: columns 40 to 119, clipped to 99.
        let moved = [ispe(100, 100), clap(80, 80, 30, 0)];
        assert_eq!(size_of(still(&moved, false)), Ok((60, 80)));
        // libheif rounds the negative top edge, -5, toward zero, to -4.
        let up_left = [ispe(100, 100), clap(80, 80, -30, -15)];
        assert_eq!(size_of(still(&up_left, false)), Ok((60, 76)));
        // Wholly outside the image, or empty: libheif refuses it.
        for refused in [clap(10, 10, 500, 0), clap(0, 10, 0, 0)] {
            assert_eq!(
                size_of(still(&[ispe(100, 100), refused], false)),
                Err(ImageError::Unreadable)
            );
        }
        // A numerator past 31 bits is refused, as libheif refuses it.
        let mut wide = clap(80, 80, 0, 0);
        wide[8..12].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(
            size_of(still(&[ispe(100, 100), wide], false)),
            Err(ImageError::Unreadable)
        );
    }

    /// What the pinned helper decoded from p3-nclx.avif (64 by 48) with each of these `clap`
    /// boxes added: width, its denominator, height, its denominator, then the offsets.
    #[test]
    fn crops_match_what_the_helper_decodes() {
        for (values, size) in [
            ([40, 1, 30, 1, 0, 1, 0, 1], (40, 30)),
            ([40, 1, 30, 1, 20, 1, 0, 1], (32, 30)),
            ([40, 1, 30, 1, -15, 1, -9, 1], (37, 30)),
            ([41, 1, 33, 1, 3, 1, -4, 1], (41, 33)),
            ([81, 2, 61, 2, 5, 2, -7, 2], (41, 31)),
            ([60, 1, 40, 1, 30, 1, 20, 1], (32, 24)),
            ([100, 3, 70, 3, -10, 3, 11, 3], (33, 23)),
        ] {
            let body: Vec<u8> = values
                .iter()
                .flat_map(|&value: &i32| value.to_be_bytes())
                .collect();
            let properties = [ispe(64, 48), boxed(b"clap", &body)];
            assert_eq!(size_of(still(&properties, false)), Ok(size), "{values:?}");
        }
    }

    #[test]
    fn the_coded_size_and_the_unclipped_crop_count_against_the_limit() {
        // A small crop of an image over the limit is refused, as the helper refuses it.
        let small_crop = [ispe(20_000, 10_000), clap(100, 100, 0, 0)];
        assert_eq!(
            size_of(still(&small_crop, false)),
            Err(ImageError::TooLarge {
                width: 20_000,
                height: 10_000
            })
        );
        // So is an aperture over the limit, though clipping would make it small.
        let large_aperture = [ispe(100, 100), clap(20_000, 10_000, 0, 0)];
        assert_eq!(
            size_of(still(&large_aperture, false)),
            Err(ImageError::TooLarge {
                width: 20_000,
                height: 10_000
            })
        );
    }

    /// A track of handler `handler` with these sample entry sizes, chunk 1 using entry
    /// `description` (from 1), and `chunks` chunks.
    fn track(handler: &[u8; 4], sizes: &[(u16, u16)], description: u32, chunks: u32) -> Vec<u8> {
        let mut hdlr = vec![0; 4];
        hdlr.extend_from_slice(handler);
        hdlr.extend([0; 13]);
        let mut stsd = (sizes.len() as u32).to_be_bytes().to_vec();
        for (width, height) in sizes {
            let mut entry = vec![0; 24];
            entry.extend(width.to_be_bytes());
            entry.extend(height.to_be_bytes());
            entry.extend([0; 50]);
            stsd.extend(boxed(b"av01", &entry));
        }
        let stsc: Vec<u8> = [1, 1, 1, description]
            .iter()
            .flat_map(|value: &u32| value.to_be_bytes())
            .collect();
        let mut stco = chunks.to_be_bytes().to_vec();
        stco.extend((0..chunks).flat_map(|_| 0u32.to_be_bytes()));
        let stbl = [
            full(b"stsd", 0, 0, &stsd),
            full(b"stsc", 0, 0, &stsc),
            full(b"stco", 0, 0, &stco),
        ]
        .concat();
        let mdia = [
            full(b"hdlr", 0, 0, &hdlr),
            boxed(b"minf", &boxed(b"stbl", &stbl)),
        ]
        .concat();
        boxed(b"trak", &boxed(b"mdia", &mdia))
    }

    #[test]
    fn a_file_without_an_image_meta_box_uses_its_first_visual_track() {
        let tracks = [
            track(b"soun", &[(9, 9)], 1, 1),
            track(b"pict", &[(320, 180), (640, 360)], 2, 1),
        ];
        let moov = boxed(b"moov", &tracks.concat());
        let alone = [
            boxed(b"ftyp", b"avisavis"),
            moov.clone(),
            boxed(b"mdat", &[1]),
        ]
        .concat();
        assert_eq!(size_of(alone), Ok((640, 360)));
        // A meta box that does not describe images leaves the track to be shown.
        let mut other = image_file(b"null", &[ispe(64, 48)], &[ipma_entry(&[1])], false);
        other.extend(&moov);
        assert_eq!(size_of(other), Ok((640, 360)));
        let mut shown = still(&[ispe(64, 48)], false);
        shown.extend(&moov);
        assert_eq!(size_of(shown), Ok((64, 48)));
        // libheif refuses an image meta box with a hidden primary item, and a track with no
        // chunks has no size.
        let mut hidden = still(&[ispe(64, 48)], true);
        hidden.extend(&moov);
        assert_eq!(size_of(hidden), Err(ImageError::Unreadable));
        let empty = boxed(b"moov", &track(b"vide", &[(640, 360)], 1, 0));
        let no_chunks = [boxed(b"ftyp", b"avisavis"), empty].concat();
        assert_eq!(size_of(no_chunks), Err(ImageError::Unreadable));
    }

    #[test]
    fn index_0_is_no_property_and_the_first_entry_for_an_item_counts() {
        let properties = [ispe(64, 48), turn()];
        let entries = [ipma_entry(&[0, 1]), ipma_entry(&[1, 2])];
        assert_eq!(
            size_of(image_file(b"pict", &properties, &entries, false)),
            Ok((64, 48))
        );
        let missing = [ipma_entry(&[1, 3])];
        assert_eq!(
            size_of(image_file(b"pict", &properties, &missing, false)),
            Err(ImageError::Unreadable)
        );
    }

    #[test]
    fn box_sizes_and_versions_are_checked() {
        let good = still(&[ispe(64, 48)], false);
        let at = |kind: &[u8]| good.windows(4).position(|w| w == kind).unwrap() - 4;
        let meta = at(b"meta");
        // A size of 0 runs to the end of the file; a 64-bit size is read too.
        let mut to_end = good.clone();
        to_end[meta..meta + 4].copy_from_slice(&[0; 4]);
        assert_eq!(size_of(to_end), Ok((64, 48)));
        let body = &good[meta + 8..];
        let mut large = good[..meta].to_vec();
        large.extend(1u32.to_be_bytes());
        large.extend_from_slice(b"meta");
        large.extend((body.len() as u64 + 16).to_be_bytes());
        large.extend_from_slice(body);
        assert_eq!(size_of(large), Ok((64, 48)));
        let changed = |offset: usize, value: u8| {
            let mut bytes = good.clone();
            bytes[offset] = value;
            bytes
        };
        let mut past_end = good.clone();
        past_end[meta..meta + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        for bytes in [
            good[..meta + 40].to_vec(),
            past_end,
            changed(at(b"pitm") + 8, 2),
            changed(at(b"ipma") + 8, 2),
            changed(at(b"ispe") + 8, 1),
            // A primary item iinf does not list.
            changed(at(b"pitm") + 13, 2),
            boxed(b"ftyp", b"heicmif1"),
            Vec::new(),
        ] {
            assert_eq!(size_of(bytes), Err(ImageError::Unreadable));
        }
    }
}
