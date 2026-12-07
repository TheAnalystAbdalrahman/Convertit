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
        cover: Change::Keep,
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
            // The audio ends where the first trailing tag starts. Each is taken off the end
            // in turn, in whatever order they are.
            let mut end = bytes.len();
            loop {
                let tail = &bytes[start..end];
                if tail.len() >= 128 && tail[tail.len() - 128..].starts_with(b"TAG") {
                    end -= 128;
                } else if tail.ends_with(b"LYRICS200") {
                    // Lyrics3v2: six digits give the size from LYRICSBEGIN to them.
                    let digits = &tail[tail.len() - 15..tail.len() - 9];
                    let size: usize = std::str::from_utf8(digits).unwrap().parse().unwrap();
                    end -= size + 15;
                } else if tail.ends_with(b"LYRICSEND") {
                    let begin = tail.windows(11).rposition(|w| w == b"LYRICSBEGIN").unwrap();
                    end = start + begin;
                } else if tail.len() >= 32 && tail[tail.len() - 32..].starts_with(b"APETAGEX") {
                    // The size counts the items and the 32-byte footer; a header, when the
                    // flags say there is one, is 32 more.
                    let footer = &tail[tail.len() - 32..];
                    let size = u32::from_le_bytes(footer[12..16].try_into().unwrap()) as usize;
                    let flags = u32::from_le_bytes(footer[20..24].try_into().unwrap());
                    end -= size + if flags & 0x8000_0000 != 0 { 32 } else { 0 };
                } else {
                    break;
                }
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
            cover: Change::Keep,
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

fn mp3_tags(path: &Path) -> MpegFile {
    MpegFile::read_from(
        &mut File::open(path).unwrap(),
        ParseOptions::new().read_properties(false),
    )
    .unwrap()
}

/// ID3v1 and APE beside ID3v2 get the same edit and keep what else they hold. ID3v1 holds
/// only Latin-1, a track up to 255 and a genre from its list, so other values clear the
/// field there.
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
    v1.set_track(2);
    v1.set_genre("Rock".into());
    v1.save_to_path(&path, WriteOptions::default()).unwrap();
    let sound = audio(&path, AudioFormat::Mp3);
    let change = TagEdit {
        title: set("Café"),
        artist: set("فرقة"),
        album: Change::Clear,
        track: Change::Set(300),
        genre: set("Synthwave"),
        ..TagEdit::default()
    };
    edit(&path, AudioFormat::Mp3, &change).unwrap();
    let mp3 = mp3_tags(&path);
    let v1 = mp3.id3v1().expect("ID3v1 is kept");
    assert_eq!(v1.title().as_deref(), Some("Café"));
    assert_eq!(v1.artist(), None, "Arabic cannot be held, so it is cleared");
    assert_eq!(v1.album(), None);
    assert_eq!(v1.track(), None, "300 cannot be held");
    assert_eq!(v1.genre(), None, "not in ID3v1's list");
    let ape = mp3.ape().expect("APE is kept");
    assert_eq!(ape.title().as_deref(), Some("Café"));
    assert_eq!(ape.artist().as_deref(), Some("فرقة"));
    assert_eq!(ape.album(), None);
    assert_eq!(ape.track(), Some(300));
    assert_eq!(ape.genre().as_deref(), Some("Synthwave"));
    assert!(ape.get("REPLAYGAIN_TRACK_GAIN").is_some());
    let after = read_tags(&path).unwrap();
    assert_eq!(after.artist.as_deref(), Some("فرقة"));
    assert_eq!(
        (after.album, after.track),
        (None, Some(300)),
        "cleared in every tag"
    );
    assert_eq!(audio(&path, AudioFormat::Mp3), sound);
    // A genre from ID3v1's list is written there too.
    let jazz = TagEdit {
        genre: set("jazz"),
        ..TagEdit::default()
    };
    edit(&path, AudioFormat::Mp3, &jazz).unwrap();
    assert_eq!(
        mp3_tags(&path).id3v1().unwrap().genre().as_deref(),
        Some("Jazz")
    );
    // Clearing every field empties the fields of every tag; what else APE holds stays.
    edit(&path, AudioFormat::Mp3, &clear_all()).unwrap();
    let cleared = read_tags(&path).unwrap();
    assert_eq!(
        (
            cleared.title,
            cleared.artist,
            cleared.album,
            cleared.album_artist
        ),
        (None, None, None, None)
    );
    assert_eq!(
        (
            cleared.track,
            cleared.track_total,
            cleared.year,
            cleared.genre
        ),
        (None, None, None, None)
    );
    let mp3 = mp3_tags(&path);
    if let Some(v1) = mp3.id3v1() {
        assert_eq!((v1.title(), v1.track(), v1.genre()), (None, None, None));
    }
    let ape = mp3.ape().expect("APE keeps its ReplayGain");
    assert_eq!((ape.title(), ape.artist()), (None, None));
    assert!(ape.get("REPLAYGAIN_TRACK_GAIN").is_some());
    assert_eq!(audio(&path, AudioFormat::Mp3), sound);
}

