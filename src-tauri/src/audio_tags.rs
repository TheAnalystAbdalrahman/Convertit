//! Music tags: what a music file says its title, artist, album and cover art are (#133).
//!
//! Tags are read with `lofty`, which reads only the tag blocks and the headers it needs, and
//! never decodes the audio. Each file must be the type its name says, judged from its content
//! alone: a renamed file is refused rather than guessed at, because an edited copy will keep
//! its name. Tags larger than [`TAG_LIMIT`], such as a huge cover image, are refused with
//! their own message rather than read into memory.

// The Tags tool reaches the app in the last change of #133.
#![cfg_attr(not(test), allow(dead_code))]

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use lofty::config::{GlobalOptions, ParseOptions, ParsingMode};
use lofty::error::AllocationError;
use lofty::file::{FileType, TaggedFileExt};
use lofty::picture::{Picture, PictureType};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, Tag};
use serde::Serialize;

/// The most a file's tags may take, cover images included.
pub const TAG_LIMIT: usize = 32 * 1024 * 1024;

/// How far past an ID3v2 tag an MP3's first audio frames are looked for.
const MP3_SCAN: usize = 64 * 1024;

/// The music files tags are read and edited in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AudioFormat {
    Mp3,
    M4a,
    Flac,
    OggVorbis,
    Opus,
}

impl AudioFormat {
    /// The format a file's extension promises, if tags are edited in it.
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "mp3" => Some(Self::Mp3),
            "m4a" => Some(Self::M4a),
            "flac" => Some(Self::Flac),
            "ogg" => Some(Self::OggVorbis),
            "opus" => Some(Self::Opus),
            _ => None,
        }
    }

    /// Whether `found`, what the file's content is, is what the name promises. An `.ogg`
    /// file may hold Opus as well as Vorbis.
    fn holds(self, found: FileType) -> Option<Self> {
        match (self, found) {
            (Self::Mp3, FileType::Mpeg) => Some(Self::Mp3),
            (Self::M4a, FileType::Mp4) => Some(Self::M4a),
            (Self::Flac, FileType::Flac) => Some(Self::Flac),
            (Self::OggVorbis, FileType::Vorbis) => Some(Self::OggVorbis),
            (Self::OggVorbis | Self::Opus, FileType::Opus) => Some(Self::Opus),
            _ => None,
        }
    }
}

/// The cover image a file carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Cover {
    /// Such as `image/jpeg`, when the file says.
    pub mime: Option<String>,
    pub bytes: usize,
    /// When the image is a JPEG, PNG or WebP whose header could be read.
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// What a music file's tags say. A field the file does not set, or sets to blank, is `None`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tags {
    pub format: AudioFormat,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub track: Option<u32>,
    pub track_total: Option<u32>,
    pub year: Option<u16>,
    pub genre: Option<String>,
    /// The front cover, or the first image when none is marked as the front.
    pub cover: Option<Cover>,
    /// How many images the file carries in all.
    pub images: usize,
}

/// Why a file's tags cannot be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagError {
    /// Not a type whose tags Convertit edits.
    Unsupported,
    /// The content is not what the file's name says.
    NotItsType,
    /// It could not be opened or read, or is damaged.
    Unreadable,
    /// Its tags are larger than [`TAG_LIMIT`].
    TooLarge,
}

impl TagError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Unsupported => "Tags can be edited in MP3, M4A, FLAC, OGG and OPUS files.",
            Self::NotItsType => "This file is not the type its name says.",
            Self::Unreadable => "This file could not be read. It may be damaged.",
            Self::TooLarge => "This file's tags, with their cover images, are over 32 MB.",
        }
    }
}

/// Reads the tags of the music file at `path`.
pub fn read_tags(path: &Path) -> Result<Tags, TagError> {
    let named = AudioFormat::from_path(path).ok_or(TagError::Unsupported)?;
    let mut file = File::open(path).map_err(|_| TagError::Unreadable)?;
    read_from(&mut file, named)
}

/// The image the reader shows as the cover of the music file at `path`, as the file holds
/// it, or `None` when it has none.
pub fn read_cover(path: &Path) -> Result<Option<Vec<u8>>, TagError> {
    let named = AudioFormat::from_path(path).ok_or(TagError::Unsupported)?;
    let mut file = File::open(path).map_err(|_| TagError::Unreadable)?;
    let (_, tagged) = read_tagged(&mut file, named)?;
    let (front, _) = shown_pictures(&in_order(&tagged));
    Ok(front.map(|picture| picture.data().to_vec()))
}

