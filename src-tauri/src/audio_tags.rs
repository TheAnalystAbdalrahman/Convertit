//! Music tags: what a music file says its title, artist, album and cover art are (#133).
//!
//! Tags are read with `lofty`, which reads only the tag blocks and the headers it needs, and
//! never decodes the audio. Each file must be the type its name says: a renamed file is
//! refused rather than guessed at, because an edited copy will keep its name.

// The Tags tool reaches the app in the last change of #133.
#![cfg_attr(not(test), allow(dead_code))]

use std::path::Path;

use lofty::config::{ParseOptions, ParsingMode};
use lofty::file::{FileType, TaggedFileExt};
use lofty::picture::{Picture, PictureInformation, PictureType};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, Tag};
use serde::Serialize;

/// The music files tags are read and edited in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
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
    /// When the image's header could be read.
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
}

impl TagError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Unsupported => "Tags can be edited in MP3, M4A, FLAC, OGG and OPUS files.",
            Self::NotItsType => "This file is not the type its name says.",
            Self::Unreadable => "This file could not be read. It may be damaged.",
        }
    }
}

/// Reads the tags of the music file at `path`.
pub fn read_tags(path: &Path) -> Result<Tags, TagError> {
    let named = AudioFormat::from_path(path).ok_or(TagError::Unsupported)?;
    let file = Probe::open(path)
        .map_err(|_| TagError::Unreadable)?
        .options(
            ParseOptions::new()
                .read_properties(false)
                .parsing_mode(ParsingMode::BestAttempt),
        )
        .guess_file_type()
        .map_err(|_| TagError::Unreadable)?;
    let found = file.file_type().ok_or(TagError::NotItsType)?;
    let format = named.holds(found).ok_or(TagError::NotItsType)?;
    let file = file.read().map_err(|_| TagError::Unreadable)?;
    let tag = file.primary_tag().or_else(|| file.first_tag());
    Ok(tag.map_or_else(|| empty(format), |tag| from_tag(format, tag)))
}

fn empty(format: AudioFormat) -> Tags {
    Tags {
        format,
        title: None,
        artist: None,
        album: None,
        album_artist: None,
        track: None,
        track_total: None,
        year: None,
        genre: None,
        cover: None,
        images: 0,
    }
}

fn from_tag(format: AudioFormat, tag: &Tag) -> Tags {
    let text = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let pictures = tag.pictures();
    let front = pictures
        .iter()
        .find(|picture| picture.pic_type() == PictureType::CoverFront)
        .or_else(|| pictures.first());
    Tags {
        format,
        title: text(tag.title().as_deref()),
        artist: text(tag.artist().as_deref()),
        album: text(tag.album().as_deref()),
        album_artist: text(tag.get_string(ItemKey::AlbumArtist)),
        track: tag.track(),
        track_total: tag.track_total(),
        year: tag.date().map(|date| date.year),
        genre: text(tag.genre().as_deref()),
        cover: front.map(cover),
        images: pictures.len(),
    }
}

fn cover(picture: &Picture) -> Cover {
    let size = PictureInformation::from_picture(picture).ok();
    Cover {
        mime: picture.mime_type().map(|mime| mime.as_str().to_owned()),
        bytes: picture.data().len(),
        width: size.as_ref().map(|size| size.width),
        height: size.as_ref().map(|size| size.height),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../fixtures/tags")
            .join(name)
    }

    #[test]
    fn tags_written_by_ffmpeg_are_read_in_every_format() {
        for (name, format, cover) in [
            ("v24.mp3", AudioFormat::Mp3, Some("image/png")),
            ("v23.mp3", AudioFormat::Mp3, Some("image/png")),
            ("aac.m4a", AudioFormat::M4a, Some("image/jpeg")),
            ("tone.flac", AudioFormat::Flac, Some("image/png")),
            ("vorbis.ogg", AudioFormat::OggVorbis, None),
            ("tone.opus", AudioFormat::Opus, None),
        ] {
            let tags = read_tags(&fixture(name)).unwrap_or_else(|e| panic!("{name}: {e:?}"));
            let expected = Tags {
                format,
                title: Some("Song ü 音".into()),
                artist: Some("فرقة الموسيقى".into()),
                album: Some("Album".into()),
                album_artist: Some("Various".into()),
                track: Some(3),
                track_total: Some(12),
                year: Some(2024),
                genre: Some("Jazz".into()),
                cover: cover.map(|mime| Cover {
                    mime: Some(mime.into()),
                    bytes: tags.cover.as_ref().map_or(0, |cover| cover.bytes),
                    width: Some(16),
                    height: Some(8),
                }),
                images: usize::from(cover.is_some()),
            };
            assert_eq!(tags, expected, "{name}");
            if let Some(cover) = &tags.cover {
                assert!(cover.bytes > 0, "{name}");
            }
        }
    }

    #[test]
    fn a_file_without_tags_has_no_fields() {
        assert_eq!(
            read_tags(&fixture("untagged.mp3")),
            Ok(empty(AudioFormat::Mp3))
        );
    }

    #[test]
    fn unsupported_renamed_and_damaged_files_are_refused() {
        let dir = std::env::temp_dir().join(format!("convertit-tags-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let copy = |from: &str, to: &str| {
            let path = dir.join(to);
            std::fs::copy(fixture(from), &path).unwrap();
            path
        };
        let write = |to: &str, bytes: &[u8]| {
            let path = dir.join(to);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        assert_eq!(
            read_tags(&copy("tone.flac", "tone.wav")),
            Err(TagError::Unsupported)
        );
        assert_eq!(
            read_tags(Path::new("no-extension")),
            Err(TagError::Unsupported)
        );
        // An Opus file named .ogg is fine; a FLAC file named .mp3 is not.
        assert_eq!(
            read_tags(&copy("tone.opus", "opus.ogg")).map(|tags| tags.format),
            Ok(AudioFormat::Opus)
        );
        assert_eq!(
            read_tags(&copy("tone.flac", "flac.mp3")),
            Err(TagError::NotItsType)
        );
        assert_eq!(
            read_tags(&copy("vorbis.ogg", "vorbis.opus")),
            Err(TagError::NotItsType)
        );
        assert_eq!(
            read_tags(&copy("v24.mp3", "mp3.m4a")),
            Err(TagError::NotItsType)
        );
        // A FLAC file cut short inside its metadata, and a file of nothing.
        let flac = std::fs::read(fixture("tone.flac")).unwrap();
        assert_eq!(
            read_tags(&write("short.flac", &flac[..60])),
            Err(TagError::Unreadable)
        );
        assert!(read_tags(&write("empty.m4a", b"")).is_err());
        assert_eq!(
            read_tags(&dir.join("missing.mp3")),
            Err(TagError::Unreadable)
        );
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            TagError::NotItsType.message(),
            "This file is not the type its name says."
        );
    }
}
