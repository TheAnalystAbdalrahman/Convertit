use super::*;
use std::fs;
use std::io::Cursor;
use std::path::PathBuf;

use lofty::config::WriteOptions;
use lofty::picture::MimeType;
use lofty::tag::{TagExt, TagType};

use crate::pdf_info::test_pdf::TempDir;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../fixtures/tags")
        .join(name)
}

fn copy(dir: &TempDir, from: &str, to: &str) -> PathBuf {
    let path = dir.0.join(to);
    fs::copy(fixture(from), &path).unwrap();
    path
}

fn write(dir: &TempDir, to: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.0.join(to);
    fs::write(&path, bytes).unwrap();
    path
}

/// A 16 x 8 image in `format`.
fn image(format: image::ImageFormat) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    image::RgbImage::new(16, 8)
        .write_to(&mut bytes, format)
        .unwrap();
    bytes.into_inner()
}

fn picture(kind: PictureType, mime: MimeType, data: Vec<u8>) -> Picture {
    Picture::unchecked(data)
        .pic_type(kind)
        .mime_type(mime)
        .build()
}

/// Replaces the tag of `kind` in the file at `path` with `tag`'s contents.
fn save(path: &Path, kind: TagType, fill: impl FnOnce(&mut Tag)) {
    let mut tag = Tag::new(kind);
    fill(&mut tag);
    tag.save_to_path(path, WriteOptions::default()).unwrap();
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
    // FFmpeg still writes an ID3v2 tag naming itself as the encoder.
    assert_eq!(
        read_tags(&fixture("untagged.mp3")),
        Ok(empty(AudioFormat::Mp3))
    );
}

#[test]
fn id3v2_is_read_before_id3v1_and_id3v1_fills_what_it_lacks() {
    let dir = TempDir::new("tags-id3");
    let both = copy(&dir, "untagged.mp3", "both.mp3");
    save(&both, TagType::Id3v1, |tag| {
        tag.set_title("Old".into());
        tag.set_album("Album".into());
    });
    save(&both, TagType::Id3v2, |tag| tag.set_title("New".into()));
    let tags = read_tags(&both).unwrap();
    assert_eq!(tags.title.as_deref(), Some("New"));
    assert_eq!(tags.album.as_deref(), Some("Album"));
    let old = copy(&dir, "untagged.mp3", "old.mp3");
    save(&old, TagType::Id3v1, |tag| {
        tag.set_title("Old".into());
        tag.set_artist("Band".into());
    });
    let tags = read_tags(&old).unwrap();
    assert_eq!(tags.title.as_deref(), Some("Old"));
    assert_eq!(tags.artist.as_deref(), Some("Band"));
}

#[test]
fn the_front_cover_is_chosen_and_blank_or_placeholder_fields_are_none() {
    let dir = TempDir::new("tags-covers");
    let path = copy(&dir, "untagged.mp3", "covers.mp3");
    let jpeg = image(image::ImageFormat::Jpeg);
    let jpeg_bytes = jpeg.len();
    save(&path, TagType::Id3v2, |tag| {
        tag.insert_text(ItemKey::TrackTitle, "   ".into());
        tag.insert_text(ItemKey::Genre, "(17)".into());
        tag.insert_text(ItemKey::RecordingDate, "0000".into());
        tag.push_picture(picture(
            PictureType::CoverBack,
            MimeType::Png,
            image(image::ImageFormat::Png),
        ));
        tag.push_picture(picture(PictureType::CoverFront, MimeType::Jpeg, jpeg));
        tag.push_picture(picture(
            PictureType::Artist,
            MimeType::Gif,
            b"GIF89a".to_vec(),
        ));
    });
    let tags = read_tags(&path).unwrap();
    assert_eq!(tags.title, None);
    assert_eq!(tags.year, None);
    assert_eq!(tags.genre.as_deref(), Some("Rock"));
    assert_eq!(tags.images, 3);
    assert_eq!(
        tags.cover,
        Some(Cover {
            mime: Some("image/jpeg".into()),
            bytes: jpeg_bytes,
            width: Some(16),
            height: Some(8),
        })
    );

    // With no front cover, the first image; one that cannot be measured has no size.
    let gif = copy(&dir, "untagged.mp3", "gif.mp3");
    save(&gif, TagType::Id3v2, |tag| {
        tag.push_picture(picture(
            PictureType::Other,
            MimeType::Gif,
            b"GIF89a....".to_vec(),
        ));
        tag.push_picture(picture(
            PictureType::Other,
            MimeType::Png,
            image(image::ImageFormat::Png),
        ));
    });
    let cover = read_tags(&gif).unwrap().cover.unwrap();
    assert_eq!(cover.mime.as_deref(), Some("image/gif"));
    assert_eq!((cover.width, cover.height), (None, None));
}

