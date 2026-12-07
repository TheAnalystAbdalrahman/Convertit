//! Reads what a JPEG's metadata says, and removes it ([`remove::remove`]).
//!
//! A JPEG is a series of marker segments. [`parse`] splits a file into them, walking the
//! coded data of each scan to find the next marker, and sorts each into image data, which
//! the tool never changes, and metadata. Every length is checked against the file, and the
//! work stays in proportion to the file's size.

use std::ops::Range;

use super::{Found, Unreadable, mentions_location, tiff};

pub mod remove;

pub(crate) const EXIF: &[u8] = b"Exif\0\0";
/// The name EXIF headers start with; some writers follow it with a byte other than zero.
const EXIF_NAME: &[u8] = b"Exif\0";
const XMP: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const XMP_EXTENDED: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
const ICC: &[u8] = b"ICC_PROFILE\0";
const PHOTOSHOP: &[u8] = b"Photoshop 3.0\0";
const MPF: &[u8] = b"MPF\0";
/// Extended XMP chunks start with the full packet's GUID, length and the chunk's offset.
const XMP_CHUNK_HEADER: usize = 32 + 4 + 4;
/// How many thumbnails deep EXIF is read. EXIF in a thumbnail deeper still counts as
/// location, unread.
pub(crate) const THUMBNAILS_READ: u32 = 1;
/// The most EXIF headers looked for in segments not read as EXIF and in data after the
/// end of the image, across a file. One more counts as location, unread.
pub(crate) const MAX_EMBEDDED_EXIF: usize = 16;

/// What a part of a JPEG holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The start and end markers, tables, frame and scan headers with their coded data,
    /// and every other segment the decoder uses: never changed.
    Image,
    /// APP0 (JFIF), APP2 ICC profiles and APP14 (Adobe), which say how to show the image
    /// and hold nothing personal.
    Display,
    /// APP1 EXIF.
    Exif,
    /// APP1 XMP, standard or extended.
    Xmp,
    /// APP13 Photoshop resources, which hold IPTC.
    Photoshop,
    /// APP2 MPF: an index of extra images stored after the end of the image.
    Mpf,
    /// Comments and every other application segment.
    Other,
}

/// A segment, with any fill bytes before it and, for a scan, its coded data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Part {
    pub range: Range<usize>,
    /// What follows the segment's length; empty for markers that have none.
    pub body: Range<usize>,
    pub kind: Kind,
}

/// A JPEG split into parts, which follow each other from its first byte to the end of its
/// end-of-image marker, and what follows that marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Jpeg {
    pub parts: Vec<Part>,
    pub trailing: Range<usize>,
}

/// Splits JPEG `bytes` into parts. Fails on anything else, and on a file that ends, or
/// whose segments run past its end, before the end-of-image marker.
pub(crate) fn parse(bytes: &[u8]) -> Result<Jpeg, Unreadable> {
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return Err(Unreadable);
    }
    let image = |range: Range<usize>| Part {
        body: range.end..range.end,
        range,
        kind: Kind::Image,
    };
    let mut parts = vec![image(0..2)];
    let mut at = 2;
    loop {
        let start = at;
        while bytes.get(at..at + 2) == Some(&[0xFF, 0xFF]) {
            at += 1; // Fill bytes before a marker.
        }
        let Some(&[0xFF, marker]) = bytes.get(at..at + 2) else {
            return Err(Unreadable);
        };
        at += 2;
        match marker {
            0xD9 => {
                parts.push(image(start..at));
                return Ok(Jpeg {
                    parts,
                    trailing: at..bytes.len(),
                });
            }
            0x01 | 0xD0..=0xD7 => {
                parts.push(image(start..at));
                continue;
            }
            0x00 | 0xD8 => return Err(Unreadable),
            _ => {}
        }
        let Some(&[high, low]) = bytes.get(at..at + 2) else {
            return Err(Unreadable);
        };
        let length = usize::from(u16::from_be_bytes([high, low]));
        let end = at + length;
        if length < 2 || end > bytes.len() {
            return Err(Unreadable);
        }
        let body = at + 2..end;
        let kind = kind(marker, &bytes[body.clone()]);
        let end = if marker == 0xDA {
            coded_end(bytes, end)?
        } else {
            end
        };
        parts.push(Part {
            range: start..end,
            body,
            kind,
        });
        at = end;
    }
}

