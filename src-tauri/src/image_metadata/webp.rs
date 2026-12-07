//! Reads what a WebP's metadata says, and removes it ([`remove::remove`]).
//!
//! A WebP is a RIFF file: a header with its size, then chunks, each with a four-character
//! name, a size and data padded to an even length. [`parse`] splits a file into them and
//! sorts each into image data, which the tool never changes, and metadata. Every size is
//! checked against the file.

use std::ops::Range;

use super::jpeg::{self, MAX_EMBEDDED_EXIF};
use super::png::exif_data;
use super::{Found, Unreadable};

pub mod remove;

/// What a chunk holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The image and the chunks that frame it: VP8X, VP8, VP8L, ALPH, ANIM and ANMF.
    /// Removal changes only the flags of VP8X that say EXIF or XMP is there.
    Image,
    /// ICCP, the colour profile, which holds nothing personal.
    Display,
    /// EXIF.
    Exif,
    /// XMP.
    Xmp,
    /// Every other chunk.
    Other,
}

/// A chunk: `range` holds its name, size, data and any padding byte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Chunk {
    pub range: Range<usize>,
    pub name: [u8; 4],
    pub data: Range<usize>,
    pub kind: Kind,
    /// For an ANMF chunk, the chunks of its frame after the 16-byte frame header: the
    /// image (ALPH, VP8, VP8L) and any other chunks a writer put there. Empty for others.
    pub frame: Vec<Chunk>,
}

/// A WebP split into its RIFF header, chunks that follow each other to the end the
/// header gives, and what follows that end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Webp {
    pub chunks: Vec<Chunk>,
    pub trailing: Range<usize>,
}

/// The flag in VP8X that says the file holds EXIF.
pub(crate) const EXIF_FLAG: u8 = 0x08;
/// The flag in VP8X that says the file holds XMP.
pub(crate) const XMP_FLAG: u8 = 0x04;

/// The size of the header at the start of an ANMF chunk's data, before its frame's chunks.
pub(crate) const FRAME_HEADER: usize = 16;

/// Splits WebP `bytes` into chunks. Fails on anything else: a file without the RIFF and
/// WEBP header, whose first chunk is not VP8, VP8L or VP8X, with a chunk whose name is
/// not printable or that runs past the end the header gives or its frame, with an ANMF
/// chunk shorter than its frame header, or shorter than the end the header gives.
pub(crate) fn parse(bytes: &[u8]) -> Result<Webp, Unreadable> {
    let Some(
        &[
            b'R',
            b'I',
            b'F',
            b'F',
            s0,
            s1,
            s2,
            s3,
            b'W',
            b'E',
            b'B',
            b'P',
        ],
    ) = bytes.get(..12)
    else {
        return Err(Unreadable);
    };
    let end = usize::try_from(u32::from_le_bytes([s0, s1, s2, s3]))
        .ok()
        .and_then(|size| size.checked_add(8))
        .filter(|&end| end <= bytes.len())
        .ok_or(Unreadable)?;
    let mut chunks = split(bytes, 12..end, false)?;
    let Some(first) = chunks.first() else {
        return Err(Unreadable);
    };
    if !matches!(&first.name, b"VP8 " | b"VP8L" | b"VP8X") {
        return Err(Unreadable);
    }
    for chunk in &mut chunks {
        if &chunk.name == b"ANMF" {
            if chunk.data.len() < FRAME_HEADER {
                return Err(Unreadable);
            }
            chunk.frame = split(bytes, chunk.data.start + FRAME_HEADER..chunk.data.end, true)?;
        }
    }
    Ok(Webp {
        chunks,
        trailing: end..bytes.len(),
    })
}