#[test]
fn ogg_cover_images_are_read() {
    let dir = TempDir::new("tags-ogg");
    for (name, format) in [
        ("vorbis.ogg", AudioFormat::OggVorbis),
        ("tone.opus", AudioFormat::Opus),
    ] {
        let path = copy(&dir, name, name);
        save(&path, TagType::VorbisComments, |tag| {
            tag.set_album("Ü".into());
            tag.push_picture(picture(
                PictureType::CoverFront,
                MimeType::Png,
                image(image::ImageFormat::Png),
            ));
        });
        let tags = read_tags(&path).unwrap();
        assert_eq!(tags.format, format);
        assert_eq!(tags.album.as_deref(), Some("Ü"));
        let cover = tags.cover.unwrap();
        assert_eq!((cover.width, cover.height), (Some(16), Some(8)), "{name}");
    }
}

#[test]
fn files_that_are_not_what_their_name_says_are_refused() {
    let dir = TempDir::new("tags-renamed");
    assert_eq!(
        read_tags(&copy(&dir, "tone.flac", "tone.wav")),
        Err(TagError::Unsupported)
    );
    assert_eq!(
        read_tags(Path::new("no-extension")),
        Err(TagError::Unsupported)
    );
    // An Opus file named .ogg is fine; a FLAC file named .mp3 is not.
    assert_eq!(
        read_tags(&copy(&dir, "tone.opus", "opus.ogg")).map(|tags| tags.format),
        Ok(AudioFormat::Opus)
    );
    for (from, to) in [
        ("tone.flac", "flac.mp3"),
        ("vorbis.ogg", "vorbis.opus"),
        ("v24.mp3", "mp3.m4a"),
        ("aac.m4a", "m4a.flac"),
    ] {
        assert_eq!(
            read_tags(&copy(&dir, from, to)),
            Err(TagError::NotItsType),
            "{to}"
        );
    }
    // Other files, whatever they are named. A JPEG starts with bytes that look like an
    // MPEG frame header.
    let text = "This is not music.\n".repeat(200);
    let png = image(image::ImageFormat::Png);
    let jpeg = image(image::ImageFormat::Jpeg);
    for ext in ["mp3", "m4a", "flac", "ogg", "opus"] {
        for (kind, bytes) in [("text", text.as_bytes()), ("png", &png), ("jpeg", &jpeg)] {
            let name = format!("{kind}.{ext}");
            assert_eq!(
                read_tags(&write(&dir, &name, bytes)),
                Err(TagError::NotItsType),
                "{name}"
            );
        }
    }
}

#[test]
fn damaged_and_missing_files_are_refused() {
    let dir = TempDir::new("tags-damaged");
    // An MP3 cut off after its tags.
    let mp3 = fs::read(fixture("v24.mp3")).unwrap();
    let tag_end = 10
        + mp3[6..10]
            .iter()
            .fold(0usize, |size, byte| (size << 7) | usize::from(*byte));
    assert_eq!(
        read_tags(&write(&dir, "cut.mp3", &mp3[..tag_end])),
        Err(TagError::Unreadable)
    );
    // Files cut short inside their metadata.
    for (name, keep) in [
        ("tone.flac", 60),
        ("aac.m4a", 200),
        ("vorbis.ogg", 100),
        ("tone.opus", 60),
    ] {
        let bytes = fs::read(fixture(name)).unwrap();
        assert_eq!(
            read_tags(&write(&dir, &format!("cut-{name}"), &bytes[..keep])),
            Err(TagError::Unreadable),
            "{name}"
        );
    }
    assert_eq!(
        read_tags(&write(&dir, "empty.m4a", b"")),
        Err(TagError::NotItsType)
    );
    assert_eq!(
        read_tags(&dir.0.join("missing.mp3")),
        Err(TagError::Unreadable)
    );
    assert_eq!(
        TagError::Unreadable.message(),
        "This file could not be read. It may be damaged."
    );
}