/// Reads the tags of `file`, whose name says it holds `named`.
fn read_from(file: &mut File, named: AudioFormat) -> Result<Tags, TagError> {
    let (format, tagged) = read_tagged(file, named)?;
    Ok(from_tags(format, &in_order(&tagged)))
}

/// Reads `file`, whose name says it holds `named`, as the format it holds.
fn read_tagged(
    file: &mut File,
    named: AudioFormat,
) -> Result<(AudioFormat, lofty::file::TaggedFile), TagError> {
    let (format, options) = check_format(file, named)?;
    let file = Probe::new(BufReader::new(file))
        .options(options)
        .guess_file_type()
        .map_err(|_| TagError::Unreadable)?
        .read()
        .map_err(|error| {
            if caused_by_allocation(&error) {
                TagError::TooLarge
            } else {
                TagError::Unreadable
            }
        })?;
    Ok((format, file))
}

/// The tags of `file`: the format's main tag first, such as ID3v2 in an MP3, so that an older
/// one, such as ID3v1, fills in only what it does not say.
fn in_order(file: &lofty::file::TaggedFile) -> Vec<&Tag> {
    let primary = file.primary_tag_type();
    let mut tags: Vec<&Tag> = file.tags().iter().collect();
    tags.sort_by_key(|tag| tag.tag_type() != primary);
    tags
}

/// The picture shown as the cover, and the images it is among: those of the first tag that
/// has any. The cover is the front cover, or the first image when none is marked as the front.
fn shown_pictures<'a>(tags: &[&'a Tag]) -> (Option<&'a Picture>, &'a [Picture]) {
    let pictures = tags
        .iter()
        .map(|tag| tag.pictures())
        .find(|pictures| !pictures.is_empty())
        .unwrap_or_default();
    let front = pictures
        .iter()
        .find(|picture| picture.pic_type() == PictureType::CoverFront)
        .or_else(|| pictures.first());
    (front, pictures)
}

/// Checks that `file` holds what its name says, `named`, judged from its content alone, and
/// gives the format it holds with the options to read it. Reads from the start of `file`, and
/// leaves it there.
fn check_format(
    file: &mut File,
    named: AudioFormat,
) -> Result<(AudioFormat, ParseOptions), TagError> {
    file.rewind().map_err(|_| TagError::Unreadable)?;
    if named == AudioFormat::Mp3 {
        check_mp3(file)?;
    }
    file.rewind().map_err(|_| TagError::Unreadable)?;
    // lofty's limits apply to the thread that reads.
    lofty::config::apply_global_options(GlobalOptions::new().allocation_limit(TAG_LIMIT));
    // From the content alone: a path would let lofty fall back on the extension.
    let mut options = ParseOptions::new();
    options.read_properties(false);
    options.parsing_mode(ParsingMode::BestAttempt);
    if named == AudioFormat::Mp3 {
        // As far as check_mp3 looked for the audio.
        options.max_junk_bytes(MP3_SCAN);
    }
    let found = Probe::new(BufReader::new(&mut *file))
        .options(options)
        .guess_file_type()
        .map_err(|_| TagError::Unreadable)?
        .file_type()
        .ok_or(TagError::NotItsType)?;
    let format = named.holds(found).ok_or(TagError::NotItsType)?;
    file.rewind().map_err(|_| TagError::Unreadable)?;
    Ok((format, options))
}

fn caused_by_allocation(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut source = Some(error);
    while let Some(error) = source {
        if error.is::<AllocationError>() {
            return true;
        }
        source = error.source();
    }
    false
}

