use super::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use crate::audio_tags::read_tags;
use crate::pdf_info::test_pdf::TempDir;
use lofty::ape::{ApeItem, ApeTag};
use lofty::config::ParseOptions;
use lofty::file::TaggedFileExt;
use lofty::id3::v1::Id3v1Tag;
use lofty::tag::{ItemValue, TagExt, TagType};

fn copy(dir: &TempDir, from: &str, to: &str) -> PathBuf {
    let path = dir.0.join(to);
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../fixtures/tags")
            .join(from),
        &path,
    )
    .unwrap();
    path
}

fn set(text: &str) -> Change<String> {
    Change::Set(text.to_owned())
}

fn clear_all() -> TagEdit {
    TagEdit {
        title: Change::Clear,
        artist: Change::Clear,
        album: Change::Clear,
        album_artist: Change::Clear,
        track: Change::Clear,
        year: Change::Clear,
        genre: Change::Clear,
    }
}

const FIXTURES: [(&str, AudioFormat); 6] = [
    ("v24.mp3", AudioFormat::Mp3),
    ("v23.mp3", AudioFormat::Mp3),
    ("aac.m4a", AudioFormat::M4a),
    ("tone.flac", AudioFormat::Flac),
    ("vorbis.ogg", AudioFormat::OggVorbis),
    ("tone.opus", AudioFormat::Opus),
];

/// The audio data of a file, without its tags: what an edit must leave byte for byte.
fn audio(path: &Path, format: AudioFormat) -> Vec<u8> {
    let bytes = fs::read(path).unwrap();
    match format {
        AudioFormat::Mp3 => {
            let mut start = 0;
            if bytes.starts_with(b"ID3") {
                let size = bytes[6..10]
                    .iter()
                    .fold(0usize, |size, byte| (size << 7) | usize::from(*byte));
                start = 10 + size + if bytes[5] & 0x10 != 0 { 10 } else { 0 };
            }
            // The audio ends where the first trailing tag starts.
            let mut end = bytes.len();
            if end >= 128 && &bytes[end - 128..end - 125] == b"TAG" {
                end -= 128;
            }
            // An APE tag before that ends in a 32-byte footer. Its size counts the items
            // and the footer; a header, when the flags say there is one, is 32 more.
            if end >= 32 && &bytes[end - 32..end - 24] == b"APETAGEX" {
                let footer = &bytes[end - 32..end];
                let size = u32::from_le_bytes(footer[12..16].try_into().unwrap()) as usize;
                let flags = u32::from_le_bytes(footer[20..24].try_into().unwrap());
                end -= size + if flags & 0x8000_0000 != 0 { 32 } else { 0 };
            }
            bytes[start..end].to_vec()
        }
        AudioFormat::Flac => {
            assert!(bytes.starts_with(b"fLaC"));
            let mut at = 4;
            loop {
                let last = bytes[at] & 0x80 != 0;
                let length = usize::from(bytes[at + 1]) << 16
                    | usize::from(bytes[at + 2]) << 8
                    | usize::from(bytes[at + 3]);
                at += 4 + length;
                if last {
                    break bytes[at..].to_vec();
                }
            }
        }
        AudioFormat::M4a => {
            let mut at = 0;
            loop {
                let size = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
                assert!(size >= 8, "only plain boxes are expected in the fixtures");
                if &bytes[at + 4..at + 8] == b"mdat" {
                    break bytes[at + 8..at + size].to_vec();
                }
                at += size;
            }
        }
        // The payload of every page after the headers, whose granule position is 0.
        AudioFormat::OggVorbis | AudioFormat::Opus => {
            let mut at = 0;
            let mut data = Vec::new();
            while at < bytes.len() {
                assert_eq!(&bytes[at..at + 4], b"OggS");
                let granule = u64::from_le_bytes(bytes[at + 6..at + 14].try_into().unwrap());
                let segments = usize::from(bytes[at + 26]);
                let table = &bytes[at + 27..at + 27 + segments];
                let length: usize = table.iter().map(|lace| usize::from(*lace)).sum();
                let body = at + 27 + segments;
                if granule != 0 {
                    data.extend_from_slice(&bytes[body..body + length]);
                }
                at = body + length;
            }
            assert!(!data.is_empty());
            data
        }
    }
}