#[test]
fn tags_over_the_limit_are_refused_as_too_large() {
    let dir = TempDir::new("tags-large");
    // An ID3v2 header that claims more than the limit, which is refused before reading on.
    let mut header = b"ID3\x04\x00\x00".to_vec();
    let size = TAG_LIMIT + 1;
    header.extend((0..4).rev().map(|i| ((size >> (7 * i)) & 0x7F) as u8));
    assert_eq!(
        read_tags(&write(&dir, "huge.mp3", &header)),
        Err(TagError::TooLarge)
    );
    // An M4A whose cover image is over the limit.
    let m4a = copy(&dir, "aac.m4a", "huge.m4a");
    save(&m4a, TagType::Mp4Ilst, |tag| {
        tag.push_picture(picture(
            PictureType::CoverFront,
            MimeType::Png,
            vec![0; TAG_LIMIT + 1],
        ));
    });
    assert_eq!(read_tags(&m4a), Err(TagError::TooLarge));
}

#[test]
fn mp3_frames_are_measured_from_their_headers() {
    // MPEG-1 Layer III, 128 kbit/s, 44.1 kHz: 417 bytes, 418 with padding.
    assert_eq!(mp3_frame(&[0xFF, 0xFB, 0x90, 0x00]).map(|f| f.0), Some(417));
    assert_eq!(mp3_frame(&[0xFF, 0xFB, 0x92, 0x00]).map(|f| f.0), Some(418));
    // MPEG-2 Layer III, 32 kbit/s, 22.05 kHz: 104 bytes.
    assert_eq!(mp3_frame(&[0xFF, 0xF3, 0x40, 0x00]).map(|f| f.0), Some(104));
    // Free or bad bitrate, reserved rate or version, other layers, no sync.
    for header in [
        [0xFF, 0xFB, 0x00, 0x00],
        [0xFF, 0xFB, 0xF0, 0x00],
        [0xFF, 0xFB, 0x9C, 0x00],
        [0xFF, 0xEB, 0x90, 0x00],
        [0xFF, 0xFD, 0x90, 0x00],
        [0xFF, 0xD8, 0xFF, 0xE0],
        [0x00, 0xFB, 0x90, 0x00],
    ] {
        assert_eq!(mp3_frame(&header), None, "{header:02X?}");
    }
    assert_eq!(mp3_frame(&[0xFF, 0xFB]), None);
    assert_eq!(mp3_frame(&[0xFF, 0xFB, 0x90]), None);
    // Version and sample rate stay apart: MPEG-1 at 32 kHz is not MPEG-1 at 44.1 kHz,
    // nor MPEG-2 at 16 kHz.
    let kind = |header: [u8; 4]| mp3_frame(&header).map(|f| f.1);
    assert_ne!(kind([0xFF, 0xFB, 0x90, 0]), kind([0xFF, 0xFB, 0x98, 0]));
    assert_ne!(kind([0xFF, 0xFB, 0x98, 0]), kind([0xFF, 0xF3, 0x48, 0]));
}

#[test]
fn an_mp3_with_padding_before_its_audio_is_read() {
    let dir = TempDir::new("tags-padding");
    // 4 KiB of zeros between the ID3v2 tag and the first frame, as some taggers leave.
    let mp3 = fs::read(fixture("v24.mp3")).unwrap();
    let tag_end = 10
        + mp3[6..10]
            .iter()
            .fold(0usize, |size, byte| (size << 7) | usize::from(*byte));
    let mut padded = mp3[..tag_end].to_vec();
    padded.extend(std::iter::repeat_n(0, 4096));
    padded.extend(&mp3[tag_end..]);
    let tags = read_tags(&write(&dir, "padded.mp3", &padded)).unwrap();
    assert_eq!(tags.title.as_deref(), Some("Song ü 音"));
}
