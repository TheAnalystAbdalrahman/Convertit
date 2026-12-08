//! Reads what a PNG's metadata says, and removes it ([`remove::remove`]).
//!
//! A PNG is a signature and a series of chunks, each with its length, type, data and CRC.
//! [`parse`] splits a file into them and sorts each into image data, which the tool never
//! changes, and metadata. Every length is checked against the file, and compressed text
//! is inflated only up to a budget, so the work stays in proportion to the file's size.

use std::borrow::Cow;
use std::io::Read;
use std::ops::Range;

use flate2::read::ZlibDecoder;

use super::jpeg::{self, EXIF, MAX_EMBEDDED_EXIF, THUMBNAILS_READ};
use super::{Found, Unreadable, mentions_location};

pub mod remove;

pub(crate) const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
/// The most bytes compressed text is inflated to, across a file. Text past it counts as
/// location, unread.
const MAX_INFLATED: usize = 16 << 20;
/// What the keyword of a text chunk holding an ImageMagick raw profile starts with.
const RAW_PROFILE: &[u8] = b"Raw profile type ";

/// What a chunk holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Critical chunks, transparency and animation: never changed.
    Image,
    /// Chunks that say how to show the image, such as its colour space, gamma, ICC
    /// profile, pixel size or background, and hold nothing personal.
    Display,
    /// eXIf.
    Exif,
    /// tEXt, zTXt and iTXt, which may hold XMP or a raw EXIF profile.
    Text,
    /// tIME and every other ancillary chunk.
    Other,
}

/// A chunk: `range` holds its length, type, data and CRC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Chunk {
    pub range: Range<usize>,
    pub name: [u8; 4],
    pub data: Range<usize>,
    pub kind: Kind,
}

/// A PNG split into its signature, chunks that follow each other up to the end of IEND,
/// and what follows that chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Png {
    pub chunks: Vec<Chunk>,
    pub trailing: Range<usize>,
}

/// Splits PNG `bytes` into chunks. Fails on anything else: a file without the signature
/// or not starting with IHDR, a chunk with an invalid type or length, or a file that
/// ends, or whose chunks run past its end, before IEND. CRCs are not checked.
pub(crate) fn parse(bytes: &[u8]) -> Result<Png, Unreadable> {
    if !bytes.starts_with(SIGNATURE) {
        return Err(Unreadable);
    }
    let mut chunks = Vec::new();
    let mut at = SIGNATURE.len();
    loop {
        let Some(&[l0, l1, l2, l3, n0, n1, n2, n3]) = bytes.get(at..at + 8) else {
            return Err(Unreadable);
        };
        let length = u32::from_be_bytes([l0, l1, l2, l3]);
        let name = [n0, n1, n2, n3];
        let first = chunks.is_empty();
        if length > 0x7FFF_FFFF
            || !name.iter().all(u8::is_ascii_alphabetic)
            || first != (&name == b"IHDR")
        {
            return Err(Unreadable);
        }
        let data = at + 8..at + 8 + length as usize;
        let end = data.end + 4;
        if end > bytes.len() {
            return Err(Unreadable);
        }
        chunks.push(Chunk {
            range: at..end,
            name,
            data,
            kind: kind(&name),
        });
        at = end;
        if &name == b"IEND" {
            return Ok(Png {
                chunks,
                trailing: at..bytes.len(),
            });
        }
    }
}

fn kind(name: &[u8; 4]) -> Kind {
    match name {
        b"eXIf" => Kind::Exif,
        b"tEXt" | b"zTXt" | b"iTXt" => Kind::Text,
        b"tRNS" | b"acTL" | b"fcTL" | b"fdAT" => Kind::Image,
        b"cHRM" | b"gAMA" | b"iCCP" | b"sRGB" | b"cICP" | b"mDCV" | b"cLLI" | b"cLLi" | b"sBIT"
        | b"bKGD" | b"hIST" | b"pHYs" | b"sPLT" => Kind::Display,
        // A critical chunk, which a decoder must understand, starts with a capital.
        _ if name[0].is_ascii_uppercase() => Kind::Image,
        _ => Kind::Other,
    }
}