#[test]
fn every_format_keeps_its_audio_and_reads_the_edit_back() {
    let dir = TempDir::new("tags-write");
    for (name, format) in FIXTURES {
        let path = copy(&dir, name, name);
        let before = read_tags(&path).unwrap();
        let sound = audio(&path, format);
        let change = TagEdit {
            title: set("  عنوان جديد  "),
            artist: set("Ārtist ü 音"),
            album: Change::Clear,
            album_artist: set(" "),
            track: Change::Set(7),
            year: Change::Set(1999),
            genre: Change::Keep,
        };
        edit(&path, format, &change).unwrap_or_else(|error| panic!("{name}: {error:?}"));
        let after = read_tags(&path).unwrap();
        assert_eq!(after.title.as_deref(), Some("عنوان جديد"), "{name}");
        assert_eq!(after.artist.as_deref(), Some("Ārtist ü 音"), "{name}");
        assert_eq!(after.album, None, "{name}");
        assert_eq!(after.album_artist, None, "{name}");
        assert_eq!(after.track, Some(7), "{name}");
        // The total is kept when only the number changes.
        assert_eq!(after.track_total, before.track_total, "{name}");
        assert_eq!(after.year, Some(1999), "{name}");
        assert_eq!(after.genre.as_deref(), Some("Jazz"), "{name}");
        assert_eq!(after.cover, before.cover, "{name}");
        assert_eq!(after.images, before.images, "{name}");
        assert_eq!(audio(&path, format), sound, "{name}: the audio changed");
    }
}

#[test]
fn an_empty_edit_changes_no_field() {
    let dir = TempDir::new("tags-keep");
    for (name, format) in FIXTURES {
        let path = copy(&dir, name, name);
        let before = read_tags(&path).unwrap();
        edit(&path, format, &TagEdit::default()).unwrap();
        assert_eq!(read_tags(&path).unwrap(), before, "{name}");
    }
}

#[test]
fn clearing_every_field_leaves_none() {
    let dir = TempDir::new("tags-clear");
    for (name, format) in FIXTURES {
        let path = copy(&dir, name, name);
        edit(&path, format, &clear_all()).unwrap();
        let after = read_tags(&path).unwrap();
        assert_eq!(
            (after.title, after.artist, after.album, after.album_artist),
            (None, None, None, None),
            "{name}"
        );
        assert_eq!(
            (after.track, after.track_total, after.year),
            (None, None, None),
            "{name}"
        );
        assert_eq!(after.genre, None, "{name}");
    }
}

/// A file whose only tag field is the one set and then cleared: nothing is left to keep the
/// tag from being empty.
#[test]
fn clearing_the_only_field_of_a_bare_file_leaves_it_bare() {
    let dir = TempDir::new("tags-bare");
    for (name, format) in FIXTURES {
        let path = copy(&dir, name, name);
        let tags: Vec<TagType> = lofty::read_from_path(&path)
            .unwrap()
            .tags()
            .iter()
            .map(|tag| tag.tag_type())
            .collect();
        for kind in tags {
            kind.remove_from_path(&path, WriteOptions::default())
                .unwrap();
        }
        let sound = audio(&path, format);
        let only = TagEdit {
            title: set("Only"),
            ..TagEdit::default()
        };
        edit(&path, format, &only).unwrap_or_else(|error| panic!("{name}: {error:?}"));
        assert_eq!(read_tags(&path).unwrap().title.as_deref(), Some("Only"));
        edit(&path, format, &clear_all()).unwrap();
        let after = read_tags(&path).unwrap();
        assert_eq!(after, super::super::empty(after.format), "{name}");
        assert_eq!(audio(&path, format), sound, "{name}: the audio changed");
    }
}

