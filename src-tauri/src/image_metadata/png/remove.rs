//! Removes metadata from a PNG, keeping its image data byte for byte.

use super::{Budget, Kind, Png, SIGNATURE, exif_data, found, parse, says_where};
use crate::image_metadata::jpeg::embedded_location;
use crate::image_metadata::jpeg::remove::{Action, exif_without_location, orientation_exif};
use crate::image_metadata::{Mode, Unreadable};

/// PNG `bytes` without what `mode` removes, or None when there is nothing to remove.
///
/// The image data, and the chunks that say how to show it, are kept byte for byte.
/// "Location only" clears GPS data from EXIF and from the EXIF of its thumbnail, as for
/// JPEG, so that the camera, the date and the rest stay; EXIF it cannot clear is replaced
/// by EXIF holding only its orientation, or dropped when it cannot be read. Text and
/// other chunks that say, or may say, where the photo was taken are dropped whole, and so
/// is such data after the end. "All personal data" keeps only the image, the chunks that
/// say how to show it, and EXIF holding the orientation.
///
/// The result is read again before it is returned, and fails as Unreadable unless its
/// image and display chunks are unchanged and nothing `mode` removes is left.
pub fn remove(bytes: &[u8], mode: Mode) -> Result<Option<Vec<u8>>, Unreadable> {
    let png = parse(bytes)?;
    let before = found(bytes, &png);
    let (actions, trailing) = match mode {
        Mode::Location if before.location => without_location(bytes, &png),
        Mode::All if before.personal => (without_personal(bytes, &png), false),
        Mode::Location | Mode::All => return Ok(None),
    };
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(SIGNATURE);
    for (chunk, action) in png.chunks.iter().zip(&actions) {
        match action {
            Action::Keep => out.extend_from_slice(&bytes[chunk.range.clone()]),
            Action::Drop => {}
            Action::Exif(data) => write_chunk(&mut out, b"eXIf", data)?,
        }
    }
    if trailing {
        out.extend_from_slice(&bytes[png.trailing.clone()]);
    }
    let after = parse(&out)?;
    let left = found(&out, &after);
    let clean = match mode {
        Mode::Location => !left.location,
        Mode::All => !left.personal,
    };
    if !clean || !shown(bytes, &png).eq(shown(&out, &after)) {
        return Err(Unreadable);
    }
    Ok(Some(out))
}

/// Appends a chunk named `name` holding `data`, with its length and CRC, to `out`.
fn write_chunk(out: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) -> Result<(), Unreadable> {
    let length = u32::try_from(data.len())
        .ok()
        .filter(|&length| length <= 0x7FFF_FFFF)
        .ok_or(Unreadable)?;
    let mut crc = flate2::Crc::new();
    crc.update(name);
    crc.update(data);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(name);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc.sum().to_be_bytes());
    Ok(())
}

/// The chunks of PNG `bytes`, split into `png`, that removal never changes: the image
/// data and the chunks that say how to show it.
fn shown<'a>(bytes: &'a [u8], png: &'a Png) -> impl Iterator<Item = &'a [u8]> + 'a {
    png.chunks
        .iter()
        .filter(|chunk| matches!(chunk.kind, Kind::Image | Kind::Display))
        .map(|chunk| &bytes[chunk.range.clone()])
}

/// What "Location only" does with each chunk of PNG `bytes`, split into `png`, and
/// whether the data after the end stays. It reads the chunks as `found` does, with the
/// same budget, so that it drops what `found` counts.
fn without_location(bytes: &[u8], png: &Png) -> (Vec<Action>, bool) {
    let mut budget = Budget::default();
    let actions = png
        .chunks
        .iter()
        .map(|chunk| match chunk.kind {
            Kind::Image | Kind::Display => Action::Keep,
            Kind::Exif => exif_without_location(exif_data(&bytes[chunk.data.clone()])),
            Kind::Text | Kind::Other if says_where(bytes, chunk, &mut budget) => Action::Drop,
            Kind::Text | Kind::Other => Action::Keep,
        })
        .collect();
    let trailing = !embedded_location(&bytes[png.trailing.clone()], &mut budget.embedded);
    (actions, trailing)
}