/// Where the coded data of a scan, from `at`, ends: at the next marker, a run of 0xFF
/// bytes followed by neither a stuffed zero nor a restart marker. As in libjpeg, the extra
/// 0xFF bytes of a run are fill, also before a stuffed zero or a restart marker.
fn coded_end(bytes: &[u8], mut at: usize) -> Result<usize, Unreadable> {
    loop {
        let next = bytes[at..]
            .iter()
            .position(|&byte| byte == 0xFF)
            .ok_or(Unreadable)?;
        let found = at + next;
        let mut after = found + 1;
        while bytes.get(after) == Some(&0xFF) {
            after += 1;
        }
        match bytes.get(after) {
            None => return Err(Unreadable),
            Some(0x00 | 0xD0..=0xD7) => at = after + 1,
            Some(_) => return Ok(found),
        }
    }
}

fn kind(marker: u8, body: &[u8]) -> Kind {
    match marker {
        0xE1 if body.starts_with(EXIF) => Kind::Exif,
        0xE1 if body.starts_with(XMP) || body.starts_with(XMP_EXTENDED) => Kind::Xmp,
        0xE2 if body.starts_with(ICC) => Kind::Display,
        0xE2 if body.starts_with(MPF) => Kind::Mpf,
        0xED if body.starts_with(PHOTOSHOP) => Kind::Photoshop,
        // A JFXX thumbnail may be a JPEG with metadata of its own; the image does not need it.
        0xE0 if body.starts_with(b"JFXX\0") => Kind::Other,
        0xE0 | 0xEE => Kind::Display,
        0xE1..=0xEF | 0xFE => Kind::Other,
        _ => Kind::Image,
    }
}

/// What the metadata of JPEG `bytes` holds. EXIF and Photoshop data that cannot be read
/// count as saying where the photo was taken, since they may.
pub fn inspect(bytes: &[u8]) -> Result<Found, Unreadable> {
    let jpeg = parse(bytes)?;
    Ok(found(bytes, &jpeg))
}

/// What the metadata of `bytes`, split into `jpeg`, holds. Camera and date come from the
/// first EXIF segment that can be read.
pub(crate) fn found(bytes: &[u8], jpeg: &Jpeg) -> Found {
    let mut found = Found::default();
    let mut described = false;
    let mut xmp = Vec::new();
    let mut budget = MAX_EMBEDDED_EXIF;
    for part in &jpeg.parts {
        let body = &bytes[part.body.clone()];
        match part.kind {
            Kind::Image | Kind::Display => {}
            Kind::Exif => add_exif(&mut found, &mut described, &body[EXIF.len()..]),
            Kind::Xmp => {
                found.personal = true;
                xmp.push(body);
            }
            Kind::Photoshop => {
                found.personal = true;
                found.location |= photoshop_location(&body[PHOTOSHOP.len()..]);
            }
            Kind::Mpf | Kind::Other => {
                found.personal = true;
                found.location |= embedded_location(body, &mut budget);
            }
        }
    }
    found.location |= xmp_location(&xmp);
    if !jpeg.trailing.is_empty() {
        found.personal = true;
        found.location |= embedded_location(&bytes[jpeg.trailing.clone()], &mut budget);
    }
    found
}

/// Adds what EXIF `data` holds to `found`. Unreadable EXIF counts as saying where the
/// photo was taken. The camera and date come from the first EXIF that can be read, which
/// sets `described`.
pub(crate) fn add_exif(found: &mut Found, described: &mut bool, data: &[u8]) {
    found.personal |= personal_exif(data);
    match tiff::read(data) {
        Ok(facts) => {
            found.location |= exif_location(data, &facts, THUMBNAILS_READ);
            if !*described {
                found.camera = facts.camera;
                found.taken = facts.taken;
                *described = true;
            }
        }
        Err(tiff::Damaged) => found.location = true,
    }
}

/// Whether EXIF `data` holds more than the orientation-only EXIF "All personal data"
/// leaves.
fn personal_exif(data: &[u8]) -> bool {
    let orientation = tiff::read(data).ok().and_then(|facts| facts.orientation);
    tiff::orientation_only(orientation).as_deref() != Some(data)
}

/// Whether EXIF `data`, whose facts are `facts`, says where the photo was taken, itself
/// or in the EXIF of its thumbnail, read `depth` thumbnails deep.
fn exif_location(data: &[u8], facts: &tiff::ExifFacts, depth: u32) -> bool {
    facts.location
        || facts
            .thumbnail
            .clone()
            .is_some_and(|thumbnail| thumbnail_location(&data[thumbnail], depth))
}

