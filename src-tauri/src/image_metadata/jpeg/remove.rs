//! Removes metadata from a JPEG, keeping its image data byte for byte.

use super::{
    EXIF, Jpeg, Kind, MAX_EMBEDDED_EXIF, PHOTOSHOP, THUMBNAILS_READ, XMP, XMP_EXTENDED,
    embedded_location, exif_location, exif_or_damage_location, found, header_exif, parse,
    photoshop_location, xmp_location,
};
use crate::image_metadata::{Mode, Unreadable, mentions_location, tiff};

/// What becomes of a part of the JPEG.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    Keep,
    Drop,
    /// Replaced by EXIF holding this TIFF data.
    Exif(Vec<u8>),
}

/// JPEG `bytes` without what `mode` removes, or None when there is nothing to remove.
///
/// The image data, and the segments that say how to show it, are kept byte for byte.
/// "Location only" clears GPS data in place from EXIF and from the EXIF of its thumbnail,
/// so that the camera, the date and the rest stay; EXIF it cannot clear so is replaced by
/// EXIF holding only its orientation, or dropped when it cannot be read. Other parts that
/// say, or may say, where the photo was taken are dropped whole. "All personal data"
/// keeps only the image, the segments that say how to show it, and EXIF holding the
/// orientation.
///
/// The result is read again before it is returned, and fails as Unreadable unless its
/// image data is unchanged and nothing `mode` removes is left.
pub fn remove(bytes: &[u8], mode: Mode) -> Result<Option<Vec<u8>>, Unreadable> {
    let jpeg = parse(bytes)?;
    let before = found(bytes, &jpeg);
    let (mut actions, mut trailing) = match mode {
        Mode::Location if before.location => without_location(bytes, &jpeg),
        Mode::All if before.personal => (without_personal(bytes, &jpeg), false),
        Mode::Location | Mode::All => return Ok(None),
    };
    keep_extra_images_whole(&jpeg, &mut actions, &mut trailing);
    let mut out = Vec::with_capacity(bytes.len());
    for (part, action) in jpeg.parts.iter().zip(&actions) {
        match action {
            Action::Keep => out.extend_from_slice(&bytes[part.range.clone()]),
            Action::Drop => {}
            Action::Exif(data) => {
                let length = u16::try_from(2 + EXIF.len() + data.len()).map_err(|_| Unreadable)?;
                out.extend_from_slice(&[0xFF, 0xE1]);
                out.extend_from_slice(&length.to_be_bytes());
                out.extend_from_slice(EXIF);
                out.extend_from_slice(data);
            }
        }
    }
    if trailing {
        out.extend_from_slice(&bytes[jpeg.trailing.clone()]);
    }
    let after = parse(&out)?;
    let left = found(&out, &after);
    let clean = match mode {
        Mode::Location => !left.location,
        Mode::All => !left.personal,
    };
    if !clean || !shown(bytes, &jpeg).eq(shown(&out, &after)) {
        return Err(Unreadable);
    }
    Ok(Some(out))
}

/// The parts of JPEG `bytes`, split into `jpeg`, that removal never changes: the image
/// data and the segments that say how to show it.
fn shown<'a>(bytes: &'a [u8], jpeg: &'a Jpeg) -> impl Iterator<Item = &'a [u8]> + 'a {
    jpeg.parts
        .iter()
        .filter(|part| matches!(part.kind, Kind::Image | Kind::Display))
        .map(|part| &bytes[part.range.clone()])
}

/// What "Location only" does with each part of JPEG `bytes`, split into `jpeg`, and
/// whether the data after the end stays.
fn without_location(bytes: &[u8], jpeg: &Jpeg) -> (Vec<Action>, bool) {
    // Extended XMP is read across its chunks, so they go together.
    let extended: Vec<&[u8]> = jpeg
        .parts
        .iter()
        .filter(|part| part.kind == Kind::Xmp)
        .map(|part| &bytes[part.body.clone()])
        .filter(|body| body.starts_with(XMP_EXTENDED))
        .collect();
    let extended_located = xmp_location(&extended);
    let mut budget = MAX_EMBEDDED_EXIF;
    let actions = jpeg
        .parts
        .iter()
        .map(|part| {
            let body = &bytes[part.body.clone()];
            let located = match part.kind {
                Kind::Image | Kind::Display => false,
                Kind::Exif => return exif_without_location(&body[EXIF.len()..]),
                Kind::Xmp => body
                    .strip_prefix(XMP)
                    .map_or(extended_located, mentions_location),
                Kind::Photoshop => photoshop_location(&body[PHOTOSHOP.len()..]),
                Kind::Mpf | Kind::Other => embedded_location(body, &mut budget),
            };
            if located { Action::Drop } else { Action::Keep }
        })
        .collect();
    let trailing = !embedded_location(&bytes[jpeg.trailing.clone()], &mut budget);
    (actions, trailing)
}

