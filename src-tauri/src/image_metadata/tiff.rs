//! Reads and cleans EXIF data, the small TIFF structure that JPEG, PNG and WebP files
//! embed.
//!
//! Only what the tool shows or changes is read: the first directory (IFD0), the EXIF and
//! GPS directories it points to, and the thumbnail directory (IFD1) after it. Every
//! offset, count and length is checked against the data, so damaged or hostile data is
//! reported as damaged and never read past its end.

use std::ops::Range;

// Tags in IFD0.
const MAKE: u16 = 0x010F;
const MODEL: u16 = 0x0110;
const ORIENTATION: u16 = 0x0112;
const EXIF_IFD: u16 = 0x8769;
const GPS_IFD: u16 = 0x8825;
// Tags in the EXIF directory.
const DATE_TAKEN: u16 = 0x9003;
const DATE_DIGITIZED: u16 = 0x9004;
const INTEROP_IFD: u16 = 0xA005;
// Tags in IFD1.
const THUMBNAIL_OFFSET: u16 = 0x0201;
const THUMBNAIL_LENGTH: u16 = 0x0202;
/// GPSVersionID, the one GPS tag that says nothing about a place. Some phones write it,
/// alone, when they had no position.
const GPS_VERSION: u16 = 0x0000;
/// The byte order mark, the TIFF magic number and the offset of IFD0.
const HEADER: Range<usize> = 0..8;
/// The most characters of a camera name or date kept for display.
const MAX_TEXT: usize = 64;

/// The EXIF data is not readable as TIFF, or a part the tool needs points outside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Damaged;

/// What EXIF data says about a photo.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ExifFacts {
    /// Whether it says where the photo was taken. A GPS directory that cannot be read
    /// counts, since it may.
    pub location: bool,
    /// The camera's make and model.
    pub camera: Option<String>,
    /// When the photo was taken, as EXIF writes it: `YYYY:MM:DD HH:MM:SS`.
    pub taken: Option<String>,
    /// The orientation tag, 1 to 8, which says how to turn the image for display.
    pub orientation: Option<u16>,
    /// Where the embedded JPEG thumbnail is in the data. It can carry EXIF of its own.
    pub thumbnail: Option<Range<usize>>,
}

/// Reads the facts the tool shows from EXIF `data`, which starts with the TIFF header
/// (`II*\0` or `MM\0*`). Parts that cannot be read, other than IFD0, are left out.
///
/// Only the first EXIF and GPS directory IFD0 points to, and the first value of each text
/// tag, are read, so that the work stays bounded however often hostile data repeats them;
/// a second GPS pointer counts as location, unread.
pub fn read(data: &[u8]) -> Result<ExifFacts, Damaged> {
    let tiff = Tiff::new(data)?;
    let ifd0 = tiff.first().ok_or(Damaged)?;
    let mut facts = ExifFacts::default();
    // Each text tag's first value, once it has been read.
    let (mut make, mut model) = (None, None);
    let (mut exif_read, mut gps_read) = (false, false);
    for entry in tiff.entries(&ifd0) {
        match entry.tag {
            MAKE if make.is_none() => make = Some(tiff.text(entry)),
            MODEL if model.is_none() => model = Some(tiff.text(entry)),
            ORIENTATION => {
                facts.orientation = tiff
                    .number(entry)
                    .and_then(|value| u16::try_from(value).ok())
                    .filter(|value| (1..=8).contains(value));
            }
            EXIF_IFD if !exif_read => {
                exif_read = true;
                let (mut taken, mut digitized) = (None, None);
                for inner in tiff.pointed(entry).iter().flat_map(|ifd| tiff.entries(ifd)) {
                    match inner.tag {
                        DATE_TAKEN if taken.is_none() => taken = Some(tiff.text(inner)),
                        DATE_DIGITIZED if digitized.is_none() => {
                            digitized = Some(tiff.text(inner));
                        }
                        _ => {}
                    }
                }
                facts.taken = taken.flatten().or(digitized.flatten());
            }
            GPS_IFD => {
                facts.location |= gps_read
                    || tiff
                        .pointed(entry)
                        .is_none_or(|gps| tiff.entries(&gps).any(|inner| inner.tag != GPS_VERSION));
                gps_read = true;
            }
            _ => {}
        }
    }
    facts.camera = match (make.flatten(), model.flatten()) {
        (Some(make), Some(model)) if model.to_lowercase().starts_with(&make.to_lowercase()) => {
            Some(model)
        }
        (Some(make), Some(model)) => Some(format!("{make} {model}")),
        (make, model) => model.or(make),
    };
    facts.thumbnail = tiff.ifd1(&ifd0).and_then(|ifd1| tiff.thumbnail(&ifd1));
    Ok(facts)
}