/// Lyrics3v2 sits between the audio and ID3v1. It gets the edit, keeps its lyrics, and the
/// trailing tags keep their places, none written twice.
#[test]
fn a_lyrics3v2_tag_gets_the_edit_and_keeps_its_place() {
    let dir = TempDir::new("tags-lyrics");
    let path = copy(&dir, "v24.mp3", "song.mp3");
    let mut ape = ApeTag::default();
    ape.set_title("Old".into());
    ape.save_to_path(&path, WriteOptions::default()).unwrap();
    // Lyrics3v2 goes in before ID3v1, which lofty needs to find first.
    let mut v1 = Id3v1Tag::default();
    v1.set_title("Old".into());
    v1.save_to_path(&path, WriteOptions::default()).unwrap();
    let mut lyrics = Tag::new(TagType::Lyrics3v2);
    lyrics.set_title("Old".into());
    lyrics.insert_text(ItemKey::Lyrics, "la la la".into());
    lyrics.save_to_path(&path, WriteOptions::default()).unwrap();
    let count =
        |bytes: &[u8], word: &[u8]| bytes.windows(word.len()).filter(|w| *w == word).count();
    let before = fs::read(&path).unwrap();
    let sound = audio(&path, AudioFormat::Mp3);
    let change = TagEdit {
        title: set("عنوان"),
        album: set("Album"),
        ..TagEdit::default()
    };
    edit(&path, AudioFormat::Mp3, &change).unwrap();
    let bytes = fs::read(&path).unwrap();
    for word in [&b"LYRICSBEGIN"[..], b"APETAGEX", b"TAG"] {
        assert_eq!(count(&bytes, word), count(&before, word), "{word:?}");
    }
    assert_eq!(&bytes[bytes.len() - 128..bytes.len() - 125], b"TAG");
    assert_eq!(audio(&path, AudioFormat::Mp3), sound);
    let mp3 = mp3_tags(&path);
    let lyrics = Tag::from(mp3.lyrics3v2().expect("Lyrics3v2 is kept").clone());
    assert_eq!(lyrics.get_string(ItemKey::Lyrics), Some("la la la"));
    assert_eq!(
        lyrics.title(),
        None,
        "Arabic cannot be held, so it is cleared"
    );
    assert_eq!(read_tags(&path).unwrap().title.as_deref(), Some("عنوان"));
}

/// ID3v2 takes what ID3v1 says where it is silent, as the reader shows it, because many
/// players read only ID3v2 once a file has one: whether the file has a bare ID3v2 tag, as
/// FFmpeg writes one, or none. What ID3v2 sets itself stays.
#[test]
fn id3v2_takes_what_older_tags_say_where_it_is_silent() {
    let dir = TempDir::new("tags-seed");
    for bare in [true, false] {
        let path = copy(&dir, "untagged.mp3", &format!("song-{bare}.mp3"));
        if !bare {
            TagType::Id3v2
                .remove_from_path(&path, WriteOptions::default())
                .unwrap();
        }
        let mut v1 = Id3v1Tag::default();
        v1.set_title("Old title".into());
        v1.set_artist("Band".into());
        v1.set_track(2);
        v1.set_genre("Rock".into());
        v1.set_date(Timestamp {
            year: 1990,
            ..Timestamp::default()
        });
        v1.save_to_path(&path, WriteOptions::default()).unwrap();
        let sound = audio(&path, AudioFormat::Mp3);
        let change = TagEdit {
            title: set("New title"),
            ..TagEdit::default()
        };
        edit(&path, AudioFormat::Mp3, &change).unwrap();
        let mp3 = mp3_tags(&path);
        let id3v2 = Tag::from(mp3.id3v2().expect("an ID3v2 tag").clone());
        assert_eq!(id3v2.title().as_deref(), Some("New title"), "{bare}");
        assert_eq!(id3v2.artist().as_deref(), Some("Band"), "{bare}");
        assert_eq!(id3v2.track(), Some(2), "{bare}");
        assert_eq!(id3v2.genre().as_deref(), Some("Rock"), "{bare}");
        assert_eq!(id3v2.date().map(|date| date.year), Some(1990), "{bare}");
        assert_eq!(
            id3v2.get_string(ItemKey::EncoderSettings).is_some(),
            bare,
            "FFmpeg's encoder field stays"
        );
        assert_eq!(mp3.id3v1().unwrap().title().as_deref(), Some("New title"));
        assert_eq!(audio(&path, AudioFormat::Mp3), sound);
    }
    // A field ID3v2 sets is not taken from ID3v1.
    let path = copy(&dir, "v24.mp3", "full.mp3");
    let before = read_tags(&path).unwrap();
    let mut v1 = Id3v1Tag::default();
    v1.set_artist("Band".into());
    v1.save_to_path(&path, WriteOptions::default()).unwrap();
    edit(&path, AudioFormat::Mp3, &TagEdit::default()).unwrap();
    let id3v2 = Tag::from(mp3_tags(&path).id3v2().unwrap().clone());
    assert_eq!(id3v2.artist().as_deref(), before.artist.as_deref());
    assert_ne!(before.artist.as_deref(), Some("Band"));
}

