//! Removes metadata from a WebP, keeping its image data byte for byte.

use super::{Chunk, EXIF_FLAG, FRAME_HEADER, Kind, Webp, XMP_FLAG, found, parse};
use crate::image_metadata::jpeg::MAX_EMBEDDED_EXIF;
use crate::image_metadata::jpeg::embedded_location;
use crate::image_metadata::jpeg::remove::{Action, exif_without_location, orientation_exif};
use crate::image_metadata::png::exif_data;
use crate::image_metadata::{Mode, Unreadable};

/// WebP `bytes` without what `mode` removes, or None when there is nothing to remove.
///
/// The image data, the chunks that frame it and the colour profile are kept byte for
/// byte, except that the flags in VP8X that say EXIF or XMP is there are set to match
/// what is left. "Location only" clears GPS data from EXIF and from the EXIF of its
/// thumbnail, as for JPEG, so that the camera, the date and the rest stay; EXIF it cannot
/// clear is replaced by EXIF holding only its orientation, or dropped when it cannot be
/// read. XMP and other chunks, including those within animation frames, that say or may
/// say where the photo was taken are dropped whole, and so is such data after the end.
/// "All personal data" keeps only the image, the chunks that frame it, the colour profile
/// and EXIF holding the orientation.
///
/// The result is read again before it is returned, and fails as Unreadable unless what
/// it keeps is unchanged and nothing `mode` removes is left.
pub fn remove(bytes: &[u8], mode: Mode) -> Result<Option<Vec<u8>>, Unreadable> {
    let webp = parse(bytes)?;
    let before = found(bytes, &webp);
    let plan = match mode {
        Mode::Location if before.location => without_location(bytes, &webp),
        Mode::All if before.personal => without_personal(bytes, &webp),
        Mode::Location | Mode::All => return Ok(None),
    };
    let out = write(bytes, &webp, &plan)?;
    let after = parse(&out)?;
    let left = found(&out, &after);
    let clean = match mode {
        Mode::Location => !left.location,
        Mode::All => !left.personal,
    };
    if !clean || !shown(bytes, &webp).eq(shown(&out, &after)) {
        return Err(Unreadable);
    }
    Ok(Some(out))
}

/// What removal does with each chunk, and with each chunk of its animation frame if any,
/// and whether the data after the end stays.
struct Plan {
    chunks: Vec<(Action, Vec<Action>)>,
    trailing: bool,
}

/// What "Location only" does with WebP `bytes`, split into `webp`. It reads the chunks
/// as `found` does, in the same order with the same budget, so that it drops what
/// `found` counts.
fn without_location(bytes: &[u8], webp: &Webp) -> Plan {
    let mut budget = MAX_EMBEDDED_EXIF;
    let mut action = |chunk: &Chunk| {
        let data = &bytes[chunk.data.clone()];
        match chunk.kind {
            Kind::Image | Kind::Display => Action::Keep,
            Kind::Exif => exif_without_location(exif_data(data)),
            Kind::Xmp | Kind::Other if embedded_location(data, &mut budget) => Action::Drop,
            Kind::Xmp | Kind::Other => Action::Keep,
        }
    };
    let chunks = webp
        .chunks
        .iter()
        .map(|chunk| (action(chunk), chunk.frame.iter().map(&mut action).collect()))
        .collect();
    let trailing = !embedded_location(&bytes[webp.trailing.clone()], &mut budget);
    Plan { chunks, trailing }
}

/// What "All personal data" does with WebP `bytes`, split into `webp`: keeps the image,
/// the chunks that frame it and the colour profile, and puts EXIF holding only the
/// orientation of the first EXIF that can be read in place of the first EXIF chunk.
fn without_personal(bytes: &[u8], webp: &Webp) -> Plan {
    let mut kept = orientation_exif(
        webp.chunks
            .iter()
            .filter(|chunk| chunk.kind == Kind::Exif)
            .map(|chunk| exif_data(&bytes[chunk.data.clone()])),
    );
    let chunks = webp
        .chunks
        .iter()
        .map(|chunk| {
            let action = match chunk.kind {
                Kind::Image | Kind::Display => Action::Keep,
                Kind::Exif => kept.take().map_or(Action::Drop, Action::Exif),
                Kind::Xmp | Kind::Other => Action::Drop,
            };
            let frame = chunk
                .frame
                .iter()
                .map(|inner| match inner.kind {
                    Kind::Image => Action::Keep,
                    _ => Action::Drop,
                })
                .collect();
            (action, frame)
        })
        .collect();
    Plan {
        chunks,
        trailing: false,
    }
}