/// Splits `within` of `bytes` into chunks that follow each other to its end. Data of odd
/// size is padded to even; the last chunk may leave the padding out.
fn split(bytes: &[u8], within: Range<usize>, frame: bool) -> Result<Vec<Chunk>, Unreadable> {
    let area = &bytes[..within.end];
    let mut chunks = Vec::new();
    let mut at = within.start;
    while at < within.end {
        let header = at.checked_add(8).ok_or(Unreadable)?;
        let Some(&[n0, n1, n2, n3, z0, z1, z2, z3]) = area.get(at..header) else {
            return Err(Unreadable);
        };
        let name = [n0, n1, n2, n3];
        if !name
            .iter()
            .all(|&byte| byte == b' ' || byte.is_ascii_graphic())
        {
            return Err(Unreadable);
        }
        let size = usize::try_from(u32::from_le_bytes([z0, z1, z2, z3])).map_err(|_| Unreadable)?;
        let data = header
            ..header
                .checked_add(size)
                .filter(|&data_end| data_end <= within.end)
                .ok_or(Unreadable)?;
        // `data.end` is at most the length of `bytes`, so adding one cannot overflow.
        let next = (data.end + size % 2).min(within.end);
        chunks.push(Chunk {
            range: at..next,
            name,
            data,
            kind: if frame {
                frame_kind(&name)
            } else {
                kind(&name)
            },
            frame: Vec::new(),
        });
        at = next;
    }
    Ok(chunks)
}

fn kind(name: &[u8; 4]) -> Kind {
    match name {
        b"VP8X" | b"VP8 " | b"VP8L" | b"ALPH" | b"ANIM" | b"ANMF" => Kind::Image,
        b"ICCP" => Kind::Display,
        b"EXIF" => Kind::Exif,
        b"XMP " => Kind::Xmp,
        _ => Kind::Other,
    }
}

/// The kind of a chunk within an animation frame, where only the image belongs.
fn frame_kind(name: &[u8; 4]) -> Kind {
    match name {
        b"ALPH" | b"VP8 " | b"VP8L" => Kind::Image,
        b"EXIF" => Kind::Exif,
        b"XMP " => Kind::Xmp,
        _ => Kind::Other,
    }
}

/// What the metadata of WebP `bytes` holds. EXIF that cannot be read counts as saying
/// where the photo was taken, since it may.
pub fn inspect(bytes: &[u8]) -> Result<Found, Unreadable> {
    let webp = parse(bytes)?;
    Ok(found(bytes, &webp))
}

/// What the metadata of `bytes`, split into `webp`, holds. Camera and date come from the
/// first EXIF that can be read. XMP, other chunks, those within animation frames, and
/// data after the end say where the photo was taken when they name a latitude or
/// longitude or hold EXIF that does, found by its header, with one budget of headers
/// across the file.
pub(crate) fn found(bytes: &[u8], webp: &Webp) -> Found {
    let mut reading = Reading {
        found: Found::default(),
        described: false,
        budget: MAX_EMBEDDED_EXIF,
    };
    for chunk in &webp.chunks {
        reading.add(bytes, chunk);
        for inner in &chunk.frame {
            reading.add(bytes, inner);
        }
    }
    if !webp.trailing.is_empty() {
        reading.other(&bytes[webp.trailing.clone()]);
    }
    reading.found
}

struct Reading {
    found: Found,
    described: bool,
    budget: usize,
}

impl Reading {
    fn add(&mut self, bytes: &[u8], chunk: &Chunk) {
        let data = &bytes[chunk.data.clone()];
        match chunk.kind {
            Kind::Image | Kind::Display => {}
            Kind::Exif => jpeg::add_exif(&mut self.found, &mut self.described, exif_data(data)),
            Kind::Xmp | Kind::Other => self.other(data),
        }
    }