/// Cover images in Vorbis comments, as in Ogg Vorbis and Opus, survive an edit.
#[test]
fn ogg_cover_images_survive_an_edit() {
    let dir = TempDir::new("tags-ogg-cover");
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbImage::new(16, 8)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    for (name, format) in [
        ("vorbis.ogg", AudioFormat::OggVorbis),
        ("tone.opus", AudioFormat::Opus),
    ] {
        let path = copy(&dir, name, name);
        let mut tagged = lofty::read_from_path(&path).unwrap();
        let picture = lofty::picture::Picture::unchecked(png.get_ref().clone())
            .pic_type(lofty::picture::PictureType::CoverFront)
            .mime_type(lofty::picture::MimeType::Png)
            .build();
        tagged.primary_tag_mut().unwrap().push_picture(picture);
        tagged
            .primary_tag()
            .unwrap()
            .save_to_path(&path, WriteOptions::default())
            .unwrap();
        let before = read_tags(&path).unwrap();
        assert_eq!(before.images, 1, "{name}");
        let sound = audio(&path, format);
        edit(&path, format, &clear_all()).unwrap();
        let after = read_tags(&path).unwrap();
        assert_eq!((after.images, after.cover), (1, before.cover), "{name}");
        assert_eq!(audio(&path, format), sound, "{name}");
    }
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
            cover: Change::Keep,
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
    let edit: TagEdit<u64> = serde_json::from_str(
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
    assert!(
        serde_json::from_str::<TagEdit<u64>>(r#"{"album_artist":{"change":"clear"}}"#).is_err()
    );
}

/// The Ogg pages of `bytes`: where each starts and ends.
fn ogg_pages(bytes: &[u8]) -> Vec<std::ops::Range<usize>> {
    let mut pages = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let segments = usize::from(bytes[at + 26]);
        let body: usize = bytes[at + 27..at + 27 + segments]
            .iter()
            .map(|&size| usize::from(size))
            .sum();
        let end = at + 27 + segments + body;
        pages.push(at..end);
        at = end;
    }
    pages
}

/// lofty copies the audio pages only as far as it can read them, so an Ogg file cut short,
/// with bytes after its last page, with a page lofty cannot read, or with a second stream is
/// refused, and left as it was.
#[test]
fn an_ogg_file_that_is_not_whole_pages_of_one_stream_is_refused() {
    let dir = TempDir::new("tags-ogg-damaged");
    let change = TagEdit {
        title: set("x"),
        ..TagEdit::default()
    };
    for (name, format) in [
        ("vorbis.ogg", AudioFormat::OggVorbis),
        ("tone.opus", AudioFormat::Opus),
    ] {
        let whole = fs::read(copy(&dir, name, name)).unwrap();
        let pages = ogg_pages(&whole);
        assert!(pages.len() >= 3, "{name}: the header pages and audio");
        // The last audio page cut short; then bytes that are not a page after the end.
        let mut cut = whole.clone();
        cut.truncate(whole.len() - 10);
        let mut trailing = whole.clone();
        trailing.extend(b"not a page");
        // A second stream after the first: the same pages with another stream number.
        let mut chained = whole.clone();
        let mut second = whole.clone();
        for page in &pages {
            second[page.start + 14..page.start + 18].copy_from_slice(&[9, 9, 9, 9]);
        }
        chained.extend(&second);
        // A whole page of the same stream with no segments, before the last audio page.
        let last = pages.last().unwrap().start;
        let mut empty_page = b"OggS\0\0".to_vec();
        empty_page.extend([0; 8]);
        empty_page.extend(&whole[14..18]);
        empty_page.extend([0; 9]);
        assert_eq!(empty_page.len(), 27);
        let mut empty = whole[..last].to_vec();
        empty.extend(&empty_page);
        empty.extend(&whole[last..]);
        for (bytes, expected) in [
            (cut, WriteError::Read(TagError::Unreadable)),
            (trailing, WriteError::Read(TagError::Unreadable)),
            (empty, WriteError::Read(TagError::Unreadable)),
            (chained, WriteError::OggStreams),
        ] {
            let path = dir.0.join(format!("damaged-{name}"));
            fs::write(&path, &bytes).unwrap();
            assert_eq!(edit(&path, format, &change), Err(expected), "{name}");
            assert_eq!(fs::read(&path).unwrap(), bytes, "{name}");
        }
    }
}

/// lofty removes an empty ID3v1 tag with the Lyrics3 tag before it, so an edit that would
/// empty ID3v1 beside lyrics is refused. One that leaves it something keeps the lyrics.
#[test]
fn an_edit_that_would_empty_id3v1_beside_lyrics_is_refused() {
    let dir = TempDir::new("tags-lyrics-v1");
    for kind in [TagType::Lyrics3, TagType::Lyrics3v2] {
        let path = copy(&dir, "v24.mp3", "song.mp3");
        let mut v1 = Id3v1Tag::default();
        v1.set_title("Old".into());
        v1.save_to_path(&path, WriteOptions::default()).unwrap();
        let mut lyrics = Tag::new(kind);
        lyrics.insert_text(ItemKey::Lyrics, "la la la".into());
        lyrics.save_to_path(&path, WriteOptions::default()).unwrap();
        let before = fs::read(&path).unwrap();
        let sound = audio(&path, AudioFormat::Mp3);
        for change in [
            clear_all(),
            TagEdit {
                title: set("عنوان"),
                ..TagEdit::default()
            },
        ] {
            assert_eq!(
                edit(&path, AudioFormat::Mp3, &change),
                Err(WriteError::LyricsNeedId3v1),
                "{kind:?}"
            );
            assert_eq!(fs::read(&path).unwrap(), before, "{kind:?}");
        }
        let change = TagEdit {
            title: set("Café"),
            ..TagEdit::default()
        };
        edit(&path, AudioFormat::Mp3, &change).unwrap();
        let mp3 = mp3_tags(&path);
        let kept = match kind {
            TagType::Lyrics3 => Tag::from(mp3.lyrics3().expect("Lyrics3 is kept").clone()),
            _ => Tag::from(mp3.lyrics3v2().expect("Lyrics3v2 is kept").clone()),
        };
        assert_eq!(
            kept.get_string(ItemKey::Lyrics),
            Some("la la la"),
            "{kind:?}"
        );
        assert_eq!(mp3.id3v1().unwrap().title().as_deref(), Some("Café"));
        assert_eq!(audio(&path, AudioFormat::Mp3), sound, "{kind:?}");
    }
}

/// The reader finds the audio of an MP3 with padding after its ID3v2 tag, so the writer
/// does too.
#[test]
fn an_mp3_with_padding_before_its_audio_is_edited() {
    let dir = TempDir::new("tags-padding-edit");
    let path = copy(&dir, "v24.mp3", "song.mp3");
    let mp3 = fs::read(&path).unwrap();
    let tag_end = 10
        + mp3[6..10]
            .iter()
            .fold(0usize, |size, byte| (size << 7) | usize::from(*byte));
    let mut padded = mp3[..tag_end].to_vec();
    padded.extend(std::iter::repeat_n(0, 4096));
    padded.extend(&mp3[tag_end..]);
    fs::write(&path, &padded).unwrap();
    let change = TagEdit {
        title: set("Padded"),
        ..TagEdit::default()
    };
    edit(&path, AudioFormat::Mp3, &change).unwrap();
    assert_eq!(read_tags(&path).unwrap().title.as_deref(), Some("Padded"));
    let bytes = fs::read(&path).unwrap();
    let first_frame = |bytes: &[u8]| {
        bytes
            .windows(2)
            .position(|pair| pair[0] == 0xFF && pair[1] & 0xE0 == 0xE0)
            .unwrap()
    };
    assert_eq!(
        bytes[first_frame(&bytes)..],
        padded[first_frame(&padded)..],
        "the audio is the same"
    );
}

/// An ID3v1 tag with no track number holds a 30-character comment, which lofty writes back
/// as 28: it is put back in full. A track number set by the edit would need two of those
/// characters, so it is left out of ID3v1 there.
#[test]
fn a_30_character_id3v1_comment_is_kept_whole() {
    let dir = TempDir::new("tags-v1-comment");
    let comment = "A comment of thirty character.";
    assert_eq!(comment.len(), 30);
    let latin1 = |text: &str, size: usize| {
        let mut field = vec![0u8; size];
        field[..text.len()].copy_from_slice(text.as_bytes());
        field
    };
    // ID3v1.0, written by hand: lofty writes ID3v1.1 only.
    let mut v1 = b"TAG".to_vec();
    v1.extend(latin1("Old", 30));
    v1.extend(latin1("Band", 30));
    v1.extend(latin1("", 30));
    v1.extend(b"1990");
    v1.extend(latin1(comment, 30));
    v1.push(17);
    assert_eq!(v1.len(), 128);
    for (change, track) in [
        (
            TagEdit {
                title: set("New"),
                ..TagEdit::default()
            },
            None,
        ),
        (
            TagEdit {
                track: Change::Set(5),
                ..TagEdit::default()
            },
            Some(5),
        ),
    ] {
        let path = copy(&dir, "untagged.mp3", "song.mp3");
        let mut bytes = fs::read(&path).unwrap();
        bytes.extend(&v1);
        fs::write(&path, &bytes).unwrap();
        assert_eq!(
            mp3_tags(&path).id3v1().unwrap().comment.as_deref(),
            Some(comment)
        );
        let sound = audio(&path, AudioFormat::Mp3);
        edit(&path, AudioFormat::Mp3, &change).unwrap();
        let after = fs::read(&path).unwrap();
        let tag = &after[after.len() - 128..];
        assert_eq!(&tag[97..127], comment.as_bytes());
        assert_eq!(tag[127], 17, "the genre stays");
        let mp3 = mp3_tags(&path);
        let id3v1 = mp3.id3v1().unwrap();
        assert_eq!(id3v1.comment.as_deref(), Some(comment));
        assert_eq!(id3v1.track(), None, "no room beside the comment");
        assert_eq!(read_tags(&path).unwrap().track, track);
        assert_eq!(audio(&path, AudioFormat::Mp3), sound);
    }
}

/// A `width` by `height` image file in `format`.
fn image_file(dir: &TempDir, name: &str, width: u32, height: u32) -> PathBuf {
    let path = dir.0.join(name);
    image::RgbImage::new(width, height).save(&path).unwrap();
    path
}

fn cover(path: &Path) -> TagEdit {
    TagEdit {
        cover: Change::Set(load_cover(path).unwrap()),
        ..TagEdit::default()
    }
}

#[test]
fn a_cover_is_set_replaced_and_removed_in_every_format() {
    let dir = TempDir::new("tags-cover");
    let png = image_file(&dir, "new.png", 20, 10);
    let jpeg = image_file(&dir, "new.jpg", 12, 30);
    for (name, format) in FIXTURES {
        let path = copy(&dir, name, name);
        let before = read_tags(&path).unwrap();
        let sound = audio(&path, format);
        edit(&path, format, &cover(&png)).unwrap_or_else(|error| panic!("{name}: {error:?}"));
        let set = read_tags(&path).unwrap();
        let shown = set.cover.clone().unwrap();
        assert_eq!(shown.mime.as_deref(), Some("image/png"), "{name}");
        assert_eq!((shown.width, shown.height), (Some(20), Some(10)), "{name}");
        assert_eq!(
            shown.bytes,
            fs::metadata(&png).unwrap().len() as usize,
            "{name}"
        );
        assert!(set.images >= 1, "{name}");
        assert_eq!(set.title, before.title, "{name}");
        // Replacing the cover does not pile up images.
        edit(&path, format, &cover(&jpeg)).unwrap();
        let replaced = read_tags(&path).unwrap();
        let shown = replaced.cover.unwrap();
        assert_eq!(shown.mime.as_deref(), Some("image/jpeg"), "{name}");
        assert_eq!((shown.width, shown.height), (Some(12), Some(30)), "{name}");
        assert_eq!(replaced.images, set.images, "{name}");
        let removed = TagEdit {
            cover: Change::Clear,
            ..TagEdit::default()
        };
        edit(&path, format, &removed).unwrap();
        let cleared = read_tags(&path).unwrap();
        assert_eq!((cleared.cover, cleared.images), (None, 0), "{name}");
        assert_eq!(cleared.title, before.title, "{name}");
        assert_eq!(audio(&path, format), sound, "{name}: the audio changed");
    }
}

/// Every image `path` holds, as lofty's generic view lists them.
fn pictures(path: &Path) -> Vec<lofty::picture::Picture> {
    let tagged = lofty::read_from_path(path).unwrap();
    tagged
        .tags()
        .iter()
        .flat_map(|tag| tag.pictures().iter().cloned())
        .collect()
}

/// With a front and a back cover, a new cover replaces the front one; with only a back
/// cover, which the reader shows as the cover, it replaces that.
#[test]
fn setting_the_cover_replaces_the_front_and_keeps_a_back_cover() {
    let dir = TempDir::new("tags-back-cover");
    let back = fs::read(image_file(&dir, "back.png", 4, 4)).unwrap();
    let png = image_file(&dir, "new.png", 20, 10);
    let front = image_file(&dir, "front.png", 6, 6);
    for (name, format) in [
        ("v24.mp3", AudioFormat::Mp3),
        ("tone.flac", AudioFormat::Flac),
        ("vorbis.ogg", AudioFormat::OggVorbis),
    ] {
        let path = copy(&dir, name, name);
        let mut tagged = lofty::read_from_path(&path).unwrap();
        let tag = tagged.primary_tag_mut().unwrap();
        while !tag.pictures().is_empty() {
            tag.remove_picture(0);
        }
        tag.push_picture(
            lofty::picture::Picture::unchecked(back.clone())
                .pic_type(lofty::picture::PictureType::CoverBack)
                .mime_type(lofty::picture::MimeType::Png)
                .build(),
        );
        tagged.save_to_path(&path, WriteOptions::default()).unwrap();
        let only_back = fs::read(&path).unwrap();
        assert_eq!(read_tags(&path).unwrap().images, 1, "{name}");
        // A back cover alone is what the reader shows, so it is replaced.
        edit(&path, format, &cover(&front)).unwrap();
        let after = read_tags(&path).unwrap();
        assert_eq!(after.images, 1, "{name}");
        assert_eq!(after.cover.unwrap().width, Some(6), "{name}");
        // Beside a front cover, the back one is kept.
        fs::write(&path, &only_back).unwrap();
        let mut tagged = lofty::read_from_path(&path).unwrap();
        tagged.primary_tag_mut().unwrap().push_picture(
            lofty::picture::Picture::unchecked(fs::read(&front).unwrap())
                .pic_type(lofty::picture::PictureType::CoverFront)
                .mime_type(lofty::picture::MimeType::Png)
                .build(),
        );
        tagged.save_to_path(&path, WriteOptions::default()).unwrap();
        assert_eq!(read_tags(&path).unwrap().images, 2, "{name}");
        edit(&path, format, &cover(&png)).unwrap();
        let after = read_tags(&path).unwrap();
        assert_eq!(after.images, 2, "{name}");
        assert_eq!(after.cover.unwrap().width, Some(20), "{name}");
        let kept = pictures(&path);
        assert!(
            kept.iter().any(
                |picture| picture.pic_type() == lofty::picture::PictureType::CoverBack
                    && picture.data() == back.as_slice()
            ),
            "{name}"
        );
    }
}

/// An image in Vorbis comments keeps the width, height and colour depth it declares, even
/// when lofty could not work them out again, as for a BMP.
#[test]
fn vorbis_images_keep_what_they_declare() {
    let dir = TempDir::new("tags-declared");
    let info = PictureInformation {
        width: 3,
        height: 4,
        color_depth: 24,
        num_colors: 0,
    };
    let bmp = || {
        lofty::picture::Picture::unchecked(b"BM not really a bitmap".to_vec())
            .pic_type(lofty::picture::PictureType::CoverFront)
            .mime_type(lofty::picture::MimeType::Bmp)
            .build()
    };
    let options = || ParseOptions::new().read_properties(false);
    let title = TagEdit {
        title: set("New"),
        ..TagEdit::default()
    };
    let path = copy(&dir, "vorbis.ogg", "song.ogg");
    let mut ogg = VorbisFile::read_from(&mut File::open(&path).unwrap(), options()).unwrap();
    ogg.vorbis_comments_mut()
        .insert_picture(bmp(), Some(info))
        .unwrap();
    ogg.save_to_path(&path, WriteOptions::default()).unwrap();
    edit(&path, AudioFormat::OggVorbis, &title).unwrap();
    let ogg = VorbisFile::read_from(&mut File::open(&path).unwrap(), options()).unwrap();
    assert_eq!(ogg.vorbis_comments().pictures()[0].1, info);
    assert_eq!(ogg.vorbis_comments().title().as_deref(), Some("New"));

    let path = copy(&dir, "tone.opus", "song.opus");
    let mut opus = OpusFile::read_from(&mut File::open(&path).unwrap(), options()).unwrap();
    opus.vorbis_comments_mut()
        .insert_picture(bmp(), Some(info))
        .unwrap();
    opus.save_to_path(&path, WriteOptions::default()).unwrap();
    edit(&path, AudioFormat::Opus, &title).unwrap();
    let opus = OpusFile::read_from(&mut File::open(&path).unwrap(), options()).unwrap();
    assert_eq!(opus.vorbis_comments().pictures()[0].1, info);

    // In FLAC, a new cover leaves the other images as they were.
    let path = copy(&dir, "tone.flac", "song.flac");
    let mut flac = FlacFile::read_from(&mut File::open(&path).unwrap(), options()).unwrap();
    flac.remove_pictures();
    let mut back = bmp();
    back.set_pic_type(lofty::picture::PictureType::CoverBack);
    flac.insert_picture(back, Some(info)).unwrap();
    let front = fs::read(image_file(&dir, "front.png", 6, 6)).unwrap();
    flac.insert_picture(
        lofty::picture::Picture::unchecked(front)
            .pic_type(lofty::picture::PictureType::CoverFront)
            .mime_type(lofty::picture::MimeType::Png)
            .build(),
        None,
    )
    .unwrap();
    flac.save_to_path(&path, WriteOptions::default()).unwrap();
    edit(
        &path,
        AudioFormat::Flac,
        &cover(&image_file(&dir, "new.png", 20, 10)),
    )
    .unwrap();
    let flac = FlacFile::read_from(&mut File::open(&path).unwrap(), options()).unwrap();
    let declared: Vec<_> = flac.pictures().iter().map(|(_, info)| *info).collect();
    assert_eq!(declared.len(), 2);
    assert!(declared.contains(&info));
    assert!(
        declared
            .iter()
            .any(|info| (info.width, info.height) == (20, 10))
    );
}

#[test]
fn a_cover_that_is_not_a_jpeg_or_png_of_10_mb_or_less_is_refused() {
    let dir = TempDir::new("tags-bad-cover");
    let path = copy(&dir, "v24.mp3", "song.mp3");
    let gif = dir.0.join("cover.gif");
    fs::write(&gif, b"GIF89a\x04\x00\x04\x00\x00\x00\x00;").unwrap();
    let webp = dir.0.join("cover.webp");
    image::RgbImage::new(4, 4).save(&webp).unwrap();
    let cut = dir.0.join("cut.png");
    fs::write(
        &cut,
        &fs::read(image_file(&dir, "whole.png", 4, 4)).unwrap()[..12],
    )
    .unwrap();
    let huge = dir.0.join("huge.png");
    let mut head = fs::read(image_file(&dir, "small.png", 4, 4)).unwrap();
    head.resize(usize::try_from(COVER_LIMIT).unwrap() + 1, 0);
    fs::write(&huge, &head).unwrap();
    for (image, message) in [
        (
            dir.0.join("missing.png"),
            "The cover image could not be read.",
        ),
        (dir.0.clone(), "The cover image could not be read."),
        (gif, "The cover must be a JPEG or PNG image."),
        (webp, "The cover must be a JPEG or PNG image."),
        (cut, "The cover image could not be read."),
        (huge, "The cover image is over 10 MB."),
    ] {
        let error = load_cover(&image).unwrap_err();
        assert_eq!(error, WriteError::Value(message), "{}", image.display());
    }
    // Exactly 10 MB is allowed.
    head.truncate(usize::try_from(COVER_LIMIT).unwrap());
    let limit = dir.0.join("limit.png");
    fs::write(&limit, &head).unwrap();
    edit(&path, AudioFormat::Mp3, &cover(&limit)).unwrap();
    assert_eq!(read_tags(&path).unwrap().cover.unwrap().bytes, head.len());
}

/// A copy whose tags would grow past what the reader reads is refused once written.
#[test]
fn a_cover_that_makes_the_tags_too_large_is_refused() {
    let dir = TempDir::new("tags-too-large");
    let path = copy(&dir, "v24.mp3", "song.mp3");
    let mut tagged = lofty::read_from_path(&path).unwrap();
    tagged.primary_tag_mut().unwrap().push_picture(
        lofty::picture::Picture::unchecked(vec![0; 23 * 1024 * 1024])
            .pic_type(lofty::picture::PictureType::Artist)
            .mime_type(lofty::picture::MimeType::Png)
            .build(),
    );
    tagged.save_to_path(&path, WriteOptions::default()).unwrap();
    read_tags(&path).unwrap();
    let mut large = fs::read(image_file(&dir, "small.png", 4, 4)).unwrap();
    large.resize(usize::try_from(COVER_LIMIT).unwrap(), 0);
    let image = dir.0.join("large.png");
    fs::write(&image, &large).unwrap();
    let error = edit(&path, AudioFormat::Mp3, &cover(&image)).unwrap_err();
    assert_eq!(error, WriteError::TooLarge);
}

#[test]
fn the_page_names_a_cover_and_never_sends_its_path() {
    let named: TagEdit<u64> =
        serde_json::from_str(r#"{"cover":{"change":"set","value":7}}"#).unwrap();
    assert_eq!(named.cover, Change::Set(7));
    let path = r#"{"cover":{"change":"set","value":"C:/Music/front.png"}}"#;
    assert!(serde_json::from_str::<TagEdit<u64>>(path).is_err());
    let cleared: TagEdit<u64> = serde_json::from_str(r#"{"cover":{"change":"clear"}}"#).unwrap();
    assert_eq!(cleared.cover, Change::Clear);

    let dir = TempDir::new("tags-cover-named");
    let png = image_file(&dir, "front.png", 20, 10);
    let mut loads = 0;
    let loaded = named
        .with_cover(|id| {
            loads += 1;
            assert_eq!(id, 7);
            load_cover(&png)
        })
        .unwrap();
    assert_eq!(loads, 1);
    let Change::Set(image) = &loaded.cover else {
        panic!("the cover was dropped");
    };
    assert_eq!((image.width(), image.height()), (20, 10));
    assert_eq!(image.bytes(), fs::read(&png).unwrap());
    let refused = TagEdit::<u64> {
        cover: Change::Set(1),
        ..TagEdit::default()
    }
    .with_cover(|_| Err::<CoverImage, _>(WriteError::Value("gone")));
    assert_eq!(refused, Err(WriteError::Value("gone")));
    let untouched = cleared
        .with_cover(|_| -> Result<CoverImage, WriteError> { panic!("nothing to load") })
        .unwrap();
    assert_eq!(untouched.cover, Change::Clear);
}

/// A cover's width and height are as it is shown, after a JPEG's orientation.
#[test]
fn a_loaded_cover_has_its_shown_size() {
    let dir = TempDir::new("tags-cover-size");
    let jpeg = image_file(&dir, "front.jpg", 12, 30);
    let image = load_cover(&jpeg).unwrap();
    assert_eq!((image.width(), image.height()), (12, 30));
    assert_eq!(image.bytes(), fs::read(&jpeg).unwrap());
}

/// FFprobe, an independent reader, sees the new cover as the file's attached picture. Runs
/// when `CONVERTIT_FFPROBE` is set.
#[test]
fn ffprobe_sees_the_new_cover() {
    let Some(ffprobe) = std::env::var_os("CONVERTIT_FFPROBE") else {
        eprintln!("skipped: CONVERTIT_FFPROBE is not set");
        return;
    };
    let dir = TempDir::new("tags-ffprobe-cover");
    let png = image_file(&dir, "new.png", 20, 10);
    for (name, format) in [
        ("v24.mp3", AudioFormat::Mp3),
        ("aac.m4a", AudioFormat::M4a),
        ("tone.flac", AudioFormat::Flac),
    ] {
        let path = copy(&dir, name, name);
        edit(&path, format, &cover(&png)).unwrap();
        let output = Command::new(&ffprobe)
            .args([
                "-v",
                "error",
                "-of",
                "json",
                "-show_entries",
                "stream=codec_name:stream_disposition=attached_pic",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert!(output.status.success(), "{name}");
        let found: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let streams = found["streams"].as_array().unwrap();
        let pictures: Vec<_> = streams
            .iter()
            .filter(|stream| stream["disposition"]["attached_pic"] == 1)
            .collect();
        assert_eq!(pictures.len(), 1, "{name}: {streams:?}");
        assert_eq!(pictures[0]["codec_name"], "png", "{name}");
    }
}

/// The cover art items of an MP3's APE tag, by key, with each image's data.
fn ape_art(path: &Path) -> Vec<(String, Vec<u8>)> {
    let mp3 = mp3_tags(path);
    let Some(ape) = mp3.ape() else {
        return Vec::new();
    };
    ape.into_iter()
        .filter(|item| item.key().starts_with("Cover Art"))
        .map(|item| {
            let ItemValue::Binary(bytes) = item.value() else {
                panic!("{} is not binary", item.key());
            };
            let picture = lofty::picture::Picture::from_ape_bytes(item.key(), bytes).unwrap();
            (item.key().to_owned(), picture.data().to_vec())
        })
        .collect()
}

/// lofty's generic view leaves APE images out, so they are changed as items.
#[test]
fn an_mp3s_ape_cover_art_gets_the_same_change() {
    let dir = TempDir::new("tags-ape-cover");
    let png = image_file(&dir, "new.png", 20, 10);
    let new = fs::read(&png).unwrap();
    let old = fs::read(image_file(&dir, "old.png", 4, 4)).unwrap();
    let item = |kind: lofty::picture::PictureType| {
        let bytes = lofty::picture::Picture::unchecked(old.clone())
            .pic_type(kind)
            .mime_type(lofty::picture::MimeType::Png)
            .build()
            .as_ape_bytes();
        ApeItem::new(kind.as_ape_key().unwrap().into(), ItemValue::Binary(bytes)).unwrap()
    };
    let tagged = |name: &str, kinds: &[lofty::picture::PictureType]| {
        let path = copy(&dir, "v24.mp3", name);
        let mut ape = ApeTag::default();
        ape.set_title("Old".into());
        for kind in kinds {
            ape.insert(item(*kind));
        }
        ape.save_to_path(&path, WriteOptions::default()).unwrap();
        path
    };
    let front = ("Cover Art (Front)".to_owned(), new.clone());
    let back = ("Cover Art (Back)".to_owned(), old.clone());
    use lofty::picture::PictureType::{CoverBack, CoverFront};

    let path = tagged("both.mp3", &[CoverFront, CoverBack]);
    let sound = audio(&path, AudioFormat::Mp3);
    edit(&path, AudioFormat::Mp3, &cover(&png)).unwrap();
    let mut art = ape_art(&path);
    art.sort();
    assert_eq!(art, [back.clone(), front.clone()]);
    assert_eq!(
        mp3_tags(&path).ape().unwrap().title().as_deref(),
        Some("Old")
    );
    let clear = TagEdit {
        cover: Change::Clear,
        ..TagEdit::default()
    };
    edit(&path, AudioFormat::Mp3, &clear).unwrap();
    assert_eq!(ape_art(&path), []);
    assert_eq!(
        mp3_tags(&path).ape().unwrap().title().as_deref(),
        Some("Old")
    );
    assert_eq!(audio(&path, AudioFormat::Mp3), sound);

    // A back cover alone is what a player shows, so it is replaced.
    let path = tagged("back.mp3", &[CoverBack]);
    edit(&path, AudioFormat::Mp3, &cover(&png)).unwrap();
    assert_eq!(ape_art(&path), [front]);
    // An APE tag without cover art does not get one: ID3v2 has it.
    let path = tagged("none.mp3", &[]);
    edit(&path, AudioFormat::Mp3, &cover(&png)).unwrap();
    assert_eq!(ape_art(&path), []);
    assert_eq!(read_tags(&path).unwrap().cover.unwrap().width, Some(20));
}

/// An image of `width` by `height` whose pixels do not compress, so they fill most of the file.
fn noisy(width: u32, height: u32) -> image::RgbImage {
    image::RgbImage::from_fn(width, height, |x, y| {
        let v = (x.wrapping_mul(7919) ^ y.wrapping_mul(104_729)).wrapping_mul(2_654_435_761);
        image::Rgb([(v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8])
    })
}

/// Headers that read are not enough: the pixels must decode.
#[test]
fn a_cover_whose_pixels_do_not_decode_is_refused() {
    let dir = TempDir::new("tags-broken-cover");
    let path = copy(&dir, "v24.mp3", "song.mp3");
    let whole_jpeg = dir.0.join("whole.jpg");
    noisy(64, 64).save(&whole_jpeg).unwrap();
    let jpeg = fs::read(&whole_jpeg).unwrap();
    let cut_jpeg = dir.0.join("cut.jpg");
    fs::write(&cut_jpeg, &jpeg[..jpeg.len() * 2 / 3]).unwrap();
    let whole_png = dir.0.join("whole.png");
    noisy(64, 64).save(&whole_png).unwrap();
    let mut png = fs::read(&whole_png).unwrap();
    let idat = png.windows(4).position(|w| w == b"IDAT").unwrap() + 4;
    for byte in &mut png[idat + 20..idat + 60] {
        *byte ^= 0x5A;
    }
    let broken_png = dir.0.join("broken.png");
    fs::write(&broken_png, &png).unwrap();
    for image in [&cut_jpeg, &broken_png] {
        let size = image::ImageReader::open(image)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .into_dimensions();
        assert_eq!(
            size.ok(),
            Some((64, 64)),
            "{}: headers read",
            image.display()
        );
        let error = load_cover(image).unwrap_err();
        assert_eq!(
            error,
            WriteError::Value("The cover image could not be read."),
            "{}",
            image.display()
        );
    }
    edit(&path, AudioFormat::Mp3, &cover(&whole_jpeg)).unwrap();
    edit(&path, AudioFormat::Mp3, &cover(&whole_png)).unwrap();
}

#[test]
fn a_cover_of_more_than_100_megapixels_is_refused() {
    let dir = TempDir::new("tags-huge-cover");
    let image = dir.0.join("huge.png");
    image::GrayImage::new(10_001, 10_000).save(&image).unwrap();
    assert!(fs::metadata(&image).unwrap().len() < COVER_LIMIT);
    let error = load_cover(&image).unwrap_err();
    assert_eq!(
        error,
        WriteError::Value(
            "The cover image has too many pixels: it must be at most 100 megapixels."
        )
    );
}

/// `jpeg`, a baseline JPEG, with its frame marked as extended sequential instead: the same
/// image, whose header says SOF1 where it said SOF0.
fn as_sof1(jpeg: &[u8]) -> Vec<u8> {
    let mut bytes = jpeg.to_vec();
    // After the start of image, each segment is a marker and a big-endian length.
    let mut at = 2;
    loop {
        assert_eq!(bytes[at], 0xFF, "a JPEG segment starts at {at}");
        if bytes[at + 1] == 0xC0 {
            bytes[at + 1] = 0xC1;
            return bytes;
        }
        at += 2 + usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
    }
}

/// FLAC and Vorbis comments declare a new cover's size and colour depth, two channels
/// for grey with alpha.
#[test]
fn a_new_cover_declares_its_size_and_depth() {
    let dir = TempDir::new("tags-cover-depth");
    let options = || ParseOptions::new().read_properties(false);
    let grey_alpha = dir.0.join("grey.png");
    image::GrayAlphaImage::new(5, 3).save(&grey_alpha).unwrap();
    let rgba = dir.0.join("rgba.png");
    image::RgbaImage::new(6, 2).save(&rgba).unwrap();
    let rgb = dir.0.join("rgb.jpg");
    image::RgbImage::new(7, 4).save(&rgb).unwrap();
    // The same JPEG marked as extended sequential (SOF1), whose header lofty does not read.
    let extended = dir.0.join("extended.jpg");
    fs::write(&extended, as_sof1(&fs::read(&rgb).unwrap())).unwrap();
    for (image, size, depth) in [
        (&grey_alpha, (5, 3), 16),
        (&rgba, (6, 2), 32),
        (&rgb, (7, 4), 24),
        (&extended, (7, 4), 24),
    ] {
        let path = copy(&dir, "tone.flac", "song.flac");
        edit(&path, AudioFormat::Flac, &cover(image)).unwrap();
        let flac = FlacFile::read_from(&mut File::open(&path).unwrap(), options()).unwrap();
        let info = flac.pictures()[0].1;
        assert_eq!((info.width, info.height), size, "{}", image.display());
        assert_eq!(info.color_depth, depth, "{}", image.display());
        let path = copy(&dir, "vorbis.ogg", "song.ogg");
        edit(&path, AudioFormat::OggVorbis, &cover(image)).unwrap();
        let ogg = VorbisFile::read_from(&mut File::open(&path).unwrap(), options()).unwrap();
        let info = ogg.vorbis_comments().pictures()[0].1;
        assert_eq!(info.color_depth, depth, "{}", image.display());
    }
}