/// Whether EXIF `data` says where the photo was taken, as [`exif_location`] does, or
/// cannot be read and so may.
pub(crate) fn exif_or_damage_location(data: &[u8], depth: u32) -> bool {
    match tiff::read(data) {
        Ok(facts) => exif_location(data, &facts, depth),
        Err(tiff::Damaged) => true,
    }
}

/// Whether the EXIF of JPEG thumbnail `bytes` says where the photo was taken; at `depth`
/// 0, any EXIF it holds counts, unread.
fn thumbnail_location(bytes: &[u8], depth: u32) -> bool {
    header_exif(bytes).any(|range| depth == 0 || exif_or_damage_location(&bytes[range], depth - 1))
}

/// Where the EXIF data of the APP1 segments before the first scan of JPEG `bytes` is.
/// Reading stops, without failing, at the first segment that cannot be read, as a small
/// thumbnail may be cut short; an EXIF segment cut short is given up to the end.
pub(crate) fn header_exif(bytes: &[u8]) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut at = if bytes.starts_with(&[0xFF, 0xD8]) {
        2
    } else {
        bytes.len()
    };
    std::iter::from_fn(move || {
        loop {
            while bytes.get(at..at + 2) == Some(&[0xFF, 0xFF]) {
                at += 1; // Fill bytes before a marker.
            }
            let Some(&[0xFF, marker]) = bytes.get(at..at + 2) else {
                return None;
            };
            if matches!(marker, 0x01 | 0xD0..=0xD7) {
                at += 2; // A marker without a length, as `parse` reads it.
                continue;
            }
            let Some(&[high, low]) = bytes.get(at + 2..at + 4) else {
                return None;
            };
            let length = usize::from(u16::from_be_bytes([high, low]));
            if matches!(marker, 0x00 | 0xD8..=0xDA) || length < 2 {
                return None;
            }
            let body = at + 4..at + 2 + length;
            let Some(segment) = bytes.get(body.clone()) else {
                // A segment cut short ends the reading, but EXIF it starts is given as far
                // as it goes: what is left of it may still say where.
                at = bytes.len();
                let rest = &bytes[body.start.min(bytes.len())..];
                return (marker == 0xE1 && rest.starts_with(EXIF))
                    .then(|| body.start + EXIF.len()..bytes.len());
            };
            at = body.end;
            if marker == 0xE1 && segment.starts_with(EXIF) {
                return Some(body.start + EXIF.len()..body.end);
            }
        }
    })
}

/// Whether XMP segment `bodies` name a place, in a standard packet or in an extended one.
fn xmp_location(bodies: &[&[u8]]) -> bool {
    let mut chunks = Vec::new();
    for body in bodies {
        if let Some(packet) = body.strip_prefix(XMP) {
            if mentions_location(packet) {
                return true;
            }
        } else if let Some(rest) = body.strip_prefix(XMP_EXTENDED) {
            match rest.split_at_checked(XMP_CHUNK_HEADER) {
                Some((header, chunk)) => {
                    let (guid, numbers) = header.split_at(32);
                    let offset =
                        u32::from_be_bytes([numbers[4], numbers[5], numbers[6], numbers[7]]);
                    chunks.push((guid, offset, chunk));
                }
                None if mentions_location(rest) => return true,
                None => {}
            }
        }
    }
    extended_location(chunks)
}

/// Whether extended XMP `chunks` (GUID, offset, bytes) name a place. Each packet is put
/// back together by offset, as readers do, so that no word is missed where chunks are
/// cut or repeated. Chunks that give the same part different bytes count, since a reader
/// could take either; a gap starts a new run, as the bytes before and after it do not
/// join.
fn extended_location(mut chunks: Vec<(&[u8], u32, &[u8])>) -> bool {
    chunks.sort_unstable_by_key(|&(guid, offset, _)| (guid, offset));
    let mut run = Vec::new();
    let (mut run_guid, mut run_start): (&[u8], u64) = (&[], 0);
    for (guid, offset, data) in chunks {
        let offset = u64::from(offset);
        let run_end = run_start + run.len() as u64;
        if guid != run_guid || offset > run_end {
            if mentions_location(&run) {
                return true;
            }
            run.clear();
            (run_guid, run_start) = (guid, offset);
        }
        // The part of the chunk the run already holds must match it.
        let at = (offset - run_start) as usize;
        let repeated = (run.len() - at).min(data.len());
        if run[at..at + repeated] != data[..repeated] {
            return true;
        }
        run.extend_from_slice(&data[repeated..]);
    }
    mentions_location(&run)
}