/// What "All personal data" does with each chunk of PNG `bytes`, split into `png`: keeps
/// the image and the chunks that say how to show it, and puts EXIF holding only the
/// orientation of the first EXIF that can be read in place of the first eXIf chunk.
fn without_personal(bytes: &[u8], png: &Png) -> Vec<Action> {
    let mut kept = orientation_exif(
        png.chunks
            .iter()
            .filter(|chunk| chunk.kind == Kind::Exif)
            .map(|chunk| exif_data(&bytes[chunk.data.clone()])),
    );
    png.chunks
        .iter()
        .map(|chunk| match chunk.kind {
            Kind::Image | Kind::Display => Action::Keep,
            Kind::Exif => kept.take().map_or(Action::Drop, Action::Exif),
            Kind::Text | Kind::Other => Action::Drop,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_metadata::Found;
    use crate::image_metadata::jpeg::EXIF;
    use crate::image_metadata::jpeg::tests::thumbnail;
    use crate::image_metadata::png::inspect;
    use crate::image_metadata::png::tests::{chunk, itxt, plain, rich, text, with, ztxt};
    use crate::image_metadata::tiff;
    use crate::image_metadata::tiff::tests::{Writer, located, phone};
    use proptest::prelude::*;

    const PLACE: &str = "<exif:GPSLatitude>41,12.34N</exif:GPSLatitude>";

    fn removed(bytes: &[u8], mode: Mode) -> Vec<u8> {
        remove(bytes, mode).unwrap().expect("something is removed")
    }

    /// The GPS tags an independent EXIF reader finds in the eXIf chunks of PNG `bytes`.
    fn gps_tags(bytes: &[u8]) -> usize {
        chunks(bytes)
            .1
            .iter()
            .map(|data| {
                let read = exif::Reader::new()
                    .read_raw(exif_data(data).to_vec())
                    .expect("an independent reader reads the EXIF");
                read.fields()
                    .filter(|field| field.tag.context() == exif::Context::Gps)
                    .count()
            })
            .sum()
    }

    fn pixels(bytes: &[u8]) -> Vec<u8> {
        image::load_from_memory(bytes)
            .unwrap()
            .to_rgba8()
            .into_raw()
    }

    /// The names of the chunks of PNG `bytes`, and the data of its eXIf chunks.
    fn chunks(bytes: &[u8]) -> (Vec<[u8; 4]>, Vec<Vec<u8>>) {
        let png = parse(bytes).unwrap();
        let names = png.chunks.iter().map(|chunk| chunk.name).collect();
        let exif = png
            .chunks
            .iter()
            .filter(|chunk| chunk.kind == Kind::Exif)
            .map(|chunk| bytes[chunk.data.clone()].to_vec())
            .collect();
        (names, exif)
    }

    #[test]
    fn location_only_clears_gps_and_keeps_the_rest() {
        for big_endian in [true, false] {
            let thumb = thumbnail(&phone(big_endian, Some(located(big_endian)), None));
            let gps = phone(big_endian, Some(located(big_endian)), Some(&thumb));
            // With and without the header some writers put before it.
            for exif in [gps.clone(), [EXIF, &gps[..]].concat()] {
                let comment = text(b"Comment", b"a comment");
                let time = chunk(b"tIME", &[0x07, 0xE8, 5, 1, 12, 30, 0]);
                let bytes = with(
                    &plain(),
                    &[
                        chunk(b"eXIf", &exif),
                        itxt(b"XML:com.adobe.xmp", PLACE.as_bytes(), true),
                        comment.clone(),
                        time.clone(),
                    ],
                    b"after the end",
                );
                assert!(gps_tags(&bytes) > 0);
                let out = removed(&bytes, Mode::Location);
                assert_eq!(gps_tags(&out), 0);
                let found = inspect(&out).unwrap();
                assert!(!found.location && found.personal);
                assert_eq!(found.camera.as_deref(), Some("Canon EOS R5"));
                assert_eq!(found.taken.as_deref(), Some("2024:05:01 12:30:00"));
                let (names, exif) = chunks(&out);
                assert!(!names.contains(b"iTXt"));
                let facts = tiff::read(&exif[0]).unwrap();
                assert_eq!(facts.orientation, Some(6));
                assert!(facts.thumbnail.is_some());
                for kept in [&comment[..], &time, b"after the end"] {
                    assert!(out.windows(kept.len()).any(|window| window == kept));
                }
                assert_eq!(pixels(&out), pixels(&bytes));
                assert_eq!(remove(&out, Mode::Location), Ok(None));
            }
        }
    }

    #[test]
    fn exif_that_cannot_be_cleared_keeps_its_orientation_or_goes() {
        // Two GPS pointers: clearing one could hide the other.
        let mut writer = Writer::new(false);
        let gps = writer.ifd(&located(false), 0);
        let (pointer, upright) = (writer.u32(gps), writer.u16(6));
        let ifd0 = writer.ifd(
            &[
                (0x0112, 3, 1, upright),
                (0x8825, 4, 1, pointer.clone()),
                (0x8825, 4, 1, pointer),
            ],
            0,
        );
        let twice = chunk(b"eXIf", &writer.finish(ifd0));
        let out = removed(&with(&plain(), &[twice], &[]), Mode::Location);
        assert_eq!(chunks(&out).1, [tiff::orientation_only(Some(6)).unwrap()]);
        assert_eq!(inspect(&out), Ok(Found::default()));
        let broken = chunk(b"eXIf", b"not tiff");
        assert_eq!(
            removed(&with(&plain(), &[broken], &[]), Mode::Location),
            plain()
        );
    }

    #[test]
    fn location_only_drops_each_other_chunk_naming_a_place() {
        let gps = phone(false, Some(located(false)), None);
        let raw =
            crate::image_metadata::png::tests::raw_profile("exif", &[EXIF, &gps[..]].concat());
        let comment = text(b"Comment", b"a comment");
        let creator = ztxt(b"Comment", b"<dc:creator>Someone</dc:creator>");
        let chunks = [
            text(b"Comment", PLACE.as_bytes()),
            comment.clone(),
            ztxt(b"XML:com.adobe.xmp", PLACE.as_bytes()),
            creator.clone(),
            ztxt(b"Raw profile type exif", &raw),
            chunk(b"zTXt", b"Comment\0\0not zlib"),
            chunk(b"caBX", PLACE.as_bytes()),
            chunk(b"zzZz", &[EXIF, &gps[..]].concat()),
        ];
        let extra = b"other bytes after the end";
        let out = removed(&with(&plain(), &chunks, extra), Mode::Location);
        assert_eq!(out, with(&plain(), &[comment, creator], extra));
        // Data after the end that says where goes too.
        let far = [EXIF, &gps[..]].concat();
        assert_eq!(removed(&with(&plain(), &[], &far), Mode::Location), plain());
    }

    #[test]
    fn all_personal_data_leaves_the_image_how_to_show_it_and_its_orientation() {
        let bytes = rich();
        let out = removed(&bytes, Mode::All);
        let png = parse(&out).unwrap();
        assert!(png.trailing.is_empty());
        assert!(
            png.chunks
                .iter()
                .all(|chunk| matches!(chunk.kind, Kind::Image | Kind::Display | Kind::Exif))
        );
        assert_eq!(chunks(&out).1, [tiff::orientation_only(Some(6)).unwrap()]);
        assert_eq!(inspect(&out), Ok(Found::default()));
        assert!(shown(&out, &png).eq(shown(&bytes, &parse(&bytes).unwrap())));
        assert_eq!(pixels(&out), pixels(&bytes));
        assert_eq!(remove(&out, Mode::All), Ok(None));
        // An image shown as stored needs no EXIF at all.
        let mut writer = Writer::new(true);
        let upright = writer.u16(1);
        let ifd0 = writer.ifd(
            &[(0x0112, 3, 1, upright), (0x010F, 2, 2, b"A\0".to_vec())],
            0,
        );
        let stored = chunk(b"eXIf", &writer.finish(ifd0));
        assert_eq!(removed(&with(&plain(), &[stored], &[]), Mode::All), plain());
    }

    #[test]
    fn nothing_to_remove_writes_nothing() {
        for mode in [Mode::Location, Mode::All] {
            assert_eq!(remove(&plain(), mode), Ok(None));
        }
        let camera = with(&plain(), &[chunk(b"eXIf", &phone(false, None, None))], &[]);
        assert_eq!(remove(&camera, Mode::Location), Ok(None));
        assert!(remove(&camera, Mode::All).unwrap().is_some());
        let upright = chunk(b"eXIf", &tiff::orientation_only(Some(6)).unwrap());
        assert_eq!(
            remove(&with(&plain(), &[upright], &[]), Mode::All),
            Ok(None)
        );
        let shown = chunk(b"gAMA", &45455u32.to_be_bytes());
        assert_eq!(remove(&with(&plain(), &[shown], &[]), Mode::All), Ok(None));
        assert_eq!(remove(b"not a png", Mode::All), Err(Unreadable));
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
            for mode in [Mode::Location, Mode::All] {
                let _ = remove(&bytes, mode);
            }
        }
    }
}