/// WebP `bytes`, split into `webp`, as `plan` leaves them, with the RIFF size, the sizes
/// of animation frames it changes and the EXIF and XMP flags of VP8X set to match.
fn write(bytes: &[u8], webp: &Webp, plan: &Plan) -> Result<Vec<u8>, Unreadable> {
    let left = |kind| {
        webp.chunks
            .iter()
            .zip(&plan.chunks)
            .any(|(chunk, (action, _))| chunk.kind == kind && !matches!(action, Action::Drop))
    };
    let flags =
        if left(Kind::Exif) { EXIF_FLAG } else { 0 } | if left(Kind::Xmp) { XMP_FLAG } else { 0 };
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&bytes[..12]);
    for (chunk, (action, frame)) in webp.chunks.iter().zip(&plan.chunks) {
        match action {
            Action::Drop => {}
            Action::Exif(data) => put(&mut out, b"EXIF", data)?,
            Action::Keep if &chunk.name == b"VP8X" => {
                // Kept as it is, padding included, but for the flags in its first byte.
                let first = out.len() + 8;
                copy(&mut out, bytes, chunk);
                if !chunk.data.is_empty() {
                    out[first] = out[first] & !(EXIF_FLAG | XMP_FLAG) | flags;
                }
            }
            Action::Keep if frame.iter().all(|action| matches!(action, Action::Keep)) => {
                copy(&mut out, bytes, chunk);
            }
            Action::Keep => {
                let start = chunk.data.start;
                let mut data = bytes[start..start + FRAME_HEADER].to_vec();
                for (inner, action) in chunk.frame.iter().zip(frame) {
                    match action {
                        Action::Keep => copy(&mut data, bytes, inner),
                        Action::Drop => {}
                        Action::Exif(exif) => put(&mut data, b"EXIF", exif)?,
                    }
                }
                put(&mut out, &chunk.name, &data)?;
            }
        }
    }
    let size = u32::try_from(out.len() - 8).map_err(|_| Unreadable)?;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    if plan.trailing {
        out.extend_from_slice(&bytes[webp.trailing.clone()]);
    }
    Ok(out)
}

/// Appends `chunk` of `bytes` to `out` as it is, with a padding byte if it left one out.
fn copy(out: &mut Vec<u8>, bytes: &[u8], chunk: &Chunk) {
    out.extend_from_slice(&bytes[chunk.range.clone()]);
    if chunk.range.end - chunk.data.end < chunk.data.len() % 2 {
        out.push(0);
    }
}

/// Appends a chunk named `name` holding `data`, with its size and any padding, to `out`.
fn put(out: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) -> Result<(), Unreadable> {
    let size = u32::try_from(data.len()).map_err(|_| Unreadable)?;
    out.extend_from_slice(name);
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
    Ok(())
}