/// Whether Photoshop resources `bytes` say where the photo was taken, in an EXIF (0x0422
/// or 0x0423) or XMP (0x0424) copy they hold. Resources that cannot be read count.
fn photoshop_location(mut bytes: &[u8]) -> bool {
    while !bytes.is_empty() {
        let Some(resource) = bytes.strip_prefix(b"8BIM") else {
            // Zeros may pad the last resource; anything else cannot be read.
            return bytes.iter().any(|&byte| byte != 0);
        };
        // An ID, then a name of a length byte and that many bytes, padded to even.
        let Some(&[high, low, name]) = resource.get(..3) else {
            return true;
        };
        let size_at = 2 + ((usize::from(name) + 2) & !1);
        let Some(&[s0, s1, s2, s3]) = resource.get(size_at..size_at + 4) else {
            return true;
        };
        let start = size_at + 4;
        let size = u32::from_be_bytes([s0, s1, s2, s3]) as usize;
        let Some(data) = start
            .checked_add(size)
            .and_then(|end| resource.get(start..end))
        else {
            return true;
        };
        let location = match u16::from_be_bytes([high, low]) {
            0x0422 | 0x0423 => exif_or_damage_location(data, THUMBNAILS_READ),
            0x0424 => mentions_location(data),
            _ => false,
        };
        if location {
            return true;
        }
        bytes = resource.get(start + size + size % 2..).unwrap_or_default();
    }
    false
}