#[test]
fn an_id3v23_tag_stays_23_and_holds_arabic() {
    let dir = TempDir::new("tags-v23");
    let path = copy(&dir, "v23.mp3", "song.mp3");
    let change = TagEdit {
        album: set("ألبوم"),
        ..TagEdit::default()
    };
    edit(&path, AudioFormat::Mp3, &change).unwrap();
    let bytes = fs::read(&path).unwrap();
    assert_eq!(&bytes[..4], b"ID3\x03");
    assert_eq!(read_tags(&path).unwrap().album.as_deref(), Some("ألبوم"));
}

/// ID3v1 and APE beside ID3v2 get the same edit, keep what they hold besides, and a value
/// ID3v1 cannot hold clears the field there.
#[test]
fn older_tags_in_an_mp3_get_the_same_edit() {
    let dir = TempDir::new("tags-older");
    let path = copy(&dir, "v24.mp3", "song.mp3");
    let mut ape = ApeTag::default();
    ape.set_title("Old".into());
    ape.set_album("Old album".into());
    ape.insert(
        ApeItem::new(
            "REPLAYGAIN_TRACK_GAIN".into(),
            ItemValue::Text("-6 dB".into()),
        )
        .unwrap(),
    );
    ape.save_to_path(&path, WriteOptions::default()).unwrap();
    let mut v1 = Id3v1Tag::default();
    v1.set_title("Old".into());
    v1.set_album("Old album".into());
    v1.set_artist("Old artist".into());
    v1.save_to_path(&path, WriteOptions::default()).unwrap();
    let sound = audio(&path, AudioFormat::Mp3);
    let change = TagEdit {
        title: set("عنوان"),
        album: Change::Clear,
        artist: set("Band"),
        ..TagEdit::default()
    };
    edit(&path, AudioFormat::Mp3, &change).unwrap();
    let mp3 = MpegFile::read_from(
        &mut File::open(&path).unwrap(),
        ParseOptions::new().read_properties(false),
    )
    .unwrap();
    let v1 = mp3.id3v1().expect("ID3v1 is kept");
    assert_eq!(v1.title(), None, "Arabic cannot be held, so it is cleared");
    assert_eq!(v1.album(), None);
    assert_eq!(v1.artist().as_deref(), Some("Band"));
    let ape = mp3.ape().expect("APE is kept");
    assert_eq!(ape.title().as_deref(), Some("عنوان"));
    assert_eq!(ape.album(), None);
    assert!(ape.get("REPLAYGAIN_TRACK_GAIN").is_some());
    let after = read_tags(&path).unwrap();
    assert_eq!(after.title.as_deref(), Some("عنوان"));
    assert_eq!(after.album, None, "cleared in every tag");
    assert_eq!(audio(&path, AudioFormat::Mp3), sound);
}

#[test]
fn a_flac_file_with_id3v2_is_refused() {
    let dir = TempDir::new("tags-flac-id3");
    // An ID3v2 tag before the FLAC stream, made by hand: lofty does not write one.
    let mp3 = fs::read(copy(&dir, "v24.mp3", "head.mp3")).unwrap();
    let size = mp3[6..10]
        .iter()
        .fold(0usize, |size, byte| (size << 7) | usize::from(*byte));
    let mut bytes = mp3[..10 + size].to_vec();
    bytes.extend(fs::read(copy(&dir, "tone.flac", "tone.flac")).unwrap());
    let path = dir.0.join("song.flac");
    fs::write(&path, &bytes).unwrap();
    let change = TagEdit {
        title: set("x"),
        ..TagEdit::default()
    };
    let error = edit(&path, AudioFormat::Flac, &change).unwrap_err();
    assert_eq!(error, WriteError::FlacWithId3v2);
    assert_eq!(fs::read(&path).unwrap(), bytes);
}