/// A part of what removal never changes.
#[derive(Debug, PartialEq, Eq)]
enum Part<'a> {
    Name(&'a [u8; 4]),
    Data(&'a [u8]),
    /// The flags of VP8X other than those that say EXIF or XMP is there.
    Flags(u8),
}

/// What removal never changes in WebP `bytes`, split into `webp`: the image, the chunks
/// that frame it, other than the EXIF and XMP flags of VP8X, and the colour profile.
fn shown<'a>(bytes: &'a [u8], webp: &'a Webp) -> impl Iterator<Item = Part<'a>> + 'a {
    webp.chunks
        .iter()
        .filter(|chunk| matches!(chunk.kind, Kind::Image | Kind::Display))
        .flat_map(move |chunk| {
            let data = &bytes[chunk.data.clone()];
            let mut parts = vec![Part::Name(&chunk.name)];
            match (&chunk.name, data.split_first()) {
                (b"VP8X", Some((&flags, rest))) => {
                    parts.push(Part::Flags(flags & !(EXIF_FLAG | XMP_FLAG)));
                    parts.push(Part::Data(rest));
                }
                (b"ANMF", _) => {
                    parts.push(Part::Data(&data[..FRAME_HEADER]));
                    for inner in chunk.frame.iter().filter(|inner| inner.kind == Kind::Image) {
                        parts.push(Part::Name(&inner.name));
                        parts.push(Part::Data(&bytes[inner.data.clone()]));
                    }
                }
                _ => parts.push(Part::Data(data)),
            }
            parts
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_metadata::Found;
    use crate::image_metadata::jpeg::EXIF;
    use crate::image_metadata::jpeg::tests::thumbnail;
    use crate::image_metadata::tiff;
    use crate::image_metadata::tiff::tests::{Writer, located, phone};
    use crate::image_metadata::webp::inspect;
    use crate::image_metadata::webp::tests::{
        ICC_FLAG, PLACE, animation, chunk, plain, rich, riff, with,
    };
    use proptest::prelude::*;

    fn removed(bytes: &[u8], mode: Mode) -> Vec<u8> {
        remove(bytes, mode).unwrap().expect("something is removed")
    }

    /// The names of the chunks of WebP `bytes`, the data of its EXIF chunks, and the
    /// flags of its VP8X.
    fn chunks(bytes: &[u8]) -> (Vec<[u8; 4]>, Vec<Vec<u8>>, u8) {
        let webp = parse(bytes).unwrap();
        let names = webp.chunks.iter().map(|chunk| chunk.name).collect();
        let exif = webp
            .chunks
            .iter()
            .filter(|chunk| chunk.kind == Kind::Exif)
            .map(|chunk| bytes[chunk.data.clone()].to_vec())
            .collect();
        (names, exif, bytes[20])
    }

    /// The GPS tags an independent EXIF reader finds in the EXIF chunks of WebP `bytes`.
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

    #[test]
    fn location_only_clears_gps_and_keeps_the_rest() {
        for big_endian in [true, false] {
            let thumb = thumbnail(&phone(big_endian, Some(located(big_endian)), None));
            let gps = phone(big_endian, Some(located(big_endian)), Some(&thumb));
            // With and without the header some writers put before it.
            for exif in [gps.clone(), [EXIF, &gps[..]].concat()] {
                let unknown = chunk(b"ABCD", b"an unknown chunk");
                let bytes = with(
                    EXIF_FLAG | XMP_FLAG,
                    &[],
                    &[
                        chunk(b"EXIF", &exif),
                        chunk(b"XMP ", PLACE.as_bytes()),
                        unknown.clone(),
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
                let (names, exif, flags) = chunks(&out);
                assert_eq!(names, [*b"VP8X", *b"VP8L", *b"EXIF", *b"ABCD"]);
                assert_eq!(flags, EXIF_FLAG);
                let facts = tiff::read(&exif[0]).unwrap();
                assert_eq!(facts.orientation, Some(6));
                assert!(facts.thumbnail.is_some());
                for kept in [&unknown[..], b"after the end"] {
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
        let twice = chunk(b"EXIF", &writer.finish(ifd0));
        let out = removed(&with(EXIF_FLAG, &[], &[twice], &[]), Mode::Location);
        assert_eq!(chunks(&out).1, [tiff::orientation_only(Some(6)).unwrap()]);
        assert_eq!(inspect(&out), Ok(Found::default()));
        let broken = chunk(b"EXIF", b"not tiff");
        assert_eq!(
            removed(&with(EXIF_FLAG, &[], &[broken], &[]), Mode::Location),
            with(0, &[], &[], &[])
        );
    }

    #[test]
    fn location_only_drops_each_other_chunk_naming_a_place() {
        let gps = phone(false, Some(located(false)), None);
        let creator = chunk(b"XMP ", b"<dc:creator>Someone</dc:creator>");
        let odd = chunk(b"ABCD", b"odd");
        let chunks = [
            chunk(b"XMP ", PLACE.as_bytes()),
            creator.clone(),
            chunk(b"ABCD", PLACE.as_bytes()),
            chunk(b"abcd", &[EXIF, &gps[..]].concat()),
            odd.clone(),
        ];
        let extra = b"other bytes after the end";
        let out = removed(&with(XMP_FLAG, &[], &chunks, extra), Mode::Location);
        assert_eq!(out, with(XMP_FLAG, &[], &[creator, odd.clone()], extra));
        // Data after the end that says where goes too.
        let far = [EXIF, &gps[..]].concat();
        assert_eq!(
            removed(&with(0, &[], &[], &far), Mode::Location),
            with(0, &[], &[], &[])
        );
        // A last chunk that left its padding out gets it back when it is no longer last.
        let mut bytes = with(
            XMP_FLAG,
            &[],
            &[chunk(b"XMP ", PLACE.as_bytes()), odd.clone()],
            &[],
        );
        bytes.pop();
        let size = u32::try_from(bytes.len() - 8).unwrap();
        bytes[4..8].copy_from_slice(&size.to_le_bytes());
        assert_eq!(removed(&bytes, Mode::Location), with(0, &[], &[odd], &[]));
    }

    #[test]
    fn chunks_within_animation_frames_are_removed() {
        let kept = chunk(b"ABCD", b"kept");
        let gps = chunk(b"EXIF", &phone(true, Some(located(true)), None));
        let bytes = animation(&[chunk(b"ABCD", PLACE.as_bytes()), kept.clone(), gps]);
        let out = removed(&bytes, Mode::Location);
        let webp = parse(&out).unwrap();
        let frame: Vec<_> = webp.chunks[2]
            .frame
            .iter()
            .map(|inner| inner.name)
            .collect();
        assert_eq!(frame, [*b"VP8L", *b"ABCD", *b"EXIF"]);
        let found = inspect(&out).unwrap();
        assert!(!found.location && found.personal);
        assert_eq!(pixels(&out), pixels(&bytes));
        let only = animation(&[chunk(b"ABCD", PLACE.as_bytes()), kept.clone()]);
        assert_eq!(removed(&only, Mode::Location), animation(&[kept]));
        for bytes in [bytes, only] {
            assert_eq!(removed(&bytes, Mode::All), animation(&[]));
        }
    }

    #[test]
    fn all_personal_data_leaves_the_image_its_profile_and_its_orientation() {
        let bytes = rich();
        let out = removed(&bytes, Mode::All);
        let webp = parse(&out).unwrap();
        assert!(webp.trailing.is_empty());
        let (names, exif, flags) = chunks(&out);
        assert_eq!(names, [*b"VP8X", *b"ICCP", *b"VP8L", *b"EXIF"]);
        assert_eq!(exif, [tiff::orientation_only(Some(6)).unwrap()]);
        assert_eq!(flags, ICC_FLAG | EXIF_FLAG);
        assert_eq!(inspect(&out), Ok(Found::default()));
        assert!(shown(&out, &webp).eq(shown(&bytes, &parse(&bytes).unwrap())));
        assert_eq!(pixels(&out), pixels(&bytes));
        assert_eq!(remove(&out, Mode::All), Ok(None));
        // An image shown as stored needs no EXIF at all.
        let mut writer = Writer::new(true);
        let upright = writer.u16(1);
        let ifd0 = writer.ifd(
            &[(0x0112, 3, 1, upright), (0x010F, 2, 2, b"A\0".to_vec())],
            0,
        );
        let stored = chunk(b"EXIF", &writer.finish(ifd0));
        assert_eq!(
            removed(&with(EXIF_FLAG, &[], &[stored], &[]), Mode::All),
            with(0, &[], &[], &[])
        );
    }

    #[test]
    fn vp8x_keeps_its_bytes_but_for_the_flags() {
        // An odd VP8X, longer than the spec's, padded with a byte that is not zero.
        let header = |flags: u8| {
            let mut header = chunk(b"VP8X", &[flags, 0, 0, 0, 15, 0, 0, 7, 0, 0, 0x11]);
            *header.last_mut().unwrap() = 0xA5;
            header
        };
        let image = plain()[12..].to_vec();
        let bytes = riff(
            &[
                header(XMP_FLAG | 0x10),
                image.clone(),
                chunk(b"XMP ", PLACE.as_bytes()),
            ],
            &[],
        );
        let out = removed(&bytes, Mode::Location);
        assert_eq!(out, riff(&[header(0x10), image], &[]));
    }

    #[test]
    fn nothing_to_remove_writes_nothing() {
        for mode in [Mode::Location, Mode::All] {
            for bytes in [plain(), with(0, &[], &[], &[]), animation(&[])] {
                assert_eq!(remove(&bytes, mode), Ok(None));
            }
        }
        let camera = with(
            EXIF_FLAG,
            &[],
            &[chunk(b"EXIF", &phone(false, None, None))],
            &[],
        );
        assert_eq!(remove(&camera, Mode::Location), Ok(None));
        assert!(remove(&camera, Mode::All).unwrap().is_some());
        let upright = chunk(b"EXIF", &tiff::orientation_only(Some(6)).unwrap());
        assert_eq!(
            remove(&with(EXIF_FLAG, &[], &[upright], &[]), Mode::All),
            Ok(None)
        );
        let icc = with(ICC_FLAG, &[chunk(b"ICCP", b"a colour profile")], &[], &[]);
        assert_eq!(remove(&icc, Mode::All), Ok(None));
        assert_eq!(remove(b"not a webp", Mode::All), Err(Unreadable));
    }

    proptest! {
        #[test]
        fn changed_bytes_never_panic_or_leave_what_is_removed(
            changes in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 0..8),
            animated in any::<bool>(),
        ) {
            let mut bytes = if animated {
                animation(&[chunk(b"ABCD", PLACE.as_bytes())])
            } else {
                rich()
            };
            for (index, byte) in changes {
                let at = index.index(bytes.len());
                bytes[at] = byte;
            }
            for mode in [Mode::Location, Mode::All] {
                if let Ok(Some(out)) = remove(&bytes, mode) {
                    let found = inspect(&out).unwrap();
                    prop_assert!(!found.location);
                    prop_assert!(mode == Mode::Location || !found.personal);
                }
            }
        }
    }
}