/// What "Location only" does with EXIF `data`: keeps it when it says nothing of a place,
/// clears the GPS data of it and of its thumbnail's EXIF in place when it can, and
/// otherwise keeps only its orientation, or drops it when it cannot be read.
pub(crate) fn exif_without_location(data: &[u8]) -> Action {
    let Ok(facts) = tiff::read(data) else {
        return Action::Drop;
    };
    if !exif_location(data, &facts, THUMBNAILS_READ) {
        return Action::Keep;
    }
    let mut cleared = data.to_vec();
    if tiff::remove_location(&mut cleared).is_ok()
        && clear_thumbnail(&mut cleared, facts.thumbnail.is_some())
        && !exif_or_damage_location(&cleared, THUMBNAILS_READ)
    {
        return Action::Exif(cleared);
    }
    tiff::orientation_only(facts.orientation).map_or(Action::Drop, Action::Exif)
}

/// Clears, in place, the GPS data of the EXIF in the thumbnail of EXIF `data`, if it
/// has one. Returns whether it could: not when the thumbnail shares bytes with the
/// directories around it, which clearing it would change.
fn clear_thumbnail(data: &mut [u8], has_thumbnail: bool) -> bool {
    if !has_thumbnail {
        return true;
    }
    let Some(range) = tiff::thumbnail_apart(data) else {
        return false;
    };
    let thumbnail = &mut data[range];
    let ranges: Vec<_> = header_exif(thumbnail).collect();
    ranges
        .into_iter()
        .all(|range| tiff::remove_location(&mut thumbnail[range]).is_ok())
}

/// What "All personal data" does with each part of JPEG `bytes`, split into `jpeg`: keeps
/// the image and the segments that say how to show it, and puts EXIF holding only the
/// orientation of the first EXIF that can be read in place of the first EXIF segment.
fn without_personal(bytes: &[u8], jpeg: &Jpeg) -> Vec<Action> {
    let mut kept = orientation_exif(
        jpeg.parts
            .iter()
            .filter(|part| part.kind == Kind::Exif)
            .map(|part| &bytes[part.body.start + EXIF.len()..part.body.end]),
    );
    jpeg.parts
        .iter()
        .map(|part| match part.kind {
            Kind::Image | Kind::Display => Action::Keep,
            Kind::Exif => kept.take().map_or(Action::Drop, Action::Exif),
            Kind::Xmp | Kind::Photoshop | Kind::Mpf | Kind::Other => Action::Drop,
        })
        .collect()
}

/// The EXIF "All personal data" keeps from `exif`: the orientation of the first that can
/// be read, alone, or None when the image is shown as stored.
pub(crate) fn orientation_exif<'a>(mut exif: impl Iterator<Item = &'a [u8]>) -> Option<Vec<u8>> {
    let orientation = exif.find_map(|data| tiff::read(data).ok())?.orientation;
    tiff::orientation_only(orientation)
}