/// Removes the GPS directory from EXIF `data` in place: IFD0 stops pointing to it, and its
/// entries and the values they point to are overwritten with zeros. Nothing else moves, so
/// offsets elsewhere, such as the thumbnail's, stay right. Returns whether there was a
/// GPS directory.
///
/// Fails and changes nothing when the GPS directory cannot be read whole, since part of
/// it could then remain; when IFD0 points to more than one, since clearing one could hide
/// another; when it overlaps anything else that is read, such as IFD0, the camera name or
/// the thumbnail, which clearing it would damage; or when the result still says where the
/// photo was taken.
pub fn remove_location(data: &mut [u8]) -> Result<bool, Damaged> {
    let tiff = Tiff::new(data)?;
    let ifd0 = tiff.first().ok_or(Damaged)?;
    let pointers: Vec<_> = tiff
        .entries(&ifd0)
        .enumerate()
        .filter(|(_, entry)| entry.tag == GPS_IFD)
        .take(2)
        .collect();
    let (slot, pointer) = match pointers[..] {
        [] => return Ok(false),
        [only] => only,
        _ => return Err(Damaged),
    };
    let gps = tiff.pointed(pointer).ok_or(Damaged)?;
    let mut cleared = tiff
        .entries(&gps)
        .map(|entry| tiff.value(entry).ok_or(Damaged))
        .collect::<Result<Vec<_>, _>>()?;
    cleared.push(gps.span());
    // IFD0's table is rewritten too, so nothing else may lie in it either.
    let mut kept = tiff.kept(&ifd0);
    if overlaps(&[ifd0.span()], &kept) {
        return Err(Damaged);
    }
    kept.push(ifd0.span());
    if overlaps(&cleared, &kept) {
        return Err(Damaged);
    }
    let big_endian = tiff.big_endian;

    let mut cleaned = data.to_vec();
    for range in merged(cleared) {
        cleaned[range].fill(0);
    }
    // Later entries and the next directory's offset each move up one place.
    let IfdAt { at, count } = ifd0;
    let end = ifd0.span().end;
    cleaned.copy_within(at + 2 + 12 * (slot + 1)..end, at + 2 + 12 * slot);
    cleaned[end - 12..end].fill(0);
    let fewer = u16::try_from(count - 1).map_err(|_| Damaged)?;
    let fewer = if big_endian {
        fewer.to_be_bytes()
    } else {
        fewer.to_le_bytes()
    };
    cleaned[at..at + 2].copy_from_slice(&fewer);

    if read(&cleaned)?.location {
        return Err(Damaged);
    }
    data.copy_from_slice(&cleaned);
    Ok(true)
}

/// Where the thumbnail of EXIF `data` is, when it shares no byte with anything else that
/// is read: the header, the tables of IFD0, of the first EXIF and interoperability
/// directories and of IFD1, and the values stored outside their entries. Only then can
/// the thumbnail be changed in place without changing them.
pub fn thumbnail_apart(data: &[u8]) -> Option<Range<usize>> {
    let tiff = Tiff::new(data).ok()?;
    let ifd0 = tiff.first()?;
    let thumbnail = tiff.thumbnail(&tiff.ifd1(&ifd0)?)?;
    let mut others = tiff.kept(&ifd0);
    let last = others.pop(); // The thumbnail, which `kept` lists last.
    debug_assert_eq!(last.as_ref(), Some(&thumbnail));
    others.push(ifd0.span());
    (!overlaps(std::slice::from_ref(&thumbnail), &others)).then_some(thumbnail)
}

/// EXIF data holding only `orientation`, which "All personal data" keeps so the photo is
/// still shown the right way up. None when the image is shown as stored and needs no EXIF.
pub fn orientation_only(orientation: Option<u16>) -> Option<Vec<u8>> {
    let value = orientation.filter(|value| (2..=8).contains(value))?;
    let mut data = b"MM\0*".to_vec();
    data.extend_from_slice(&8u32.to_be_bytes()); // IFD0 follows the header.
    data.extend_from_slice(&1u16.to_be_bytes());
    data.extend_from_slice(&ORIENTATION.to_be_bytes());
    data.extend_from_slice(&3u16.to_be_bytes()); // SHORT
    data.extend_from_slice(&1u32.to_be_bytes());
    data.extend_from_slice(&value.to_be_bytes());
    data.extend_from_slice(&[0, 0]);
    data.extend_from_slice(&0u32.to_be_bytes()); // No next directory.
    Some(data)
}