    fn other(&mut self, data: &[u8]) {
        self.found.personal = true;
        self.found.location |= jpeg::embedded_location(data, &mut self.budget);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::image_metadata::jpeg::EXIF;
    use crate::image_metadata::jpeg::tests::thumbnail;
    use crate::image_metadata::tiff;
    use crate::image_metadata::tiff::tests::{located, phone};
    use image::codecs::webp::WebPEncoder;
    use image::{ExtendedColorType, ImageEncoder};
    use proptest::prelude::*;

    pub(crate) const PLACE: &str = "<exif:GPSLatitude>41,12.34N</exif:GPSLatitude>";
    pub(crate) const ICC_FLAG: u8 = 0x20;
    pub(crate) const ANIMATION_FLAG: u8 = 0x02;

    /// A small lossless WebP as an encoder writes it: one VP8L chunk, nothing personal.
    pub(crate) fn plain() -> Vec<u8> {
        let pixels: Vec<u8> = (0..16 * 8 * 3).map(|i| (i * 7 % 251) as u8).collect();
        let mut out = Vec::new();
        WebPEncoder::new_lossless(&mut out)
            .write_image(&pixels, 16, 8, ExtendedColorType::Rgb8)
            .unwrap();
        out
    }

    pub(crate) fn chunk(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = name.to_vec();
        out.extend(u32::try_from(data.len()).unwrap().to_le_bytes());
        out.extend(data);
        if data.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    /// `chunks` in a RIFF file with `trailing` after its end.
    pub(crate) fn riff(chunks: &[Vec<u8>], trailing: &[u8]) -> Vec<u8> {
        let body = chunks.concat();
        let mut out = b"RIFF".to_vec();
        out.extend(u32::try_from(body.len() + 4).unwrap().to_le_bytes());
        out.extend(b"WEBP");
        out.extend(body);
        out.extend(trailing);
        out
    }

    /// The extended form of the plain image: VP8X with `flags`, ICCP `before` it if any,
    /// the image, `after` it and then `trailing`.
    pub(crate) fn with(
        flags: u8,
        before: &[Vec<u8>],
        after: &[Vec<u8>],
        trailing: &[u8],
    ) -> Vec<u8> {
        // A 16 by 8 canvas, each size less one, in 24 bits.
        let header = chunk(b"VP8X", &[flags, 0, 0, 0, 15, 0, 0, 7, 0, 0]);
        let image = plain()[12..].to_vec();
        let chunks: Vec<Vec<u8>> = [header]
            .into_iter()
            .chain(before.iter().cloned())
            .chain([image])
            .chain(after.iter().cloned())
            .collect();
        riff(&chunks, trailing)
    }

    /// A WebP with every kind of metadata, a location in several, and data after its end.
    pub(crate) fn rich() -> Vec<u8> {
        let thumb = thumbnail(&phone(true, Some(located(true)), None));
        let exif = phone(false, Some(located(false)), Some(&thumb));
        with(
            ICC_FLAG | EXIF_FLAG | XMP_FLAG,
            &[chunk(b"ICCP", b"a colour profile")],
            &[
                chunk(b"EXIF", &exif),
                chunk(b"XMP ", PLACE.as_bytes()),
                chunk(b"ABCD", b"an unknown chunk"),
            ],
            b"after the end",
        )
    }

    /// The plain image as the one frame of an animation, with `extra` chunks in the frame
    /// after its image.
    pub(crate) fn animation(extra: &[Vec<u8>]) -> Vec<u8> {
        let header = chunk(b"VP8X", &[ANIMATION_FLAG, 0, 0, 0, 15, 0, 0, 7, 0, 0]);
        // A white background, looping forever.
        let anim = chunk(b"ANIM", &[255, 255, 255, 255, 0, 0]);
        // At 0, 0; 16 by 8, each less one; shown for 100 ms; no flags.
        let mut frame = vec![0, 0, 0, 0, 0, 0, 15, 0, 0, 7, 0, 0, 100, 0, 0, 0];
        frame.extend(&plain()[12..]);
        frame.extend(extra.concat());
        riff(&[header, anim, chunk(b"ANMF", &frame)], &[])
    }

    fn location(after: &[Vec<u8>]) -> bool {
        inspect(&with(EXIF_FLAG | XMP_FLAG, &[], after, &[]))
            .unwrap()
            .location
    }

    #[test]
    fn a_plain_webp_holds_nothing_and_its_chunks_cover_it() {
        for bytes in [plain(), with(0, &[], &[], &[])] {
            image::load_from_memory(&bytes).unwrap();
            let webp = parse(&bytes).unwrap();
            let mut at = 12;
            for chunk in &webp.chunks {
                assert_eq!(chunk.range.start, at);
                at = chunk.range.end;
            }
            assert_eq!(webp.trailing, at..bytes.len());
            assert!(webp.trailing.is_empty());
            assert!(webp.chunks.iter().all(|chunk| chunk.kind == Kind::Image));
            assert_eq!(inspect(&bytes), Ok(Found::default()));
        }
    }

    #[test]
    fn a_rich_webp_shows_everything_and_still_decodes() {
        let bytes = rich();
        assert_eq!(
            image::load_from_memory(&bytes).unwrap().to_rgb8(),
            image::load_from_memory(&plain()).unwrap().to_rgb8()
        );
        let kinds: Vec<_> = parse(&bytes)
            .unwrap()
            .chunks
            .iter()
            .map(|chunk| chunk.kind)
            .collect();
        for kind in [Kind::Display, Kind::Exif, Kind::Xmp, Kind::Other] {
            assert!(kinds.contains(&kind), "{kind:?}");
        }
        let found = inspect(&bytes).unwrap();
        assert!(found.location && found.personal);
        assert_eq!(found.camera.as_deref(), Some("Canon EOS R5"));
        assert_eq!(found.taken.as_deref(), Some("2024:05:01 12:30:00"));
    }

    #[test]
    fn exif_is_read_with_or_without_a_jpeg_header() {
        for big_endian in [true, false] {
            let gps = phone(big_endian, Some(located(big_endian)), None);
            assert!(location(&[chunk(b"EXIF", &gps)]));
            assert!(location(&[chunk(b"EXIF", &[EXIF, &gps[..]].concat())]));
            let inner = phone(big_endian, None, Some(&thumbnail(&gps)));
            assert!(location(&[chunk(b"EXIF", &inner)]));
            let camera = phone(big_endian, None, None);
            let found = inspect(&with(EXIF_FLAG, &[], &[chunk(b"EXIF", &camera)], &[])).unwrap();
            assert!(!found.location && found.personal);
            assert_eq!(found.camera.as_deref(), Some("Canon EOS R5"));
        }
        assert!(location(&[chunk(b"EXIF", b"not tiff")]));
        let upright = chunk(b"EXIF", &tiff::orientation_only(Some(6)).unwrap());
        assert_eq!(
            inspect(&with(EXIF_FLAG, &[], &[upright], &[])),
            Ok(Found::default())
        );
    }

    #[test]
    fn xmp_other_chunks_and_data_after_the_end_are_searched_for_a_location() {
        let gps = phone(false, Some(located(false)), None);
        assert!(location(&[chunk(b"XMP ", PLACE.as_bytes())]));
        assert!(location(&[chunk(b"ABCD", PLACE.as_bytes())]));
        assert!(location(&[chunk(b"ABCD", &[EXIF, &gps[..]].concat())]));
        for personal in [
            chunk(b"XMP ", b"<dc:creator>Someone</dc:creator>"),
            chunk(b"ABCD", b"an unknown chunk"),
        ] {
            let found = inspect(&with(XMP_FLAG, &[], &[personal], &[])).unwrap();
            assert!(!found.location && found.personal);
        }
        let far = [EXIF, &gps[..]].concat();
        assert!(inspect(&with(0, &[], &[], &far)).unwrap().location);
        let found = inspect(&with(0, &[], &[], b"other bytes")).unwrap();
        assert!(!found.location && found.personal);
        // The colour profile is not personal.
        let icc = with(ICC_FLAG, &[chunk(b"ICCP", b"a colour profile")], &[], &[]);
        assert_eq!(inspect(&icc), Ok(Found::default()));
    }

    #[test]
    fn chunks_within_animation_frames_are_read() {
        let bytes = animation(&[]);
        assert_eq!(
            image::load_from_memory(&bytes).unwrap().to_rgb8(),
            image::load_from_memory(&plain()).unwrap().to_rgb8()
        );
        let webp = parse(&bytes).unwrap();
        let frame = &webp.chunks[2].frame;
        assert_eq!(frame.len(), 1);
        assert_eq!((&frame[0].name, frame[0].kind), (b"VP8L", Kind::Image));
        assert_eq!(frame[0].range.end, webp.chunks[2].range.end);
        assert_eq!(inspect(&bytes), Ok(Found::default()));

        let gps = phone(true, Some(located(true)), None);
        for extra in [
            chunk(b"ABCD", PLACE.as_bytes()),
            chunk(b"ABCD", &[EXIF, &gps[..]].concat()),
            chunk(b"XMP ", PLACE.as_bytes()),
            chunk(b"EXIF", &gps),
            chunk(b"ICCP", PLACE.as_bytes()),
        ] {
            let found = inspect(&animation(&[extra])).unwrap();
            assert!(found.location && found.personal);
        }
        let camera = chunk(b"EXIF", &phone(false, None, None));
        let found = inspect(&animation(&[camera])).unwrap();
        assert!(!found.location && found.personal);
        assert_eq!(found.camera.as_deref(), Some("Canon EOS R5"));
        let found = inspect(&animation(&[chunk(b"ABCD", b"odd")])).unwrap();
        assert!(!found.location && found.personal);
    }

    #[test]
    fn damaged_animation_frames_are_refused() {
        let bytes = animation(&[chunk(b"ABCD", b"in the frame")]);
        let anmf = parse(&bytes).unwrap().chunks[2].clone();
        let resized = |size: usize| {
            let mut bad = bytes.clone();
            bad[anmf.range.start + 4..anmf.data.start]
                .copy_from_slice(&u32::try_from(size).unwrap().to_le_bytes());
            bad.truncate(anmf.data.start + size);
            let riff = u32::try_from(bad.len() - 8).unwrap();
            bad[4..8].copy_from_slice(&riff.to_le_bytes());
            bad
        };
        assert!(parse(&resized(anmf.data.len())).is_ok());
        for size in [0, FRAME_HEADER - 1, FRAME_HEADER + 4, anmf.data.len() - 1] {
            assert_eq!(inspect(&resized(size)), Err(Unreadable), "{size}");
        }
        let mut runs_past = bytes.clone();
        let last = anmf.frame.last().unwrap().range.start;
        runs_past[last + 4..last + 8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(inspect(&runs_past), Err(Unreadable));
    }

    #[test]
    fn a_last_chunk_may_leave_its_padding_out() {
        let mut bytes = with(XMP_FLAG, &[], &[chunk(b"XMP ", b"odd")], &[]);
        bytes.pop();
        let size = u32::try_from(bytes.len() - 8).unwrap();
        bytes[4..8].copy_from_slice(&size.to_le_bytes());
        let webp = parse(&bytes).unwrap();
        assert_eq!(webp.chunks.last().unwrap().range.end, bytes.len());
        assert!(webp.trailing.is_empty());
    }

    #[test]
    fn damaged_files_are_refused() {
        let bytes = rich();
        let end = parse(&bytes).unwrap().trailing.start;
        for len in 0..end {
            assert_eq!(inspect(&bytes[..len]), Err(Unreadable), "{len}");
        }
        let mut too_long = bytes.clone();
        too_long[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        let mut unprintable = bytes.clone();
        unprintable[12 + 18] = 0; // The name of the chunk after VP8X.
        let mut runs_past = bytes.clone();
        runs_past[12 + 4..12 + 8].copy_from_slice(&1000u32.to_le_bytes());
        let mut runs_far_past = bytes.clone();
        runs_far_past[12 + 4..12 + 8].copy_from_slice(&u32::MAX.to_le_bytes());
        for bad in [
            &b"not a webp"[..],
            &riff(&[chunk(b"EXIF", b"first")], &[]),
            &riff(&[], &[]),
            &too_long,
            &unprintable,
            &runs_past,
            &runs_far_past,
            b"RIFF\xff\xff\xff\xffWEBP",
        ] {
            assert_eq!(inspect(bad), Err(Unreadable));
        }
    }

    proptest! {
        #[test]
        fn changed_bytes_never_panic(
            changes in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 0..8),
            animated in any::<bool>(),
        ) {
            let mut bytes = if animated { animation(&[chunk(b"ABCD", PLACE.as_bytes())]) } else { rich() };
            for (index, byte) in changes {
                let at = index.index(bytes.len());
                bytes[at] = byte;
            }
            let _ = inspect(&bytes);
        }

        #[test]
        fn random_chunks_never_panic(tail in prop::collection::vec(any::<u8>(), 0..512)) {
            let mut bytes = b"RIFF\0\0\0\0WEBP".to_vec();
            bytes.extend(tail);
            let size = u32::try_from(bytes.len() - 8).unwrap();
            bytes[4..8].copy_from_slice(&size.to_le_bytes());
            let _ = inspect(&bytes);
        }
    }
}
