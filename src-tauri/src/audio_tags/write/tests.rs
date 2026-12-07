use super::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use crate::audio_tags::read_tags;
use crate::pdf_info::test_pdf::TempDir;
use lofty::config::ParseOptions;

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
            let mut end = bytes.len();
            if end >= 128 && &bytes[end - 128..end - 125] == b"TAG" {
                end -= 128;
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
        let clear = TagEdit {
            title: Change::Clear,
            artist: Change::Clear,
            album: Change::Clear,
            album_artist: Change::Clear,
            track: Change::Clear,
            year: Change::Clear,
            genre: Change::Clear,
        };
        edit(&path, format, &clear).unwrap();
        let after = read_tags(&path).unwrap();
        assert_eq!(
            (after.title, after.artist, after.album, after.album_artist),
            (None, None, None, None),
            "{name}"
        );
        assert_eq!(
            (after.track, after.track_total, after.year),
            (None, None, None)
        );
        assert_eq!(after.genre, None, "{name}");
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

#[test]
fn an_id3v1_tag_is_folded_into_id3v2_and_removed() {
    let dir = TempDir::new("tags-v1");
    let path = copy(&dir, "untagged.mp3", "song.mp3");
    let mut old = Tag::new(TagType::Id3v1);
    old.set_title("Old title".into());
    old.set_date(Timestamp {
        year: 1990,
        ..Timestamp::default()
    });
    lofty::tag::TagExt::save_to_path(&old, &path, WriteOptions::default()).unwrap();
    let sound = audio(&path, AudioFormat::Mp3);
    let change = TagEdit {
        artist: set("فرقة"),
        ..TagEdit::default()
    };
    edit(&path, AudioFormat::Mp3, &change).unwrap();
    let bytes = fs::read(&path).unwrap();
    assert!(bytes.starts_with(b"ID3"));
    assert_ne!(&bytes[bytes.len() - 128..bytes.len() - 125], b"TAG");
    let after = read_tags(&path).unwrap();
    assert_eq!(after.title.as_deref(), Some("Old title"));
    assert_eq!(after.year, Some(1990));
    assert_eq!(after.artist.as_deref(), Some("فرقة"));
    assert_eq!(audio(&path, AudioFormat::Mp3), sound);
}

#[test]
fn what_convertit_does_not_show_is_kept() {
    let dir = TempDir::new("tags-other");
    let path = copy(&dir, "tone.flac", "song.flac");
    let mut flac = FlacFile::read_from(
        &mut File::open(&path).unwrap(),
        ParseOptions::new().read_properties(false),
    )
    .unwrap();
    flac.vorbis_comments_mut()
        .unwrap()
        .insert("REPLAYGAIN_TRACK_GAIN".into(), "-6.5 dB".into());
    flac.save_to_path(&path, WriteOptions::default()).unwrap();
    edit(
        &path,
        AudioFormat::Flac,
        &TagEdit {
            title: set("New"),
            ..TagEdit::default()
        },
    )
    .unwrap();
    let flac = FlacFile::read_from(
        &mut File::open(&path).unwrap(),
        ParseOptions::new().read_properties(false),
    )
    .unwrap();
    let comments = flac.vorbis_comments().unwrap();
    assert_eq!(comments.get("REPLAYGAIN_TRACK_GAIN"), Some("-6.5 dB"));
    assert_eq!(comments.get("TITLE"), Some("New"));
}

#[test]
fn values_that_cannot_be_stored_are_refused_before_writing() {
    let dir = TempDir::new("tags-bad");
    let path = copy(&dir, "v24.mp3", "song.mp3");
    let original = fs::read(&path).unwrap();
    for (change, message) in [
        (
            TagEdit {
                track: Change::Set(0),
                ..TagEdit::default()
            },
            "The track number starts at 1.",
        ),
        (
            TagEdit {
                year: Change::Set(10_000),
                ..TagEdit::default()
            },
            "The year must be from 1 to 9999.",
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

/// FFprobe, an independent reader, sees the edit. Runs when `CONVERTIT_FFPROBE` is set, for
/// the formats that FFprobe can open; Convertit's own engine has no Ogg demuxer.
#[test]
fn ffprobe_reads_the_edit_back() {
    let Some(ffprobe) = std::env::var_os("CONVERTIT_FFPROBE") else {
        eprintln!("skipped: CONVERTIT_FFPROBE is not set");
        return;
    };
    let probe = |path: &Path| -> Option<serde_json::Value> {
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
        output
            .status
            .success()
            .then(|| serde_json::from_slice(&output.stdout).unwrap())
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
            album: Change::Clear,
            ..TagEdit::default()
        };
        edit(&path, format, &change).unwrap();
        let found = probe(&path).unwrap();
        // Tags are on the container, or on the audio stream in Ogg.
        let mut tags = serde_json::Map::new();
        for at in ["/format/tags", "/streams/0/tags"] {
            if let Some(serde_json::Value::Object(map)) = found.pointer(at) {
                for (key, value) in map {
                    tags.insert(key.to_ascii_lowercase(), value.clone());
                }
            }
        }
        assert_eq!(
            tags.get("title").and_then(|v| v.as_str()),
            Some("عنوان"),
            "{name}"
        );
        assert!(!tags.contains_key("album"), "{name}: {tags:?}");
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
}