/// Whether a range in `a` and one in `b` share a byte. Sorting first keeps this quick
/// for the most entries directories can hold.
fn overlaps(a: &[Range<usize>], b: &[Range<usize>]) -> bool {
    let mut all: Vec<(usize, usize, bool)> = a
        .iter()
        .map(|range| (range.start, range.end, true))
        .chain(b.iter().map(|range| (range.start, range.end, false)))
        .filter(|(start, end, _)| start < end)
        .collect();
    all.sort_unstable();
    // How far the ranges of each list seen so far reach.
    let (mut a_end, mut b_end) = (0, 0);
    for (start, end, in_a) in all {
        let (reach, other) = if in_a {
            (&mut a_end, b_end)
        } else {
            (&mut b_end, a_end)
        };
        if start < other {
            return true;
        }
        *reach = (*reach).max(end);
    }
    false
}

/// `ranges` sorted, with those that overlap or touch joined, so that clearing them writes
/// each byte once however often hostile entries repeat a value.
fn merged(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.sort_unstable_by_key(|range| range.start);
    let mut joined: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        match joined.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => joined.push(range),
        }
    }
    joined
}

#[derive(Clone, Copy)]
struct Tiff<'a> {
    data: &'a [u8],
    big_endian: bool,
}

/// A directory whose entries and next-directory offset are known to fit in the data.
#[derive(Clone, Copy)]
struct IfdAt {
    at: usize,
    count: usize,
}

impl IfdAt {
    /// Its entry count, entries and next-directory offset.
    fn span(&self) -> Range<usize> {
        self.at..self.at + 2 + 12 * self.count + 4
    }
}

#[derive(Clone, Copy)]
struct Entry {
    at: usize,
    tag: u16,
    kind: u16,
    count: u32,
}

impl<'a> Tiff<'a> {
    fn new(data: &'a [u8]) -> Result<Self, Damaged> {
        let big_endian = match data.get(..4) {
            Some(b"MM\0*") => true,
            Some(b"II*\0") => false,
            _ => return Err(Damaged),
        };
        Ok(Self { data, big_endian })
    }