/// A field Convertit does not show survives an edit in every format.
#[test]
fn what_convertit_does_not_show_is_kept() {
    let dir = TempDir::new("tags-other");
    for (name, format) in FIXTURES {
        let path = copy(&dir, name, name);
        let mut tagged = lofty::read_from_path(&path).unwrap();
        let tag = tagged.primary_tag_mut().unwrap();
        assert!(tag.insert_text(ItemKey::Composer, "Composer ü".into()));
        assert!(tag.insert_text(ItemKey::Comment, "A comment".into()));
        tag.save_to_path(&path, WriteOptions::default()).unwrap();
        edit(&path, format, &clear_all()).unwrap();
        let tagged = lofty::read_from_path(&path).unwrap();
        let tag = tagged.primary_tag().unwrap();
        assert_eq!(
            tag.get_string(ItemKey::Composer),
            Some("Composer ü"),
            "{name}"
        );
        assert_eq!(
            tag.get_string(ItemKey::Comment),
            Some("A comment"),
            "{name}"
        );
    }
    // A Vorbis comment no generic key covers.
    let path = copy(&dir, "tone.flac", "song.flac");
    let mut flac = FlacFile::read_from(
        &mut File::open(&path).unwrap(),
        ParseOptions::new().read_properties(false),
    )
    .unwrap();
    flac.vorbis_comments_mut()
        .unwrap()
        .insert("CONVERTIT_TEST_ONLY".into(), "kept".into());
    flac.save_to_path(&path, WriteOptions::default()).unwrap();
    edit(&path, AudioFormat::Flac, &clear_all()).unwrap();
    let flac = FlacFile::read_from(
        &mut File::open(&path).unwrap(),
        ParseOptions::new().read_properties(false),
    )
    .unwrap();
    assert_eq!(
        flac.vorbis_comments().unwrap().get("CONVERTIT_TEST_ONLY"),
        Some("kept")
    );
}

#[test]
fn a_damaged_tag_is_refused_rather_than_half_read() {
    let dir = TempDir::new("tags-damaged");
    let path = copy(&dir, "v24.mp3", "song.mp3");
    let mut bytes = fs::read(&path).unwrap();
    // The first frame claims more than the whole tag holds.
    bytes[14..18].copy_from_slice(&[0x7F, 0x7F, 0x7F, 0x7F]);
    fs::write(&path, &bytes).unwrap();
    let change = TagEdit {
        title: set("x"),
        ..TagEdit::default()
    };
    let error = edit(&path, AudioFormat::Mp3, &change).unwrap_err();
    assert_eq!(error, WriteError::Read(TagError::Unreadable));
    assert_eq!(fs::read(&path).unwrap(), bytes);
}