/// An MPF index finds the extra images after the end of the image by their offsets from
/// itself. So when either goes, or anything after the index changes, both go.
fn keep_extra_images_whole(jpeg: &Jpeg, actions: &mut [Action], trailing: &mut bool) {
    let Some(first) = jpeg.parts.iter().position(|part| part.kind == Kind::Mpf) else {
        return;
    };
    if *trailing
        && actions[first..]
            .iter()
            .all(|action| *action == Action::Keep)
    {
        return;
    }
    *trailing = false;
    for (part, action) in jpeg.parts.iter().zip(actions.iter_mut()) {
        if part.kind == Kind::Mpf {
            *action = Action::Drop;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_metadata::Found;
    use crate::image_metadata::jpeg::inspect;
    use crate::image_metadata::jpeg::tests::{
        exif, extended_xmp, photoshop, plain, rich, segment, thumbnail, with, xmp,
    };
    use crate::image_metadata::tiff::tests::{Writer, located, phone};
    use proptest::prelude::*;

    const PLACE: &str = "<exif:GPSLatitude>41,12.34N</exif:GPSLatitude>";

    fn removed(bytes: &[u8], mode: Mode) -> Vec<u8> {
        remove(bytes, mode).unwrap().expect("something is removed")
    }

    /// The GPS tags an independent EXIF reader finds in JPEG `bytes`.
    fn gps_tags(bytes: &[u8]) -> usize {
        exif::Reader::new()
            .read_from_container(&mut std::io::Cursor::new(bytes))
            .map_or(0, |read| {
                read.fields()
                    .filter(|field| field.tag.context() == exif::Context::Gps)
                    .count()
            })
    }

    fn pixels(bytes: &[u8]) -> Vec<u8> {
        image::load_from_memory(bytes).unwrap().to_rgb8().into_raw()
    }

    fn exif_parts(bytes: &[u8]) -> Vec<Vec<u8>> {
        let jpeg = parse(bytes).unwrap();
        jpeg.parts
            .iter()
            .filter(|part| part.kind == Kind::Exif)
            .map(|part| bytes[part.body.start + EXIF.len()..part.body.end].to_vec())
            .collect()
    }

    #[test]
    fn location_only_clears_gps_and_keeps_the_rest() {
        for big_endian in [true, false] {
            let thumb = thumbnail(&phone(big_endian, Some(located(big_endian)), None));
            let place = xmp(PLACE);
            let bytes = with(
                &plain(),
                &[
                    exif(&phone(big_endian, Some(located(big_endian)), Some(&thumb))),
                    place.clone(),
                    xmp("<dc:creator>Someone</dc:creator>"),
                    segment(0xFE, &[b"a comment"]),
                ],
                &[],
            );
            assert!(gps_tags(&bytes) > 0);
            let out = removed(&bytes, Mode::Location);
            // GPS data is cleared in place, so only the XMP naming a place is shorter.
            assert_eq!(out.len(), bytes.len() - place.len());
            assert_eq!(gps_tags(&out), 0);
            let found = inspect(&out).unwrap();
            assert!(!found.location && found.personal);
            assert_eq!(found.camera.as_deref(), Some("Canon EOS R5"));
            assert_eq!(found.taken.as_deref(), Some("2024:05:01 12:30:00"));
            let facts = tiff::read(&exif_parts(&out)[0]).unwrap();
            assert_eq!(facts.orientation, Some(6));
            assert!(facts.thumbnail.is_some());
            for kept in [&b"Someone"[..], b"a comment"] {
                assert!(out.windows(kept.len()).any(|window| window == kept));
            }
            assert_eq!(pixels(&out), pixels(&bytes));
            assert_eq!(remove(&out, Mode::Location), Ok(None));
        }
    }

    #[test]
    fn exif_that_cannot_be_cleared_in_place_keeps_its_orientation_or_goes() {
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
        let twice = writer.finish(ifd0);
        let out = removed(&with(&plain(), &[exif(&twice)], &[]), Mode::Location);
        assert_eq!(exif_parts(&out), [tiff::orientation_only(Some(6)).unwrap()]);
        assert_eq!(inspect(&out), Ok(Found::default()));
        // EXIF that cannot be read goes whole.
        let out = removed(&with(&plain(), &[exif(b"not tiff")], &[]), Mode::Location);
        assert_eq!(out, plain());
    }

    #[test]
    fn a_thumbnail_sharing_bytes_with_the_exif_around_it_is_not_cleared_in_place() {
        // A thumbnail at 8..200 whose own GPS value, at 136..141, lies on the orientation
        // in IFD0's table at 130..142: clearing it would turn the photo.
        let entry = |tag: u16, kind: u16, count: u32, value: u32| {
            [
                &tag.to_le_bytes()[..],
                &kind.to_le_bytes(),
                &count.to_le_bytes(),
                &value.to_le_bytes(),
            ]
            .concat()
        };
        let mut data = vec![0; 200];
        for (at, bytes) in [
            (0, b"II*\0".to_vec()),
            (4, 128u32.to_le_bytes().to_vec()),
            // The thumbnail: its start, its EXIF segment and its end.
            (8, vec![0xFF, 0xD8, 0xFF, 0xE1, 0, 186]),
            (14, EXIF.to_vec()),
            (20, b"II*\0".to_vec()),
            (24, 8u32.to_le_bytes().to_vec()),
            (28, 1u16.to_le_bytes().to_vec()),
            (30, entry(0x8825, 4, 1, 26)),
            (46, 1u16.to_le_bytes().to_vec()),
            (48, entry(0x001B, 7, 5, 116)),
            (198, vec![0xFF, 0xD9]),
            // IFD0, with the orientation, and IFD1, which says where the thumbnail is.
            (128, 1u16.to_le_bytes().to_vec()),
            (130, entry(0x0112, 3, 1, 6)),
            (142, 146u32.to_le_bytes().to_vec()),
            (146, 2u16.to_le_bytes().to_vec()),
            (148, entry(0x0201, 4, 1, 8)),
            (160, entry(0x0202, 4, 1, 192)),
        ] {
            data[at..at + bytes.len()].copy_from_slice(&bytes);
        }
        let facts = tiff::read(&data).unwrap();
        assert_eq!(
            (facts.orientation, facts.thumbnail),
            (Some(6), Some(8..200))
        );
        assert!(
            inspect(&with(&plain(), &[exif(&data)], &[]))
                .unwrap()
                .location
        );
        let out = removed(&with(&plain(), &[exif(&data)], &[]), Mode::Location);
        assert_eq!(exif_parts(&out), [tiff::orientation_only(Some(6)).unwrap()]);
    }

    #[test]
    fn location_only_drops_each_other_part_naming_a_place() {
        let iptc = photoshop(&[(0x0404, b"\x1c\x02\x5a\x00\x05Paris")]);
        let comment = segment(0xFE, &[b"a comment"]);
        let segments = [
            photoshop(&[(0x0424, PLACE.as_bytes())]),
            iptc.clone(),
            segment(0xFE, &[b"GPSLatitude 41.2"]),
            comment.clone(),
            // A place split across extended XMP chunks.
            extended_xmp(0, "<exif:GPSLat"),
            extended_xmp(12, "itude>41</exif:GPSLatitude>"),
        ];
        let extra = b"other bytes after the end";
        let out = removed(&with(&plain(), &segments, extra), Mode::Location);
        assert_eq!(out, with(&plain(), &[iptc, comment], extra));
        // Data after the end that says where goes too.
        let far = with(
            &plain(),
            &[exif(&phone(false, Some(located(false)), None))],
            &[],
        );
        assert_eq!(removed(&with(&plain(), &[], &far), Mode::Location), plain());
    }

    #[test]
    fn extra_images_and_their_index_go_together() {
        let index = segment(0xE2, &[b"MPF\0", b"index"]);
        let clean = with(&plain(), &[exif(&phone(false, None, None))], &[]);
        let far = with(
            &plain(),
            &[exif(&phone(false, Some(located(false)), None))],
            &[],
        );
        let gps = exif(&phone(false, Some(located(false)), None));
        // GPS data cleared in place before the index moves nothing it points to.
        let out = removed(
            &with(&plain(), &[gps, index.clone()], &clean),
            Mode::Location,
        );
        assert!(out.ends_with(&clean));
        assert!(
            parse(&out)
                .unwrap()
                .parts
                .iter()
                .any(|part| part.kind == Kind::Mpf)
        );
        // An extra image that says where takes its index with it.
        let out = removed(
            &with(&plain(), std::slice::from_ref(&index), &far),
            Mode::Location,
        );
        assert_eq!(out, plain());
        // A part dropped after the index would move the extra images it points to.
        let after = segment(0xFE, &[b"GPSLatitude 41.2"]);
        let out = removed(&with(&plain(), &[index, after], &clean), Mode::Location);
        assert_eq!(out, plain());
    }

    #[test]
    fn all_personal_data_leaves_the_image_how_to_show_it_and_its_orientation() {
        let bytes = rich();
        let out = removed(&bytes, Mode::All);
        let jpeg = parse(&out).unwrap();
        assert!(jpeg.trailing.is_empty());
        assert!(
            jpeg.parts
                .iter()
                .all(|part| matches!(part.kind, Kind::Image | Kind::Display | Kind::Exif))
        );
        assert_eq!(exif_parts(&out), [tiff::orientation_only(Some(6)).unwrap()]);
        assert_eq!(inspect(&out), Ok(Found::default()));
        assert!(shown(&out, &jpeg).eq(shown(&bytes, &parse(&bytes).unwrap())));
        assert_eq!(pixels(&out), pixels(&bytes));
        assert_eq!(remove(&out, Mode::All), Ok(None));
        // An image shown as stored needs no EXIF at all.
        let mut writer = Writer::new(true);
        let upright = writer.u16(1);
        let ifd0 = writer.ifd(
            &[(0x0112, 3, 1, upright), (0x010F, 2, 2, b"A\0".to_vec())],
            0,
        );
        let stored = exif(&writer.finish(ifd0));
        assert_eq!(removed(&with(&plain(), &[stored], &[]), Mode::All), plain());
    }

    #[test]
    fn nothing_to_remove_writes_nothing() {
        for mode in [Mode::Location, Mode::All] {
            assert_eq!(remove(&plain(), mode), Ok(None));
        }
        let camera = with(&plain(), &[exif(&phone(false, None, None))], &[]);
        assert_eq!(remove(&camera, Mode::Location), Ok(None));
        assert!(remove(&camera, Mode::All).unwrap().is_some());
        let upright = exif(&tiff::orientation_only(Some(6)).unwrap());
        assert_eq!(
            remove(&with(&plain(), &[upright], &[]), Mode::All),
            Ok(None)
        );
        assert_eq!(remove(b"not a jpeg", Mode::All), Err(Unreadable));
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