    fn u16_at(&self, at: usize) -> Option<u16> {
        let bytes = self.data.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if self.big_endian {
            u16::from_be_bytes(bytes)
        } else {
            u16::from_le_bytes(bytes)
        })
    }

    fn u32_at(&self, at: usize) -> Option<u32> {
        let bytes = self.data.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if self.big_endian {
            u32::from_be_bytes(bytes)
        } else {
            u32::from_le_bytes(bytes)
        })
    }

    /// The directory at `at`, if it lies after the header and fits in the data.
    fn ifd(&self, at: usize) -> Option<IfdAt> {
        let count = usize::from(self.u16_at(at)?);
        let end = at.checked_add(2 + 12 * count + 4)?;
        (at >= 8 && end <= self.data.len()).then_some(IfdAt { at, count })
    }

    fn first(&self) -> Option<IfdAt> {
        self.ifd(self.u32_at(4)? as usize)
    }

    fn next(&self, ifd: &IfdAt) -> Option<usize> {
        let at = self.u32_at(ifd.span().end - 4)?;
        (at != 0).then_some(at as usize)
    }

    fn entries(&self, ifd: &IfdAt) -> impl Iterator<Item = Entry> + '_ {
        let first = ifd.at + 2;
        (0..ifd.count).filter_map(move |index| {
            let at = first + 12 * index;
            Some(Entry {
                at,
                tag: self.u16_at(at)?,
                kind: self.u16_at(at + 2)?,
                count: self.u32_at(at + 4)?,
            })
        })
    }

    /// Where `entry`'s value is: in the entry itself when it fits in four bytes, and at
    /// the offset the entry holds otherwise. None for unknown types and values that do
    /// not fit in the data.
    fn value(&self, entry: Entry) -> Option<Range<usize>> {
        let size = match entry.kind {
            1 | 2 | 6 | 7 => 1,
            3 | 8 => 2,
            4 | 9 | 11 | 13 => 4,
            5 | 10 | 12 => 8,
            _ => return None,
        };
        let len = (entry.count as usize).checked_mul(size)?;
        let start = if len <= 4 {
            entry.at + 8
        } else {
            self.u32_at(entry.at + 8)? as usize
        };
        let end = start.checked_add(len)?;
        (end <= self.data.len()).then_some(start..end)
    }

    /// A single SHORT or LONG, the way offsets, lengths and orientation are stored.
    fn number(&self, entry: Entry) -> Option<u32> {
        match (entry.kind, entry.count) {
            (3, 1) => self.u16_at(entry.at + 8).map(u32::from),
            (4 | 13, 1) => self.u32_at(entry.at + 8),
            _ => None,
        }
    }

    fn pointed(&self, entry: Entry) -> Option<IfdAt> {
        self.ifd(self.number(entry)? as usize)
    }

    fn ifd1(&self, ifd0: &IfdAt) -> Option<IfdAt> {
        self.next(ifd0).and_then(|at| self.ifd(at))
    }

    /// Where IFD1 says its JPEG thumbnail is, when that lies within the data.
    fn thumbnail(&self, ifd1: &IfdAt) -> Option<Range<usize>> {
        let (mut offset, mut length) = (None, None);
        for entry in self.entries(ifd1) {
            match entry.tag {
                THUMBNAIL_OFFSET => offset = self.number(entry),
                THUMBNAIL_LENGTH => length = self.number(entry),
                _ => {}
            }
        }
        let start = offset? as usize;
        let end = start.checked_add(length? as usize)?;
        (end > start && end <= self.data.len()).then_some(start..end)
    }

    /// What removing location must leave as it is, apart from IFD0's own table: the header,
    /// which says where IFD0 is; the tables of the first EXIF directory, of the
    /// interoperability directory it points to and of IFD1; the values stored outside the
    /// entries of all four; and the thumbnail. Values of four bytes or fewer lie in their
    /// tables.
    fn kept(&self, ifd0: &IfdAt) -> Vec<Range<usize>> {
        let exif = self
            .entries(ifd0)
            .find(|entry| entry.tag == EXIF_IFD)
            .and_then(|entry| self.pointed(entry));
        let interop = exif
            .and_then(|exif| self.entries(&exif).find(|entry| entry.tag == INTEROP_IFD))
            .and_then(|entry| self.pointed(entry));
        let ifd1 = self.ifd1(ifd0);
        let mut kept = Vec::from([HEADER]);
        kept.extend([exif, interop, ifd1].iter().flatten().map(IfdAt::span));
        for ifd in [Some(*ifd0), exif, interop, ifd1].into_iter().flatten() {
            kept.extend(
                self.entries(&ifd)
                    .filter(|entry| entry.tag != GPS_IFD)
                    .filter_map(|entry| self.value(entry))
                    .filter(|range| range.len() > 4),
            );
        }
        kept.extend(ifd1.and_then(|ifd1| self.thumbnail(&ifd1)));
        kept
    }

    /// An ASCII value up to its first NUL, without control characters, at most
    /// [`MAX_TEXT`] characters long and trimmed; None when that leaves nothing. Only the
    /// bytes those characters can take are looked at, however long the value claims to be.
    fn text(&self, entry: Entry) -> Option<String> {
        if entry.kind != 2 {
            return None;
        }
        let bytes = &self.data[self.value(entry)?];
        let bytes = &bytes[..bytes.len().min(MAX_TEXT * 4)];
        let end = bytes
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(bytes.len());
        let text: String = String::from_utf8_lossy(&bytes[..end])
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_TEXT)
            .collect();
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_string())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use proptest::prelude::*;

    /// Lays out TIFF data in either byte order, children before the directories that
    /// point to them.
    pub(crate) struct Writer {
        big_endian: bool,
        pub(crate) data: Vec<u8>,
    }

    pub(crate) type Field = (u16, u16, u32, Vec<u8>);

    impl Writer {
        pub(crate) fn new(big_endian: bool) -> Self {
            let header = if big_endian { b"MM\0*" } else { b"II*\0" };
            let mut data = header.to_vec();
            data.extend_from_slice(&[0; 4]);
            Self { big_endian, data }
        }

        pub(crate) fn u16(&self, value: u16) -> Vec<u8> {
            if self.big_endian {
                value.to_be_bytes().to_vec()
            } else {
                value.to_le_bytes().to_vec()
            }
        }

        pub(crate) fn u32(&self, value: u32) -> Vec<u8> {
            if self.big_endian {
                value.to_be_bytes().to_vec()
            } else {
                value.to_le_bytes().to_vec()
            }
        }

        pub(crate) fn raw(&mut self, bytes: &[u8]) -> u32 {
            let at = self.data.len() as u32;
            self.data.extend_from_slice(bytes);
            at
        }

        /// Appends a directory, with values over four bytes right after it.
        pub(crate) fn ifd(&mut self, fields: &[Field], next: u32) -> u32 {
            let at = self.data.len();
            let mut later = at + 2 + 12 * fields.len() + 4;
            let mut table = self.u16(fields.len() as u16);
            let mut values = Vec::new();
            for (tag, kind, count, value) in fields {
                table.extend(self.u16(*tag));
                table.extend(self.u16(*kind));
                table.extend(self.u32(*count));
                if value.len() <= 4 {
                    let mut inline = value.clone();
                    inline.resize(4, 0);
                    table.extend(inline);
                } else {
                    table.extend(self.u32(later as u32));
                    values.extend_from_slice(value);
                    later += value.len();
                }
            }
            table.extend(self.u32(next));
            self.data.extend(table);
            self.data.extend(values);
            at as u32
        }

        pub(crate) fn finish(mut self, ifd0: u32) -> Vec<u8> {
            let offset = self.u32(ifd0);
            self.data[4..8].copy_from_slice(&offset);
            self.data
        }
    }

    fn rationals(writer: &Writer, values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|&value| writer.u32(value)).collect()
    }

    /// The latitude the phone fixtures record, 41° 12.34′, as it is stored.
    pub(crate) fn latitude(big_endian: bool) -> Vec<u8> {
        rationals(&Writer::new(big_endian), &[41, 1, 1234, 100, 0, 1])
    }

    /// EXIF like a phone writes it: IFD0 with the camera, orientation 6 and pointers to
    /// an EXIF directory with the date and a GPS directory, then IFD1 for `thumbnail`.
    pub(crate) fn phone(
        big_endian: bool,
        gps: Option<Vec<Field>>,
        thumbnail: Option<&[u8]>,
    ) -> Vec<u8> {
        let mut writer = Writer::new(big_endian);
        let date = b"2024:05:01 12:30:00\0".to_vec();
        let exif = writer.ifd(&[(DATE_TAKEN, 2, 20, date)], 0);
        let mut fields = vec![
            (MAKE, 2, 6, b"Canon\0".to_vec()),
            (MODEL, 2, 13, b"Canon EOS R5\0".to_vec()),
            (ORIENTATION, 3, 1, writer.u16(6)),
            (EXIF_IFD, 4, 1, writer.u32(exif)),
        ];
        if let Some(gps) = gps {
            let at = writer.ifd(&gps, 0);
            fields.push((GPS_IFD, 4, 1, writer.u32(at)));
        }
        let ifd1 = thumbnail.map_or(0, |thumbnail| {
            let at = writer.raw(thumbnail);
            let fields = [
                (0x0103, 3, 1, writer.u16(6)),
                (THUMBNAIL_OFFSET, 4, 1, writer.u32(at)),
                (THUMBNAIL_LENGTH, 4, 1, writer.u32(thumbnail.len() as u32)),
            ];
            writer.ifd(&fields, 0)
        });
        let ifd0 = writer.ifd(&fields, ifd1);
        writer.finish(ifd0)
    }

    pub(crate) fn located(big_endian: bool) -> Vec<Field> {
        let writer = Writer::new(big_endian);
        vec![
            (GPS_VERSION, 1, 4, vec![2, 3, 0, 0]),
            (0x0001, 2, 2, b"N\0".to_vec()),
            (0x0002, 5, 3, latitude(big_endian)),
            (0x0003, 2, 2, b"E\0".to_vec()),
            (0x0004, 5, 3, rationals(&writer, &[2, 1, 1030, 100, 0, 1])),
        ]
    }

    pub(crate) const THUMBNAIL: &[u8] = b"\xFF\xD8 stands in for a small JPEG \xFF\xD9";

    /// The tags an independent EXIF reader finds.
    fn independent(data: &[u8]) -> Vec<exif::Tag> {
        let read = exif::Reader::new()
            .read_raw(data.to_vec())
            .expect("an independent reader reads the data");
        read.fields().map(|field| field.tag).collect()
    }

    fn contains(data: &[u8], part: &[u8]) -> bool {
        data.windows(part.len()).any(|window| window == part)
    }

    #[test]
    fn reads_location_camera_date_orientation_and_thumbnail_in_both_byte_orders() {
        for big_endian in [true, false] {
            let data = phone(big_endian, Some(located(big_endian)), Some(THUMBNAIL));
            let facts = read(&data).unwrap();
            assert!(facts.location);
            assert_eq!(facts.camera.as_deref(), Some("Canon EOS R5"));
            assert_eq!(facts.taken.as_deref(), Some("2024:05:01 12:30:00"));
            assert_eq!(facts.orientation, Some(6));
            assert_eq!(&data[facts.thumbnail.unwrap()], THUMBNAIL);
            assert!(independent(&data).contains(&exif::Tag::GPSLatitude));
        }
    }

    #[test]
    fn removing_location_leaves_no_gps_and_keeps_everything_else() {
        for big_endian in [true, false] {
            let mut data = phone(big_endian, Some(located(big_endian)), Some(THUMBNAIL));
            let before = read(&data).unwrap();
            let len = data.len();
            assert_eq!(remove_location(&mut data), Ok(true));
            assert_eq!(data.len(), len);
            assert_eq!(
                read(&data).unwrap(),
                ExifFacts {
                    location: false,
                    ..before.clone()
                }
            );
            assert!(!contains(&data, &latitude(big_endian)));
            let tags = independent(&data);
            assert!(tags.iter().all(|tag| tag.context() != exif::Context::Gps));
            assert!(!tags.contains(&exif::Tag::GPSInfoIFDPointer));
            assert!(tags.contains(&exif::Tag::Make));
            assert!(tags.contains(&exif::Tag::DateTimeOriginal));
            // Once removed, there is nothing left to remove.
            assert_eq!(remove_location(&mut data), Ok(false));
        }
    }

    #[test]
    fn a_gps_directory_with_only_its_version_is_no_location() {
        let gps = vec![(GPS_VERSION, 1, 4, vec![2, 3, 0, 0])];
        let data = phone(true, Some(gps), None);
        let facts = read(&data).unwrap();
        assert!(!facts.location);
        assert_eq!(facts.thumbnail, None);
        assert!(!read(&phone(true, None, None)).unwrap().location);
    }

    #[test]
    fn a_gps_directory_that_cannot_be_read_counts_as_location_and_is_not_half_removed() {
        let mut data = phone(true, Some(located(true)), None);
        // Point the GPS directory past the end of the data.
        let at = data
            .windows(2)
            .rposition(|w| w == GPS_IFD.to_be_bytes())
            .unwrap();
        data[at + 8..at + 12].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(read(&data).unwrap().location);
        let before = data.clone();
        assert_eq!(remove_location(&mut data), Err(Damaged));
        assert_eq!(data, before);
    }

    #[test]
    fn a_gps_value_outside_the_data_fails_without_changing_anything() {
        let mut gps = located(false);
        gps.push((0x0006, 5, 0x1000_0000, Vec::new()));
        let mut data = phone(false, Some(gps), None);
        let before = data.clone();
        assert!(read(&data).unwrap().location);
        assert_eq!(remove_location(&mut data), Err(Damaged));
        assert_eq!(data, before);
    }

    #[test]
    fn a_second_gps_directory_counts_as_location_and_is_not_removed_alone() {
        let mut writer = Writer::new(false);
        let first = writer.ifd(&located(false), 0);
        let second = writer.ifd(&located(false), 0);
        let fields = [
            (GPS_IFD, 4, 1, writer.u32(first)),
            (GPS_IFD, 4, 1, writer.u32(second)),
        ];
        let ifd0 = writer.ifd(&fields, 0);
        let mut data = writer.finish(ifd0);
        assert!(read(&data).unwrap().location);
        let before = data.clone();
        assert_eq!(remove_location(&mut data), Err(Damaged));
        assert_eq!(data, before);
    }

    #[test]
    fn gps_values_that_overlap_ifd0_are_not_cleared() {
        let mut writer = Writer::new(true);
        // IFD0 follows the header and holds one entry; the GPS directory follows it and
        // holds a 30-byte value that points back at IFD0.
        let gps = 8 + 2 + 12 + 4;
        let ifd0 = writer.ifd(&[(GPS_IFD, 4, 1, writer.u32(gps))], 0);
        assert_eq!(ifd0, 8);
        let value = (0x001B, 7, 30, writer.u32(8));
        assert_eq!(writer.ifd(&[value], 0), gps);
        let mut data = writer.finish(ifd0);
        assert!(read(&data).unwrap().location);
        let before = data.clone();
        assert_eq!(remove_location(&mut data), Err(Damaged));
        assert_eq!(data, before);
    }

    #[test]
    fn gps_values_that_overlap_the_thumbnail_are_not_cleared() {
        let mut writer = Writer::new(false);
        let at = writer.raw(THUMBNAIL);
        let len = THUMBNAIL.len() as u32;
        // A four-byte value is taken as the offset of the longer value.
        let gps = writer.ifd(&[(0x001B, 7, len, writer.u32(at))], 0);
        let fields = [
            (THUMBNAIL_OFFSET, 4, 1, writer.u32(at)),
            (THUMBNAIL_LENGTH, 4, 1, writer.u32(len)),
        ];
        let ifd1 = writer.ifd(&fields, 0);
        let ifd0 = writer.ifd(&[(GPS_IFD, 4, 1, writer.u32(gps))], ifd1);
        let mut data = writer.finish(ifd0);
        let facts = read(&data).unwrap();
        assert!(facts.location);
        assert_eq!(&data[facts.thumbnail.unwrap()], THUMBNAIL);
        let before = data.clone();
        assert_eq!(remove_location(&mut data), Err(Damaged));
        assert_eq!(data, before);
    }

    #[test]
    fn a_thumbnail_inside_ifd0_is_not_moved_by_removal() {
        let mut writer = Writer::new(false);
        let gps = writer.ifd(&[(0x0001, 2, 2, b"N\0".to_vec())], 0);
        let ifd1 = writer.data.len() as u32;
        // IFD1 holds two entries and nothing outside them, so IFD0 follows it at once.
        let ifd0 = ifd1 + 2 + 24 + 4;
        let thumbnail = ifd0 + 2 + 12 * 2 + 8;
        let fields = [
            (THUMBNAIL_OFFSET, 4, 1, writer.u32(thumbnail)),
            (THUMBNAIL_LENGTH, 4, 1, writer.u32(4)),
        ];
        assert_eq!(writer.ifd(&fields, 0), ifd1);
        let fields = [
            (GPS_IFD, 4, 1, writer.u32(gps)),
            (ORIENTATION, 3, 1, writer.u16(6)),
            (0xC000, 7, 4, vec![0xFF, 0xD8, 0xFF, 0xD9]),
        ];
        assert_eq!(writer.ifd(&fields, ifd1), ifd0);
        let mut data = writer.finish(ifd0);
        let facts = read(&data).unwrap();
        assert!(facts.location);
        assert_eq!(&data[facts.thumbnail.unwrap()], b"\xFF\xD8\xFF\xD9");
        let before = data.clone();
        assert_eq!(remove_location(&mut data), Err(Damaged));
        assert_eq!(data, before);
    }

    #[test]
    fn gps_values_that_overlap_the_header_are_not_cleared() {
        let mut writer = Writer::new(false);
        // An empty directory clearing could make the header point to instead of IFD0.
        assert_eq!(writer.ifd(&[], 0), 8);
        // A five-byte value from offset 5, across the header's offset of IFD0.
        let gps = writer.ifd(&[(0x0001, 2, 5, writer.u32(5))], 0);
        let fields = [
            (MAKE, 2, 4, b"Cam\0".to_vec()),
            (GPS_IFD, 4, 1, writer.u32(gps)),
        ];
        // IFD0 at 0x108: clearing its offset's upper bytes would leave 8.
        let padding = 0x108 - writer.data.len();
        writer.raw(&vec![0; padding]);
        let ifd0 = writer.ifd(&fields, 0);
        assert_eq!(ifd0, 0x108);
        let mut data = writer.finish(ifd0);
        assert_eq!(read(&data).unwrap().camera.as_deref(), Some("Cam"));
        let before = data.clone();
        assert_eq!(remove_location(&mut data), Err(Damaged));
        assert_eq!(data, before);
    }

    #[test]
    fn gps_values_that_overlap_the_interoperability_directory_are_not_cleared() {
        let mut writer = Writer::new(true);
        let interop = writer.ifd(&[(0x0001, 2, 4, b"R98\0".to_vec())], 0);
        let exif = writer.ifd(&[(INTEROP_IFD, 4, 1, writer.u32(interop))], 0);
        // An 18-byte value covering the whole interoperability directory.
        let gps = writer.ifd(&[(0x001B, 7, 18, writer.u32(interop))], 0);
        let fields = [
            (EXIF_IFD, 4, 1, writer.u32(exif)),
            (GPS_IFD, 4, 1, writer.u32(gps)),
        ];
        let ifd0 = writer.ifd(&fields, 0);
        let mut data = writer.finish(ifd0);
        let before = data.clone();
        assert!(read(&data).unwrap().location);
        assert_eq!(remove_location(&mut data), Err(Damaged));
        assert_eq!(data, before);
    }

    #[test]
    fn a_value_many_gps_entries_share_is_cleared_once() {
        // The GPS directory at its largest, every entry pointing to the same 1 MiB value:
        // clearing it once per entry would write tens of gigabytes.
        let mut writer = Writer::new(true);
        let count = usize::from(u16::MAX);
        let value = 8 + 2 + 12 * count as u32 + 4;
        let fields = vec![(0x001B, 7, 1 << 20, writer.u32(value)); count];
        let gps = writer.ifd(&fields, 0);
        assert_eq!(writer.raw(&vec![b'A'; 1 << 20]), value);
        let ifd0 = writer.ifd(&[(GPS_IFD, 4, 1, writer.u32(gps))], 0);
        let mut data = writer.finish(ifd0);
        assert_eq!(remove_location(&mut data), Ok(true));
        let value = value as usize;
        assert!(data[value..value + (1 << 20)].iter().all(|&byte| byte == 0));
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)] // Lists of one range are meant.
    fn ranges_are_merged_when_they_overlap_or_touch() {
        assert_eq!(
            merged(vec![10..20, 0..4, 4..6, 12..30, 40..41, 12..13]),
            [0..6, 10..30, 40..41]
        );
        assert_eq!(merged(vec![5..9; 1000]), [5..9]);
        assert!(merged(Vec::new()).is_empty());
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)] // Lists of one range are meant.
    fn ranges_overlap_only_when_they_share_a_byte() {
        let a = [0..4, 10..20];
        assert!(!overlaps(&a, &[4..10, 20..30, 15..15]));
        assert!(overlaps(&a, &[19..21]));
        assert!(overlaps(&a, &[12..13]));
        assert!(overlaps(&[12..13], &a));
        assert!(overlaps(&a, &[10..11]));
        assert!(overlaps(&[0..100], &[50..51]));
        assert!(!overlaps(&[], &a));
    }

    #[test]
    fn long_repeated_text_is_looked_at_only_in_part() {
        // IFD0 at its largest, every entry naming the camera with the same 1 MiB value
        // that never ends: reading each whole would take tens of gigabytes of work.
        let mut writer = Writer::new(true);
        let count = usize::from(u16::MAX);
        let text = 8 + 2 + 12 * count as u32 + 4;
        let fields = vec![(MAKE, 2, 1 << 20, writer.u32(text)); count];
        let ifd0 = writer.ifd(&fields, 0);
        assert_eq!(writer.raw(&vec![b'A'; 1 << 20]), text);
        let data = writer.finish(ifd0);
        assert_eq!(read(&data).unwrap().camera, Some("A".repeat(MAX_TEXT)));
    }

    #[test]
    fn only_the_first_value_of_a_text_tag_is_read() {
        let mut writer = Writer::new(false);
        let fields = [
            (MAKE, 2, 1, b"\0".to_vec()),
            (MAKE, 2, 6, b"Canon\0".to_vec()),
        ];
        let ifd0 = writer.ifd(&fields, 0);
        assert_eq!(read(&writer.finish(ifd0)).unwrap().camera, None);
    }

    #[test]
    fn repeated_pointers_are_read_once() {
        // IFD0 at its largest, every entry pointing back to IFD0 itself: reading each
        // pointed directory again would take billions of steps.
        for tag in [EXIF_IFD, GPS_IFD] {
            let mut writer = Writer::new(false);
            let fields = vec![(tag, 4, 1, writer.u32(8)); usize::from(u16::MAX)];
            let ifd0 = writer.ifd(&fields, 0);
            assert_eq!(ifd0, 8);
            let mut data = writer.finish(ifd0);
            assert_eq!(read(&data).unwrap().location, tag == GPS_IFD);
            let expected = if tag == GPS_IFD {
                Err(Damaged)
            } else {
                Ok(false)
            };
            assert_eq!(remove_location(&mut data), expected);
        }
    }

    #[test]
    fn orientation_only_holds_nothing_but_the_orientation() {
        let data = orientation_only(Some(6)).unwrap();
        assert_eq!(independent(&data), [exif::Tag::Orientation]);
        assert_eq!(
            read(&data).unwrap(),
            ExifFacts {
                orientation: Some(6),
                ..ExifFacts::default()
            }
        );
        for upright in [None, Some(1), Some(0), Some(9)] {
            assert_eq!(orientation_only(upright), None);
        }
    }

    #[test]
    fn every_truncation_is_handled() {
        let data = phone(true, Some(located(true)), Some(THUMBNAIL));
        for len in 0..data.len() {
            let mut part = data[..len].to_vec();
            let _ = read(&part);
            if remove_location(&mut part).is_ok() {
                assert!(!read(&part).is_ok_and(|facts| facts.location), "{len}");
            }
        }
        assert_eq!(read(b"not exif"), Err(Damaged));
    }

    proptest! {
        #[test]
        fn damaged_data_never_panics_and_removal_never_leaves_location(
            big_endian in any::<bool>(),
            changes in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 0..8),
        ) {
            let mut data = phone(big_endian, Some(located(big_endian)), Some(THUMBNAIL));
            for (index, byte) in changes {
                let at = index.index(data.len());
                data[at] = byte;
            }
            let _ = read(&data);
            let before = data.clone();
            match remove_location(&mut data) {
                Ok(_) => prop_assert!(!read(&data).is_ok_and(|facts| facts.location)),
                Err(Damaged) => prop_assert_eq!(&data, &before),
            }
        }

        #[test]
        fn random_bytes_never_panic(mut data in prop::collection::vec(any::<u8>(), 0..256)) {
            let _ = read(&data);
            let _ = remove_location(&mut data);
        }
    }
}