#[test]
fn values_that_cannot_be_stored_are_refused_before_writing() {
    let dir = TempDir::new("tags-bad");
    let path = copy(&dir, "v24.mp3", "song.mp3");
    let original = fs::read(&path).unwrap();
    let track = "The track number must be from 1 to 9999.";
    let year = "The year must be from 1 to 9999.";
    for (change, message) in [
        (
            TagEdit {
                track: Change::Set(0),
                ..TagEdit::default()
            },
            track,
        ),
        (
            TagEdit {
                track: Change::Set(TRACK_LIMIT + 1),
                ..TagEdit::default()
            },
            track,
        ),
        (
            TagEdit {
                year: Change::Set(0),
                ..TagEdit::default()
            },
            year,
        ),
        (
            TagEdit {
                year: Change::Set(10_000),
                ..TagEdit::default()
            },
            year,
        ),
        (
            TagEdit {
                title: set("two\nlines"),
                ..TagEdit::default()
            },
            "A tag cannot hold line breaks or other control characters.",
        ),
        (
            TagEdit {
                genre: set(&"x".repeat(TEXT_LIMIT + 1)),
                ..TagEdit::default()
            },
            "A tag can hold up to 1,000 characters.",
        ),
    ] {
        let error = edit(&path, AudioFormat::Mp3, &change).unwrap_err();
        assert_eq!(error.message(), message);
    }
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
fn a_file_that_is_not_its_type_is_left_alone() {
    let dir = TempDir::new("tags-wrong");
    // FLAC content named as an MP3, as a temporary copy would be if it were mislabelled.
    let path = copy(&dir, "tone.flac", "song.part");
    let original = fs::read(&path).unwrap();
    let error = edit(
        &path,
        AudioFormat::Mp3,
        &TagEdit {
            title: set("x"),
            ..TagEdit::default()
        },
    )
    .unwrap_err();
    assert_eq!(error, WriteError::Read(TagError::NotItsType));
    assert_eq!(fs::read(&path).unwrap(), original);
}

/// FFprobe, an independent reader, sees every field of the edit. Runs when
/// `CONVERTIT_FFPROBE` is set, for the formats that FFprobe can open; Convertit's own engine
/// has no Ogg demuxer.
#[test]
fn ffprobe_reads_the_edit_back() {
    let Some(ffprobe) = std::env::var_os("CONVERTIT_FFPROBE") else {
        eprintln!("skipped: CONVERTIT_FFPROBE is not set");
        return;
    };
    // Tags are on the container, or on the audio stream in Ogg; keys in lower case.
    let probe = |path: &Path| -> Option<serde_json::Map<String, serde_json::Value>> {
        let output = Command::new(&ffprobe)
            .args([
                "-v",
                "error",
                "-of",
                "json",
                "-show_entries",
                "format_tags:stream_tags",
            ])
            .arg(path)
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let found: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let mut tags = serde_json::Map::new();
        for at in ["/format/tags", "/streams/0/tags"] {
            if let Some(serde_json::Value::Object(map)) = found.pointer(at) {
                for (key, value) in map {
                    tags.insert(key.to_ascii_lowercase(), value.clone());
                }
            }
        }
        Some(tags)
    };
    let dir = TempDir::new("tags-ffprobe");
    let mut checked = 0;
    for (name, format) in FIXTURES {
        let path = copy(&dir, name, name);
        if probe(&path).is_none() {
            eprintln!("skipped {name}: this FFprobe cannot open it");
            continue;
        }
        let change = TagEdit {
            title: set("عنوان"),
            artist: set("Ārtist"),
            album: Change::Clear,
            album_artist: set("فرقة"),
            track: Change::Set(7),
            year: Change::Set(1999),
            genre: set("Folk"),
        };
        edit(&path, format, &change).unwrap();
        let tags = probe(&path).unwrap();
        let text = |key: &str| tags.get(key).and_then(|value| value.as_str());
        assert_eq!(text("title"), Some("عنوان"), "{name}: {tags:?}");
        assert_eq!(text("artist"), Some("Ārtist"), "{name}: {tags:?}");
        assert!(!tags.contains_key("album"), "{name}: {tags:?}");
        let album_artist = text("album_artist").or(text("albumartist"));
        assert_eq!(album_artist, Some("فرقة"), "{name}: {tags:?}");
        // Such as "7" or "7/12".
        let track = text("track").or(text("tracknumber")).unwrap_or_default();
        assert!(track == "7" || track.starts_with("7/"), "{name}: {tags:?}");
        let date = text("date").or(text("year")).unwrap_or_default();
        assert!(date.starts_with("1999"), "{name}: {tags:?}");
        assert_eq!(text("genre"), Some("Folk"), "{name}: {tags:?}");
        checked += 1;
    }
    assert!(checked >= 4, "FFprobe opened only {checked} fixtures");
}

#[test]
fn an_edit_arrives_from_the_page_as_changes_by_field() {
    let edit: TagEdit = serde_json::from_str(
        r#"{"title":{"change":"set","value":"Song"},"albumArtist":{"change":"clear"},"track":{"change":"set","value":4},"year":{"change":"keep"}}"#,
    )
    .unwrap();
    assert_eq!(
        edit,
        TagEdit {
            title: set("Song"),
            album_artist: Change::Clear,
            track: Change::Set(4),
            ..TagEdit::default()
        }
    );
    // A misspelt field is an error, not a field quietly kept.
    assert!(serde_json::from_str::<TagEdit>(r#"{"album_artist":{"change":"clear"}}"#).is_err());
}