/// Whether `bytes`, a segment not read as metadata of its own kind or the data after the
/// end of the image (such as the extra images an MPF index lists), says where the photo
/// was taken: in text naming a latitude or longitude, or in EXIF found by an `Exif\0`
/// header, which readers such as ExifTool also look for in such places. EXIF that cannot
/// be read there is ignored, since the header may be chance bytes. `budget` is how many
/// more headers may be read, across the whole file; past it, a header counts, unread.
pub(crate) fn embedded_location(bytes: &[u8], budget: &mut usize) -> bool {
    if mentions_location(bytes) {
        return true;
    }
    let mut at = 0;
    while let Some(next) = bytes[at..]
        .windows(EXIF_NAME.len())
        .position(|window| window == EXIF_NAME)
    {
        let Some(left) = budget.checked_sub(1) else {
            return true;
        };
        *budget = left;
        // The name is followed by one more byte, normally zero, then the TIFF data. Its
        // offsets may point anywhere in the bytes after it, as they do in an extra image
        // after the end; reading stays bounded by the directories' entries.
        let start = (at + next + EXIF.len()).min(bytes.len());
        let data = &bytes[start..];
        if tiff::read(data).is_ok_and(|facts| exif_location(data, &facts, THUMBNAILS_READ)) {
            return true;
        }
        at += next + EXIF_NAME.len();
    }
    false
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::image_metadata::tiff::tests::{located, phone};
    use image::codecs::jpeg::JpegEncoder;
    use image::{ExtendedColorType, ImageEncoder};
    use proptest::prelude::*;

    const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../fixtures/images");

    pub(crate) fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(std::path::Path::new(FIXTURES).join(name)).unwrap()
    }

    /// A small JPEG as an encoder writes it: JFIF and the image, nothing personal.
    pub(crate) fn plain() -> Vec<u8> {
        let pixels: Vec<u8> = (0..16 * 8 * 3).map(|i| (i * 7 % 251) as u8).collect();
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, 90)
            .write_image(&pixels, 16, 8, ExtendedColorType::Rgb8)
            .unwrap();
        out
    }

    pub(crate) fn segment(marker: u8, parts: &[&[u8]]) -> Vec<u8> {
        let body = parts.concat();
        let mut out = vec![0xFF, marker];
        out.extend(u16::try_from(body.len() + 2).unwrap().to_be_bytes());
        out.extend(body);
        out
    }

    /// `base` with `segments` right after its start marker and `trailing` after its end.
    pub(crate) fn with(base: &[u8], segments: &[Vec<u8>], trailing: &[u8]) -> Vec<u8> {
        let mut out = base[..2].to_vec();
        for segment in segments {
            out.extend(segment);
        }
        out.extend(&base[2..]);
        out.extend(trailing);
        out
    }

    pub(crate) fn exif(tiff: &[u8]) -> Vec<u8> {
        segment(0xE1, &[EXIF, tiff])
    }

    pub(crate) fn xmp(packet: &str) -> Vec<u8> {
        segment(0xE1, &[XMP, packet.as_bytes()])
    }

    pub(crate) fn extended_xmp(offset: u32, chunk: &str) -> Vec<u8> {
        let guid = [b'A'; 32];
        let length = 100u32.to_be_bytes();
        let offset = offset.to_be_bytes();
        segment(
            0xE1,
            &[XMP_EXTENDED, &guid, &length, &offset, chunk.as_bytes()],
        )
    }

    pub(crate) fn photoshop(resources: &[(u16, &[u8])]) -> Vec<u8> {
        let mut body = PHOTOSHOP.to_vec();
        for (id, data) in resources {
            body.extend(b"8BIM");
            body.extend(id.to_be_bytes());
            body.extend([0, 0]); // An empty name, padded to even.
            body.extend(u32::try_from(data.len()).unwrap().to_be_bytes());
            body.extend(*data);
            if data.len() % 2 == 1 {
                body.push(0);
            }
        }
        segment(0xED, &[&body])
    }

    /// A thumbnail JPEG whose EXIF is `tiff`.
    pub(crate) fn thumbnail(tiff: &[u8]) -> Vec<u8> {
        with(&[0xFF, 0xD8, 0xFF, 0xD9], &[exif(tiff)], &[])
    }

    /// A JPEG with every kind of metadata, a location in several, and an extra image.
    pub(crate) fn rich() -> Vec<u8> {
        let thumb = thumbnail(&phone(true, Some(located(true)), None));
        let extra = with(
            &plain(),
            &[exif(&phone(false, Some(located(false)), None))],
            &[],
        );
        let segments = [
            exif(&phone(false, Some(located(false)), Some(&thumb))),
            xmp("<exif:GPSLatitude>41,12.34N</exif:GPSLatitude>"),
            extended_xmp(0, "<dc:creator>Someone</dc:creator>"),
            photoshop(&[(0x0404, b"\x1c\x02\x5a\x00\x05Paris")]),
            segment(0xE2, &[ICC, b"\x01\x01profile"]),
            segment(0xE2, &[MPF, b"index"]),
            segment(0xEE, &[b"Adobe\0d\0\0\0\0\x01"]),
            segment(0xFE, &[b"a comment"]),
        ];
        with(&plain(), &segments, &extra)
    }

    pub(crate) fn assert_contiguous(bytes: &[u8], jpeg: &Jpeg) {
        let mut at = 0;
        for part in &jpeg.parts {
            assert_eq!(part.range.start, at);
            assert!(part.body.start >= part.range.start && part.body.end <= part.range.end);
            at = part.range.end;
        }
        assert_eq!(jpeg.trailing, at..bytes.len());
    }

    #[test]
    fn a_plain_jpeg_holds_nothing_and_its_parts_cover_it() {
        let bytes = plain();
        let jpeg = parse(&bytes).unwrap();
        assert_contiguous(&bytes, &jpeg);
        assert!(jpeg.trailing.is_empty());
        assert!(
            jpeg.parts
                .iter()
                .all(|part| matches!(part.kind, Kind::Image | Kind::Display))
        );
        assert_eq!(inspect(&bytes), Ok(Found::default()));
    }

    #[test]
    fn coded_data_with_stuffed_bytes_restarts_and_several_scans_is_walked() {
        for name in [
            "restarts.jpg",
            "progressive.jpg",
            "progressive-restarts.jpg",
            "progressive-grey.jpg",
            "cmyk.jpg",
        ] {
            let bytes = fixture(name);
            let jpeg = parse(&bytes).unwrap();
            assert_contiguous(&bytes, &jpeg);
            let scans: Vec<_> = jpeg
                .parts
                .iter()
                .filter(|part| !part.body.is_empty() && bytes[part.body.start - 3] == 0xDA)
                .collect();
            let least = if name.starts_with("progressive") {
                2
            } else {
                1
            };
            assert!(scans.len() >= least, "{name}");
            for scan in scans {
                let next = &bytes[scan.range.end..scan.range.end + 2];
                assert!(
                    next[0] == 0xFF && !matches!(next[1], 0x00 | 0xD0..=0xD7),
                    "{name}"
                );
            }
            assert!(!inspect(&bytes).unwrap().location, "{name}");
        }
    }

    #[test]
    fn fill_bytes_in_coded_data_are_part_of_the_scan() {
        let bytes = fixture("restarts.jpg");
        let scan = parse(&bytes)
            .unwrap()
            .parts
            .into_iter()
            .find(|part| !part.body.is_empty() && bytes[part.body.start - 3] == 0xDA)
            .unwrap();
        let coded = &bytes[scan.body.end..scan.range.end];
        // Fill before a restart marker, and before a stuffed zero, as libjpeg reads them.
        for follows in [0xD0..=0xD7, 0x00..=0x00] {
            let at = scan.body.end
                + coded
                    .windows(2)
                    .position(|pair| pair[0] == 0xFF && follows.contains(&pair[1]))
                    .unwrap();
            let mut filled = bytes.clone();
            filled.insert(at, 0xFF);
            let jpeg = parse(&filled).unwrap();
            assert_contiguous(&filled, &jpeg);
            let scans = jpeg
                .parts
                .iter()
                .filter(|part| !part.body.is_empty() && filled[part.body.start - 3] == 0xDA);
            assert_eq!(scans.count(), 1);
            let image = image::load_from_memory(&filled).unwrap();
            assert_eq!(image, image::load_from_memory(&bytes).unwrap());
        }
    }

    #[test]
    fn the_fixture_photo_has_a_camera_and_a_location() {
        assert_eq!(
            inspect(&fixture("orientation-6.jpg")),
            Ok(Found {
                location: true,
                camera: Some("Convertit fixture camera".into()),
                taken: None,
                personal: true,
            })
        );
    }

    #[test]
    fn camera_and_date_come_from_the_first_exif_that_can_be_read() {
        for big_endian in [true, false] {
            let segments = [
                exif(b"II*\0 not tiff"),
                exif(&phone(big_endian, None, None)),
                exif(b"MM\0* not tiff either"),
            ];
            let found = inspect(&with(&plain(), &segments, &[])).unwrap();
            assert_eq!(found.camera.as_deref(), Some("Canon EOS R5"));
            assert_eq!(found.taken.as_deref(), Some("2024:05:01 12:30:00"));
            let found = inspect(&with(&plain(), &segments[1..2], &[])).unwrap();
            assert!(found.personal && !found.location);
        }
    }

    #[test]
    fn exif_that_cannot_be_read_may_hold_a_location() {
        assert_eq!(
            inspect(&with(&plain(), &[exif(b"not tiff")], &[])),
            Ok(Found {
                location: true,
                personal: true,
                ..Found::default()
            })
        );
    }

    #[test]
    fn an_orientation_alone_is_not_personal() {
        let tiff = tiff::orientation_only(Some(6)).unwrap();
        assert_eq!(
            inspect(&with(&plain(), &[exif(&tiff)], &[])),
            Ok(Found::default())
        );
    }

    #[test]
    fn a_location_in_the_thumbnail_counts() {
        for big_endian in [true, false] {
            let check = |thumb: &[u8]| {
                let tiff = phone(big_endian, None, Some(thumb));
                inspect(&with(&plain(), &[exif(&tiff)], &[]))
                    .unwrap()
                    .location
            };
            let thumb = thumbnail(&phone(big_endian, Some(located(big_endian)), None));
            assert!(check(&thumb));
            // A thumbnail cut short is read as far as it goes, past fill bytes.
            assert!(check(&thumb[..thumb.len() - 2]));
            let mut filled = thumb.clone();
            filled.insert(2, 0xFF);
            assert!(check(&filled));
            // Markers without a length are passed over, as `parse` does.
            for standalone in [0x01, 0xD0, 0xD7] {
                let mut marked = thumb.clone();
                marked.splice(2..2, [0xFF, standalone]);
                assert!(check(&marked), "{standalone:#x}");
            }
            assert!(!check(&thumbnail(&phone(big_endian, None, None))));
            assert!(check(&thumbnail(b"not tiff")));
            // EXIF cut short in the thumbnail counts too, read or not.
            assert!(check(b"\xFF\xD8\xFF\xE1\x00\x20Exif\0\0broken"));
            let plain_thumb = thumbnail(&phone(big_endian, None, None));
            assert!(check(&plain_thumb[..16]));
            // EXIF in a thumbnail's own thumbnail is not read, and counts.
            let inner = thumbnail(&phone(big_endian, None, None));
            assert!(check(&thumbnail(&phone(big_endian, None, Some(&inner)))));
        }
    }

    #[test]
    fn xmp_naming_a_place_is_a_location_and_any_xmp_is_personal() {
        let place = xmp("<exif:GPSLatitude>41,12.34N</exif:GPSLatitude>");
        assert!(inspect(&with(&plain(), &[place], &[])).unwrap().location);
        let creator = xmp("<dc:creator>Someone</dc:creator>");
        assert_eq!(
            inspect(&with(&plain(), &[creator], &[])),
            Ok(Found {
                personal: true,
                ..Found::default()
            })
        );
        // Extended XMP is put back in order, wherever its chunks were cut.
        let chunks = [extended_xmp(4, "tude=\"41\""), extended_xmp(0, "lati")];
        assert!(inspect(&with(&plain(), &chunks, &[])).unwrap().location);
        let cut = segment(0xE1, &[XMP_EXTENDED, b"short GPSLongitude"]);
        assert!(inspect(&with(&plain(), &[cut], &[])).unwrap().location);
    }

    #[test]
    fn extended_xmp_is_put_back_together_by_offset() {
        let check = |chunks: &[(u32, &str)]| {
            let segments: Vec<_> = chunks
                .iter()
                .map(|&(offset, chunk)| extended_xmp(offset, chunk))
                .collect();
            inspect(&with(&plain(), &segments, &[])).unwrap().location
        };
        // A repeated chunk is read once.
        assert!(check(&[
            (0, "GPSLati"),
            (7, "tu"),
            (7, "tu"),
            (9, "de=\"41\"")
        ]));
        assert!(check(&[(0, "GPSLati"), (7, "tu"), (8, "ude=")]));
        // Chunks that give the same bytes different values may be read either way.
        assert!(check(&[(0, "GPSLati"), (0, "GPSLong")]));
        // Bytes on either side of a gap do not join, and other packets do not mix.
        assert!(!check(&[(0, "lati"), (10, "tude")]));
        let other = {
            let mut segment = extended_xmp(4, "tude");
            segment[4 + XMP_EXTENDED.len()] = b'B';
            segment
        };
        let segments = [extended_xmp(0, "lati"), other];
        assert!(!inspect(&with(&plain(), &segments, &[])).unwrap().location);
    }

    #[test]
    fn photoshop_resources_hold_a_location_only_in_an_exif_or_xmp_copy() {
        let iptc: &[u8] = b"\x1c\x02\x5a\x00\x05Paris";
        let with_location = phone(true, Some(located(true)), None);
        let without = phone(true, None, None);
        let check = |segment: Vec<u8>| inspect(&with(&plain(), &[segment], &[])).unwrap();
        let found = check(photoshop(&[(0x0404, iptc), (0x0422, &without)]));
        assert_eq!(
            found,
            Found {
                personal: true,
                ..Found::default()
            }
        );
        assert!(check(photoshop(&[(0x0404, iptc), (0x0422, &with_location)])).location);
        assert!(
            check(photoshop(&[(
                0x0424,
                b"<exif:GPSLongitude>2</exif:GPSLongitude>"
            )]))
            .location
        );
        assert!(check(photoshop(&[(0x0423, b"damaged")])).location);
        // Resources that cannot be read may hold anything; zeros after the last are padding.
        assert!(check(segment(0xED, &[PHOTOSHOP, b"8BIM\x04"])).location);
        let padded = b"8BIM\x04\x04\0\0\0\0\0\x01x\0\0\0\0";
        assert!(!check(segment(0xED, &[PHOTOSHOP, padded])).location);
    }

    #[test]
    fn comments_other_segments_and_extra_images_are_personal_without_a_location() {
        let segments = [
            segment(0xFE, &[b"a comment"]),
            segment(0xEC, &[b"Ducky"]),
            segment(0xE2, &[MPF, b"index"]),
            segment(0xED, &[b"not Photoshop"]),
            segment(0xE1, &[b"http://example.com/other\0"]),
        ];
        for segment in segments {
            let found = inspect(&with(&plain(), &[segment], &[])).unwrap();
            assert_eq!(
                found,
                Found {
                    personal: true,
                    ..Found::default()
                }
            );
        }
        let found = inspect(&with(&plain(), &[], &plain())).unwrap();
        assert!(found.personal && !found.location);
        // ICC profiles and Adobe segments only say how to show the image.
        let segments = [
            segment(0xE2, &[ICC, b"\x01\x01profile"]),
            segment(0xEE, &[b"Adobe\0d\0\0\0\0\x01"]),
        ];
        assert_eq!(
            inspect(&with(&plain(), &segments, &[])),
            Ok(Found::default())
        );
    }

    #[test]
    fn exif_in_other_segments_and_under_odd_headers_is_found() {
        let tiff = phone(true, Some(located(true)), None);
        let check = |segment: Vec<u8>| inspect(&with(&plain(), &[segment], &[])).unwrap().location;
        assert!(check(segment(0xE3, &[b"Meta", EXIF, &tiff])));
        assert!(check(segment(0xE1, &[b"Exif\0\xFF", &tiff])));
        assert!(check(segment(0xE0, &[b"JFXX\0\x10", &thumbnail(&tiff)])));
        assert!(check(segment(0xFE, &[b"taken at latitude 41.2"])));
        assert!(!check(segment(
            0xE3,
            &[b"Meta", EXIF, &phone(true, None, None)]
        )));
        // Headers in many segments share one budget.
        let many: Vec<_> = (0..=MAX_EMBEDDED_EXIF)
            .map(|_| segment(0xEC, &[EXIF]))
            .collect();
        assert!(inspect(&with(&plain(), &many, &[])).unwrap().location);
        let few = &many[..MAX_EMBEDDED_EXIF];
        assert!(!inspect(&with(&plain(), few, &[])).unwrap().location);
    }

    #[test]
    fn extra_images_after_the_end_are_searched_for_a_location() {
        let check = |trailing: &[u8]| inspect(&with(&plain(), &[], trailing)).unwrap().location;
        let tiff = phone(false, Some(located(false)), None);
        assert!(check(&with(&plain(), &[exif(&tiff)], &[])));
        assert!(check(&with(
            &plain(),
            &[xmp("<exif:GPSLatitude>1</exif:GPSLatitude>")],
            &[]
        )));
        // Chance EXIF headers that cannot be read are ignored, up to a limit.
        assert!(!check(&EXIF.repeat(MAX_EMBEDDED_EXIF)));
        assert!(check(&EXIF.repeat(MAX_EMBEDDED_EXIF + 1)));
        assert!(check(&EXIF.repeat(1_000_000)));
        // Offsets there may point past the 64 KiB an APP1 segment holds.
        let mut writer = tiff::tests::Writer::new(false);
        writer.raw(&vec![0; 0x10000 - 8]);
        let gps = writer.ifd(&located(false), 0);
        let pointer = writer.u32(gps);
        let ifd0 = writer.ifd(&[(0x8825, 4, 1, pointer)], 0);
        let far = writer.finish(ifd0);
        assert!(check(&[EXIF, &far[..]].concat()));
    }

    #[test]
    fn a_rich_jpeg_shows_everything() {
        let bytes = rich();
        let jpeg = parse(&bytes).unwrap();
        assert_contiguous(&bytes, &jpeg);
        let kinds: Vec<_> = jpeg.parts.iter().map(|part| part.kind).collect();
        for kind in [
            Kind::Exif,
            Kind::Xmp,
            Kind::Photoshop,
            Kind::Mpf,
            Kind::Other,
        ] {
            assert!(kinds.contains(&kind), "{kind:?}");
        }
        assert_eq!(
            kinds.iter().filter(|&&kind| kind == Kind::Display).count(),
            3
        );
        let found = inspect(&bytes).unwrap();
        assert!(found.location && found.personal);
        assert_eq!(found.camera.as_deref(), Some("Canon EOS R5"));
    }

    #[test]
    fn damaged_files_are_refused() {
        let bytes = rich();
        let end = parse(&bytes).unwrap().trailing.start;
        for len in 0..end {
            assert_eq!(inspect(&bytes[..len]), Err(Unreadable), "{len}");
        }
        for bad in [
            &b"not a jpeg"[..],
            b"\xFF\xD8\xFF\xE1\x00\x01\xFF\xD9",
            b"\xFF\xD8\xFF\xD8\xFF\xD9",
            b"\xFF\xD8\xFF\x00\xFF\xD9",
            b"\xFF\xD8\xFF\xE1\x00\x08Exif\xFF\xD9",
            b"\xFF\xD8\xFF\xDA\x00\x02\x01\x02\x03",
        ] {
            assert_eq!(inspect(bad), Err(Unreadable), "{bad:?}");
        }
    }

    proptest! {
        #[test]
        fn changed_bytes_never_panic(
            changes in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 0..8),
        ) {
            let mut bytes = rich();
            for (index, byte) in changes {
                let at = index.index(bytes.len());
                bytes[at] = byte;
            }
            if let Ok(jpeg) = parse(&bytes) {
                assert_contiguous(&bytes, &jpeg);
                let _ = found(&bytes, &jpeg);
            }
        }

        #[test]
        fn random_segments_never_panic(tail in prop::collection::vec(any::<u8>(), 0..512)) {
            let mut bytes = vec![0xFF, 0xD8];
            bytes.extend(tail);
            let _ = inspect(&bytes);
        }
    }
}