/// Checks that an `.mp3` file holds MPEG audio: after any ID3v2 tag, two Layer III frame
/// headers that follow each other. One header alone is not enough, because two bytes of
/// any file, such as the start of a JPEG, can look like one.
fn check_mp3(file: &mut File) -> Result<(), TagError> {
    let mut head = [0u8; 10];
    let mut start = 0u64;
    let tagged = file.read_exact(&mut head).is_ok() && head.starts_with(b"ID3");
    if tagged {
        if head[6..10].iter().any(|byte| byte & 0x80 != 0) {
            return Err(TagError::Unreadable);
        }
        let size = head[6..10]
            .iter()
            .fold(0u64, |size, byte| (size << 7) | u64::from(*byte));
        // A footer repeats the header after the tag.
        let footer = if head[5] & 0x10 != 0 { 10 } else { 0 };
        if size > TAG_LIMIT as u64 {
            return Err(TagError::TooLarge);
        }
        start = 10 + size + footer;
    }
    let mut scan = Vec::new();
    file.seek(SeekFrom::Start(start))
        .and_then(|_| file.take(MP3_SCAN as u64).read_to_end(&mut scan))
        .map_err(|_| TagError::Unreadable)?;
    let found = (0..scan.len()).any(|at| {
        mp3_frame(&scan[at..]).is_some_and(|(length, kind)| {
            scan.get(at + length..)
                .and_then(mp3_frame)
                .is_some_and(|(_, next)| next == kind)
        })
    });
    match (found, tagged) {
        (true, _) => Ok(()),
        // Tags with no audio after them: a damaged MP3.
        (false, true) => Err(TagError::Unreadable),
        (false, false) => Err(TagError::NotItsType),
    }
}

/// The length of the MPEG Layer III frame whose header starts `bytes`, and its version and
/// sample rate bits, which the next frame shares.
fn mp3_frame(bytes: &[u8]) -> Option<(usize, u8)> {
    let [sync, b1, b2, _, ..] = *bytes else {
        return None;
    };
    // Frame sync, then Layer III.
    if sync != 0xFF || b1 & 0xE0 != 0xE0 || (b1 >> 1) & 3 != 1 {
        return None;
    }
    let version = (b1 >> 3) & 3; // 3: MPEG-1, 2: MPEG-2, 0: MPEG-2.5, 1: reserved
    let bitrate_index = usize::from(b2 >> 4);
    let rate_index = usize::from((b2 >> 2) & 3);
    if version == 1 || bitrate_index == 0 || bitrate_index == 15 || rate_index == 3 {
        return None;
    }
    const MPEG1_KBPS: [u32; 15] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ];
    const MPEG2_KBPS: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    const RATES: [u32; 3] = [44_100, 48_000, 32_000];
    let (kbps, rate, factor) = match version {
        3 => (MPEG1_KBPS[bitrate_index], RATES[rate_index], 144_000),
        2 => (MPEG2_KBPS[bitrate_index], RATES[rate_index] / 2, 72_000),
        _ => (MPEG2_KBPS[bitrate_index], RATES[rate_index] / 4, 72_000),
    };
    let padding = u32::from((b2 >> 1) & 1);
    let length = usize::try_from(factor * kbps / rate + padding).ok()?;
    Some((length, (b1 & 0x18) | ((b2 & 0x0C) >> 2)))
}

fn empty(format: AudioFormat) -> Tags {
    from_tags(format, &[])
}

/// What `tags` say, each field from the first tag that sets it.
fn from_tags(format: AudioFormat, tags: &[&Tag]) -> Tags {
    let first = |get: &dyn Fn(&Tag) -> Option<String>| tags.iter().find_map(|tag| get(tag));
    let text = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let number = |get: &dyn Fn(&Tag) -> Option<u32>| tags.iter().find_map(|tag| get(tag));
    let (front, pictures) = shown_pictures(tags);
    Tags {
        format,
        title: first(&|tag| text(tag.title().as_deref())),
        artist: first(&|tag| text(tag.artist().as_deref())),
        album: first(&|tag| text(tag.album().as_deref())),
        album_artist: first(&|tag| text(tag.get_string(ItemKey::AlbumArtist))),
        track: number(&|tag| tag.track()),
        track_total: number(&|tag| tag.track_total()),
        // "0000" is a placeholder, not a year.
        year: tags
            .iter()
            .find_map(|tag| tag.date().map(|date| date.year).filter(|year| *year > 0)),
        genre: first(&|tag| text(tag.genre().as_deref())),
        cover: front.map(cover),
        images: pictures.len(),
    }
}

fn cover(picture: &Picture) -> Cover {
    let size = image::ImageReader::new(std::io::Cursor::new(picture.data()))
        .with_guessed_format()
        .ok()
        .and_then(|reader| reader.into_dimensions().ok())
        .filter(|(width, height)| *width > 0 && *height > 0);
    Cover {
        mime: picture.mime_type().map(|mime| mime.as_str().to_owned()),
        bytes: picture.data().len(),
        width: size.map(|(width, _)| width),
        height: size.map(|(_, height)| height),
    }
}

pub mod write;

#[cfg(test)]
mod tests;