/// What the metadata of PNG `bytes` holds. EXIF and text that cannot be read count as
/// saying where the photo was taken, since they may.
pub fn inspect(bytes: &[u8]) -> Result<Found, Unreadable> {
    let png = parse(bytes)?;
    Ok(found(bytes, &png))
}

/// What the metadata of `bytes`, split into `png`, holds. Camera and date come from the
/// first EXIF that can be read.
pub(crate) fn found(bytes: &[u8], png: &Png) -> Found {
    let mut found = Found::default();
    let mut described = false;
    let mut budget = Budget::default();
    for chunk in &png.chunks {
        match chunk.kind {
            Kind::Image | Kind::Display => {}
            Kind::Exif => jpeg::add_exif(
                &mut found,
                &mut described,
                exif_data(&bytes[chunk.data.clone()]),
            ),
            Kind::Text | Kind::Other => {
                found.personal = true;
                found.location |= says_where(bytes, chunk, &mut budget);
            }
        }
    }
    if !png.trailing.is_empty() {
        found.personal = true;
        found.location |=
            jpeg::embedded_location(&bytes[png.trailing.clone()], &mut budget.embedded);
    }
    found
}

/// The TIFF data of eXIf chunk `data`. The chunk holds it alone, but some writers put
/// the `Exif\0\0` header of a JPEG segment before it.
pub(crate) fn exif_data(data: &[u8]) -> &[u8] {
    data.strip_prefix(EXIF).unwrap_or(data)
}

/// How much more work reading the metadata of a file may do.
pub(crate) struct Budget {
    /// EXIF headers looked for in chunks not read as EXIF, as `jpeg::embedded_location`
    /// counts them.
    embedded: usize,
    /// Bytes compressed text may still be inflated to.
    inflated: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            embedded: MAX_EMBEDDED_EXIF,
            inflated: MAX_INFLATED,
        }
    }
}

/// Whether text or other `chunk` of `bytes` says, or may say, where the photo was taken:
/// in text naming a latitude or longitude, such as XMP, in EXIF a raw profile holds, or
/// in EXIF found by its header. Text that cannot be read or inflated counts.
pub(crate) fn says_where(bytes: &[u8], chunk: &Chunk, budget: &mut Budget) -> bool {
    let data = &bytes[chunk.data.clone()];
    if chunk.kind != Kind::Text {
        return jpeg::embedded_location(data, &mut budget.embedded);
    }
    let Some((keyword, text)) = text(&chunk.name, data, &mut budget.inflated) else {
        return true;
    };
    // The text itself, even under a raw profile's keyword, may say where.
    if mentions_location(keyword) || jpeg::embedded_location(&text, &mut budget.embedded) {
        return true;
    }
    let Some(profile) = keyword.strip_prefix(RAW_PROFILE) else {
        return false;
    };
    let decoded = raw_profile(&text);
    let tiff = decoded.strip_prefix(EXIF).unwrap_or(&decoded);
    let exif = [&b"exif"[..], b"APP1"]
        .iter()
        .any(|name| profile.eq_ignore_ascii_case(name));
    if exif && (tiff.starts_with(b"II*\0") || tiff.starts_with(b"MM\0*")) {
        jpeg::exif_or_damage_location(tiff, THUMBNAILS_READ)
    } else {
        jpeg::embedded_location(&decoded, &mut budget.embedded)
    }
}

/// The keyword and text of text chunk `name` with `data`, inflated when compressed. None
/// when it cannot be read, or inflating it would pass the `inflated` budget.
fn text<'a>(
    name: &[u8; 4],
    data: &'a [u8],
    inflated: &mut usize,
) -> Option<(&'a [u8], Cow<'a, [u8]>)> {
    let (keyword, rest) = split_nul(data)?;
    let text = match name {
        b"tEXt" => Cow::Borrowed(rest),
        // A compression method, which must be zlib's, 0, then the compressed text.
        b"zTXt" => match rest.split_first()? {
            (&0, compressed) => Cow::Owned(inflate(compressed, inflated)?),
            _ => return None,
        },
        // Whether it is compressed, the method, a language and a translated keyword. Only
        // zlib, method 0, is defined.
        _ => {
            let (&[compressed, method], rest) = rest.split_first_chunk()?;
            let (_, rest) = split_nul(rest)?;
            let (_, rest) = split_nul(rest)?;
            match (compressed, method) {
                (0, _) => Cow::Borrowed(rest),
                (1, 0) => Cow::Owned(inflate(rest, inflated)?),
                _ => return None,
            }
        }
    };
    Some((keyword, text))
}

/// `data` split at its first NUL, which neither part holds.
fn split_nul(data: &[u8]) -> Option<(&[u8], &[u8])> {
    let nul = data.iter().position(|&byte| byte == 0)?;
    Some((&data[..nul], &data[nul + 1..]))
}

/// Zlib `data` inflated, if it can be within `budget` bytes. Every byte inflated uses up
/// the budget, whether or not the data can be read whole, and passing it uses up all of
/// it, so that no number of chunks can inflate more.
fn inflate(data: &[u8], budget: &mut usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut decoder = ZlibDecoder::new(data);
    let read = decoder
        .by_ref()
        .take(*budget as u64 + 1)
        .read_to_end(&mut out);
    // What the decoder inflated, also when it failed before handing it over.
    let inflated =
        usize::try_from(decoder.total_out()).map_or(usize::MAX, |total| total.max(out.len()));
    let Some(left) = budget.checked_sub(inflated) else {
        *budget = 0;
        return None;
    };
    *budget = left;
    read.ok().map(|_| out)
}

/// The bytes of an ImageMagick raw profile `text`: after a line with its name and one with
/// its length, the bytes in hexadecimal, across lines.
fn raw_profile(text: &[u8]) -> Vec<u8> {
    let start = text
        .iter()
        .enumerate()
        .filter(|&(_, &byte)| byte == b'\n')
        .nth(2)
        .map_or(text.len(), |(at, _)| at + 1);
    let mut out = Vec::new();
    let mut high = None;
    for &byte in &text[start..] {
        if byte.is_ascii_whitespace() {
            continue;
        }
        let Some(digit) = char::from(byte).to_digit(16) else {
            break;
        };
        match high.take() {
            None => high = Some(digit),
            Some(high) => out.push((high * 16 + digit) as u8),
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::image_metadata::jpeg::tests::{plain as plain_jpeg, thumbnail};
    use crate::image_metadata::tiff;
    use crate::image_metadata::tiff::tests::{located, phone};
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use image::codecs::png::PngEncoder;
    use image::{ExtendedColorType, ImageEncoder};
    use proptest::prelude::*;
    use std::io::Write;

    const PLACE: &str = "<exif:GPSLatitude>41,12.34N</exif:GPSLatitude>";
    const XMP_KEYWORD: &[u8] = b"XML:com.adobe.xmp";

    /// A small PNG as an encoder writes it: the image, nothing personal.
    pub(crate) fn plain() -> Vec<u8> {
        let pixels: Vec<u8> = (0..16 * 8 * 3).map(|i| (i * 7 % 251) as u8).collect();
        let mut out = Vec::new();
        PngEncoder::new(&mut out)
            .write_image(&pixels, 16, 8, ExtendedColorType::Rgb8)
            .unwrap();
        out
    }

    pub(crate) fn chunk(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut crc = flate2::Crc::new();
        crc.update(name);
        crc.update(data);
        let mut out = u32::try_from(data.len()).unwrap().to_be_bytes().to_vec();
        out.extend(name);
        out.extend(data);
        out.extend(crc.sum().to_be_bytes());
        out
    }

    /// `base` with `chunks` right after IHDR and `trailing` after IEND.
    pub(crate) fn with(base: &[u8], chunks: &[Vec<u8>], trailing: &[u8]) -> Vec<u8> {
        let after_header = SIGNATURE.len() + 8 + 13 + 4;
        let mut out = base[..after_header].to_vec();
        for chunk in chunks {
            out.extend(chunk);
        }
        out.extend(&base[after_header..]);
        out.extend(trailing);
        out
    }

    pub(crate) fn compressed(data: &[u8]) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    pub(crate) fn text(keyword: &[u8], text: &[u8]) -> Vec<u8> {
        chunk(b"tEXt", &[keyword, b"\0", text].concat())
    }

    pub(crate) fn ztxt(keyword: &[u8], text: &[u8]) -> Vec<u8> {
        chunk(b"zTXt", &[keyword, b"\0\0", &compressed(text)].concat())
    }

    pub(crate) fn itxt(keyword: &[u8], text: &[u8], compress: bool) -> Vec<u8> {
        let text = if compress {
            compressed(text)
        } else {
            text.to_vec()
        };
        let flag = [u8::from(compress), 0];
        chunk(b"iTXt", &[keyword, b"\0", &flag, b"en\0\0", &text].concat())
    }

    /// `data` as ImageMagick writes a raw profile named `name`.
    pub(crate) fn raw_profile(name: &str, data: &[u8]) -> Vec<u8> {
        let hex: String = data.iter().map(|byte| format!("{byte:02x}")).collect();
        let lines: Vec<&str> = hex
            .as_bytes()
            .chunks(72)
            .map(|line| std::str::from_utf8(line).unwrap())
            .collect();
        format!("\n{name}\n{:8}\n{}\n", data.len(), lines.join("\n")).into_bytes()
    }

    /// A PNG with every kind of metadata, a location in several, and data after its end.
    pub(crate) fn rich() -> Vec<u8> {
        let thumb = thumbnail(&phone(true, Some(located(true)), None));
        let exif = phone(false, Some(located(false)), Some(&thumb));
        let chunks = [
            chunk(b"gAMA", &45455u32.to_be_bytes()),
            chunk(b"eXIf", &exif),
            itxt(XMP_KEYWORD, PLACE.as_bytes(), true),
            text(b"Comment", b"a comment"),
            ztxt(b"Raw profile type iptc", &raw_profile("iptc", b"Paris")),
            chunk(b"tIME", &[0x07, 0xE8, 5, 1, 12, 30, 0]),
            chunk(b"caBX", b"content credentials"),
        ];
        with(&plain(), &chunks, b"after the end")
    }

    fn location(chunks: &[Vec<u8>]) -> bool {
        inspect(&with(&plain(), chunks, &[])).unwrap().location
    }

    #[test]
    fn a_plain_png_holds_nothing_and_its_chunks_cover_it() {
        let bytes = plain();
        let png = parse(&bytes).unwrap();
        let mut at = SIGNATURE.len();
        for chunk in &png.chunks {
            assert_eq!(chunk.range.start, at);
            at = chunk.range.end;
        }
        assert_eq!(png.trailing, at..bytes.len());
        assert!(png.trailing.is_empty());
        assert!(png.chunks.iter().all(|chunk| chunk.kind == Kind::Image));
        assert_eq!(inspect(&bytes), Ok(Found::default()));
    }

    #[test]
    fn a_rich_png_shows_everything_and_still_decodes() {
        let bytes = rich();
        image::load_from_memory(&bytes).unwrap();
        let png = parse(&bytes).unwrap();
        let kinds: Vec<_> = png.chunks.iter().map(|chunk| chunk.kind).collect();
        for kind in [Kind::Display, Kind::Exif, Kind::Text, Kind::Other] {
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
            assert!(location(&[chunk(b"eXIf", &gps)]));
            assert!(location(&[chunk(b"eXIf", &[EXIF, &gps[..]].concat())]));
            let thumb = thumbnail(&gps);
            let inner = phone(big_endian, None, Some(&thumb));
            assert!(location(&[chunk(b"eXIf", &inner)]));
            let camera = phone(big_endian, None, None);
            let found = inspect(&with(&plain(), &[chunk(b"eXIf", &camera)], &[])).unwrap();
            assert!(!found.location && found.personal);
            assert_eq!(found.camera.as_deref(), Some("Canon EOS R5"));
        }
        assert!(location(&[chunk(b"eXIf", b"not tiff")]));
        let upright = tiff::orientation_only(Some(6)).unwrap();
        let found = inspect(&with(&plain(), &[chunk(b"eXIf", &upright)], &[])).unwrap();
        assert_eq!(found, Found::default());
    }

    #[test]
    fn text_naming_a_place_is_a_location_in_every_text_chunk() {
        for place in [
            text(b"Comment", PLACE.as_bytes()),
            ztxt(b"Comment", PLACE.as_bytes()),
            itxt(XMP_KEYWORD, PLACE.as_bytes(), false),
            itxt(XMP_KEYWORD, PLACE.as_bytes(), true),
            text(b"GPSLatitude", b"41.2"),
            ztxt(b"GPSLongitude", b"2.1"),
        ] {
            assert!(location(std::slice::from_ref(&place)), "{place:?}");
        }
        let creator = "<dc:creator>Someone</dc:creator>".as_bytes();
        for plain_text in [
            text(b"Comment", creator),
            ztxt(b"Comment", creator),
            itxt(XMP_KEYWORD, creator, true),
        ] {
            let found = inspect(&with(&plain(), &[plain_text], &[])).unwrap();
            assert!(!found.location && found.personal);
        }
    }

    #[test]
    fn text_that_cannot_be_read_counts_as_a_location() {
        for broken in [
            chunk(b"tEXt", b"no keyword end"),
            chunk(b"zTXt", b"Comment\0\0not zlib"),
            chunk(b"zTXt", b"Comment\0"),
            chunk(b"iTXt", b"Comment\0\x01\0en\0\0not zlib"),
            chunk(b"iTXt", b"Comment\0\0\0no language end"),
            // Compression other than zlib, method 0, is not defined.
            chunk(
                b"zTXt",
                &[&b"Comment\0\x01"[..], &compressed(b"a comment")].concat(),
            ),
            chunk(
                b"iTXt",
                &[&b"Comment\0\x02\0en\0\0"[..], &compressed(b"a comment")].concat(),
            ),
            chunk(
                b"iTXt",
                &[&b"Comment\0\x01\x01en\0\0"[..], &compressed(b"a comment")].concat(),
            ),
        ] {
            assert!(location(std::slice::from_ref(&broken)), "{broken:?}");
        }
        // The same chunks with zlib are read.
        for readable in [
            chunk(
                b"zTXt",
                &[&b"Comment\0\0"[..], &compressed(b"a comment")].concat(),
            ),
            chunk(
                b"iTXt",
                &[&b"Comment\0\x01\0en\0\0"[..], &compressed(b"a comment")].concat(),
            ),
        ] {
            assert!(!location(std::slice::from_ref(&readable)), "{readable:?}");
        }
    }

    #[test]
    fn compressed_text_is_inflated_only_up_to_a_budget() {
        // The budget is used up across chunks, and one byte past it counts, unread.
        let data = compressed(&[0; 10]);
        let mut budget = 20;
        assert_eq!(inflate(&data, &mut budget), Some(vec![0; 10]));
        assert_eq!(inflate(&data, &mut budget), Some(vec![0; 10]));
        assert_eq!(budget, 0);
        let mut budget = 19;
        assert!(inflate(&data, &mut budget).is_some());
        assert_eq!(inflate(&data, &mut budget), None);
        assert_eq!(budget, 0);
        // Bytes inflated from data that cannot be read whole use it up too.
        let mut broken = compressed(&[0; 10]);
        let last = broken.len() - 1;
        broken[last] ^= 0xFF; // The checksum.
        let mut budget = 20;
        assert_eq!(inflate(&broken, &mut budget), None);
        assert_eq!(budget, 10);
        // In a file, text past the budget counts as a location.
        let zeros = vec![0; MAX_INFLATED];
        assert!(location(&[
            ztxt(b"Comment", b"a comment"),
            ztxt(b"Comment", &zeros)
        ]));
    }

    #[test]
    fn raw_profiles_are_decoded_and_their_exif_read() {
        let gps = phone(false, Some(located(false)), None);
        let camera = phone(false, None, None);
        for (name, data, located) in [
            ("exif", [EXIF, &gps[..]].concat(), true),
            ("exif", gps.clone(), true),
            ("APP1", [EXIF, &gps[..]].concat(), true),
            ("exif", [EXIF, &camera[..]].concat(), false),
            ("xmp", PLACE.as_bytes().to_vec(), true),
            ("iptc", b"Paris".to_vec(), false),
            ("exif", [EXIF, b"MM\0*broken"].concat(), true),
        ] {
            let keyword = [RAW_PROFILE, name.as_bytes()].concat();
            let profile = raw_profile(name, &data);
            assert_eq!(super::raw_profile(&profile), data);
            assert_eq!(location(&[ztxt(&keyword, &profile)]), located, "{name}");
            assert_eq!(location(&[text(&keyword, &profile)]), located, "{name}");
        }
        // Text that is not hexadecimal under a raw profile's keyword is still read.
        for name in ["xmp", "exif"] {
            let keyword = [RAW_PROFILE, name.as_bytes()].concat();
            assert!(location(&[text(&keyword, PLACE.as_bytes())]), "{name}");
            // So is EXIF in it that the hexadecimal stops before.
            let payload = [&b"\nxmp\n0\n!"[..], EXIF, &gps[..]].concat();
            assert!(location(&[text(&keyword, &payload)]), "{name}");
            assert!(location(&[ztxt(&keyword, &payload)]), "{name}");
        }
    }

    #[test]
    fn other_chunks_and_data_after_the_end_are_searched_for_a_location() {
        let gps = phone(false, Some(located(false)), None);
        assert!(location(&[chunk(b"caBX", PLACE.as_bytes())]));
        assert!(location(&[chunk(b"zzZz", &[EXIF, &gps[..]].concat())]));
        let time = chunk(b"tIME", &[0x07, 0xE8, 5, 1, 12, 30, 0]);
        let found = inspect(&with(&plain(), &[time], &[])).unwrap();
        assert!(!found.location && found.personal);
        let far = with(
            &plain_jpeg(),
            &[crate::image_metadata::jpeg::tests::exif(&gps)],
            &[],
        );
        assert!(inspect(&with(&plain(), &[], &far)).unwrap().location);
        let found = inspect(&with(&plain(), &[], b"other bytes")).unwrap();
        assert!(!found.location && found.personal);
    }

    #[test]
    fn display_chunks_are_kept_apart_from_personal_data() {
        let profile = [&b"sRGB IEC61966-2.1\0\0"[..], &compressed(b"profile")].concat();
        let chunks = [
            chunk(b"iCCP", &profile),
            chunk(b"pHYs", &[0, 0, 11, 19, 0, 0, 11, 19, 1]),
            chunk(b"cHRM", &[0; 32]),
        ];
        let bytes = with(&plain(), &chunks, &[]);
        let png = parse(&bytes).unwrap();
        assert_eq!(
            png.chunks
                .iter()
                .filter(|chunk| chunk.kind == Kind::Display)
                .count(),
            3
        );
        assert_eq!(inspect(&bytes), Ok(Found::default()));
    }

    #[test]
    fn damaged_files_are_refused() {
        let bytes = rich();
        let end = parse(&bytes).unwrap().trailing.start;
        for len in 0..end {
            assert_eq!(inspect(&bytes[..len]), Err(Unreadable), "{len}");
        }
        let header = SIGNATURE.len() + 8 + 13 + 4;
        let mut no_header = SIGNATURE.to_vec();
        no_header.extend(&bytes[header..]);
        let mut bad_name = bytes.clone();
        bad_name[header + 4] = b'1';
        let mut huge = bytes.clone();
        huge[header..header + 4].copy_from_slice(&0x8000_0000u32.to_be_bytes());
        for bad in [&b"not a png"[..], &no_header, &bad_name, &huge] {
            assert_eq!(inspect(bad), Err(Unreadable));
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
            let _ = inspect(&bytes);
        }

        #[test]
        fn random_chunks_never_panic(tail in prop::collection::vec(any::<u8>(), 0..512)) {
            let mut bytes = plain()[..SIGNATURE.len() + 8 + 13 + 4].to_vec();
            bytes.extend(tail);
            let _ = inspect(&bytes);
        }
    }
}
