use super::*;
use std::cell::{Cell, RefCell};

use crate::audio_tags::read_tags;
use crate::audio_tags::write::Change;
use crate::pdf_info::test_pdf::TempDir;

/// The fixture `from` copied into `dir` as `to`.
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

/// The names in `dir`, sorted.
fn names(dir: &TempDir) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(&dir.0)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn titled(title: &str) -> TagEdit {
    TagEdit {
        title: Change::Set(title.to_owned()),
        ..TagEdit::default()
    }
}

const NEVER: &dyn Fn() -> bool = &|| false;

#[test]
fn a_tagged_copy_is_saved_beside_its_source_which_stays_as_it_was() {
    for fixture in [
        "v24.mp3",
        "v23.mp3",
        "aac.m4a",
        "tone.flac",
        "vorbis.ogg",
        "tone.opus",
    ] {
        let dir = TempDir::new("tag-copy");
        let extension = Path::new(fixture).extension().unwrap().to_str().unwrap();
        let source = copy(&dir, fixture, &format!("Song ü.{extension}"));
        let before = fs::read(&source).unwrap();
        let JobEnd::Finished { output, .. } = tag_copy(&source, &titled("أغنية"), NEVER)
        else {
            panic!("{fixture}: no copy");
        };
        assert_eq!(
            output,
            dir.0.join(format!("Song ü tagged.{extension}")),
            "{fixture}"
        );
        assert_eq!(
            read_tags(&output).unwrap().title.as_deref(),
            Some("أغنية"),
            "{fixture}"
        );
        assert_eq!(
            fs::read(&source).unwrap(),
            before,
            "{fixture}: the source changed"
        );
        assert_eq!(
            names(&dir),
            [
                format!("Song ü tagged.{extension}"),
                format!("Song ü.{extension}")
            ],
            "{fixture}: something else was left"
        );
    }
}

#[test]
fn a_copy_takes_a_free_name_and_a_lowercase_extension() {
    let dir = TempDir::new("tag-names");
    let source = copy(&dir, "v24.mp3", "SONG.MP3");
    let first = tag_copy(&source, &titled("One"), NEVER);
    let second = tag_copy(&source, &titled("Two"), NEVER);
    let (JobEnd::Finished { output: first, .. }, JobEnd::Finished { output: second, .. }) =
        (first, second)
    else {
        panic!("no copies");
    };
    assert_eq!(first, dir.0.join("SONG tagged.mp3"));
    assert_eq!(second, dir.0.join("SONG tagged (1).mp3"));
    assert_eq!(read_tags(&first).unwrap().title.as_deref(), Some("One"));
    assert_eq!(read_tags(&second).unwrap().title.as_deref(), Some("Two"));
}

#[test]
fn a_file_that_cannot_be_tagged_is_refused_and_leaves_nothing() {
    let dir = TempDir::new("tag-refused");
    let fake = dir.0.join("fake.mp3");
    fs::write(&fake, b"not really audio, only text in a file named mp3").unwrap();
    let text = dir.0.join("notes.txt");
    fs::write(&text, b"notes").unwrap();
    let missing = dir.0.join("missing.flac");
    for (path, message) in [
        (&fake, TagError::NotItsType.message()),
        (&text, TagError::Unsupported.message()),
        (&missing, "This file could not be read."),
    ] {
        let end = tag_copy(path, &titled("Title"), NEVER);
        assert!(
            matches!(&end, JobEnd::Failed { message: got, cleaned: true } if got == message),
            "{}: {end:?}",
            path.display()
        );
    }
    assert_eq!(names(&dir), ["fake.mp3", "notes.txt"]);
}

#[test]
fn a_value_the_tags_cannot_hold_is_refused_before_anything_is_made() {
    let dir = TempDir::new("tag-value");
    let source = copy(&dir, "v24.mp3", "song.mp3");
    let edit = TagEdit {
        track: Change::Set(0),
        ..TagEdit::default()
    };
    let end = tag_copy(&source, &edit, NEVER);
    assert!(
        matches!(&end, JobEnd::Failed { message, cleaned: true } if message == "The track number must be from 1 to 9999."),
        "{end:?}"
    );
    assert_eq!(names(&dir), ["song.mp3"]);
}

#[test]
fn a_stopped_copy_leaves_nothing_at_any_step() {
    // Stop is asked before the copy is made, after it is copied, and after it is tagged.
    for asked in 1..=3 {
        let dir = TempDir::new("tag-stop");
        let source = copy(&dir, "tone.flac", "song.flac");
        let calls = Cell::new(0);
        let stop = || {
            calls.set(calls.get() + 1);
            calls.get() >= asked
        };
        let end = tag_copy(&source, &titled("Title"), &stop);
        assert!(
            matches!(end, JobEnd::Cancelled { cleaned: true }),
            "stopped at {asked}: {end:?}"
        );
        assert_eq!(names(&dir), ["song.flac"], "stopped at {asked}");
    }
}

#[test]
fn only_files_in_the_selection_and_each_once_can_be_saved() {
    let selection = [PathBuf::from("a.mp3"), PathBuf::from("b.flac")];
    assert_eq!(
        chosen(&selection, &[1, 0]).unwrap(),
        [(1, selection[1].clone()), (0, selection[0].clone())]
    );
    let changed = Err("The chosen files changed. Choose them again.".to_string());
    assert_eq!(chosen(&selection, &[2]), changed);
    assert_eq!(chosen(&selection, &[0, 0]), changed);
    assert_eq!(
        chosen(&selection, &[]),
        Err("Choose the files to save tagged copies of.".to_string())
    );
}

#[test]
fn a_save_reports_each_file_and_goes_on_after_a_refusal() {
    let dir = TempDir::new("tag-save");
    let good = copy(&dir, "v24.mp3", "good.mp3");
    let fake = dir.0.join("fake.mp3");
    fs::write(&fake, b"text").unwrap();
    let ogg = copy(&dir, "vorbis.ogg", "last.ogg");
    let updates = RefCell::new(Vec::new());
    save_all(
        &[(4, good), (7, fake), (9, ogg)],
        &titled("Title"),
        &AtomicBool::new(false),
        NEVER,
        &|update| updates.borrow_mut().push(update),
    );
    assert_eq!(
        updates.into_inner(),
        [
            TagUpdate::Started { count: 3 },
            TagUpdate::File {
                index: 4,
                saved: Some("good tagged.mp3".into()),
                error: None,
                cleaned: true,
            },
            TagUpdate::File {
                index: 7,
                saved: None,
                error: Some(TagError::NotItsType.message().into()),
                cleaned: true,
            },
            TagUpdate::File {
                index: 9,
                saved: Some("last tagged.ogg".into()),
                error: None,
                cleaned: true,
            },
            TagUpdate::Done,
        ]
    );
}

#[test]
fn a_stopped_save_ends_as_cancelled_and_saves_no_more() {
    let dir = TempDir::new("tag-save-stop");
    let first = copy(&dir, "v24.mp3", "first.mp3");
    let second = copy(&dir, "v23.mp3", "second.mp3");
    let updates = RefCell::new(Vec::new());
    let saved = Cell::new(false);
    save_all(
        &[(0, first), (1, second)],
        &titled("Title"),
        &AtomicBool::new(false),
        &|| saved.get(),
        &|update| {
            saved.set(matches!(update, TagUpdate::File { .. }));
            updates.borrow_mut().push(update);
        },
    );
    assert_eq!(
        updates.into_inner(),
        [
            TagUpdate::Started { count: 2 },
            TagUpdate::File {
                index: 0,
                saved: Some("first tagged.mp3".into()),
                error: None,
                cleaned: true,
            },
            TagUpdate::Cancelled { cleaned: true },
        ]
    );
    assert_eq!(names(&dir), ["first tagged.mp3", "first.mp3", "second.mp3"]);
}

/// Stopped while a file is being copied: that copy is removed and the run ends.
#[test]
fn a_save_stopped_inside_a_file_removes_its_copy() {
    let dir = TempDir::new("tag-save-inside");
    let only = copy(&dir, "tone.opus", "only.opus");
    let updates = RefCell::new(Vec::new());
    let asked = Cell::new(0);
    save_all(
        &[(0, only)],
        &titled("Title"),
        &AtomicBool::new(false),
        // Before the file, then inside it.
        &|| {
            asked.set(asked.get() + 1);
            asked.get() > 2
        },
        &|update| updates.borrow_mut().push(update),
    );
    assert_eq!(
        updates.into_inner(),
        [
            TagUpdate::Started { count: 1 },
            TagUpdate::Cancelled { cleaned: true },
        ]
    );
    assert_eq!(names(&dir), ["only.opus"]);
}

#[test]
fn a_cover_is_named_by_its_number_and_only_the_latest_is_taken() {
    let dir = TempDir::new("tag-cover");
    let png = dir.0.join("front.png");
    image::RgbImage::new(20, 10).save(&png).unwrap();
    let state = TagState::default();
    assert_eq!(
        state.load_cover(1),
        Err("Choose the cover image again.".into())
    );
    let first = state.choose_cover(png.clone()).unwrap();
    let second = state.choose_cover(png.clone()).unwrap();
    assert_ne!(first, second);
    assert_eq!(
        state.load_cover(first),
        Err("Choose the cover image again.".into())
    );
    let image = state.load_cover(second).unwrap();
    assert_eq!((image.width(), image.height()), (20, 10));
    // The image is read again when the copies are saved, so one that went bad is refused.
    fs::write(&png, b"no longer an image").unwrap();
    assert_eq!(
        state.load_cover(second),
        Err("The cover must be a JPEG or PNG image.".into())
    );
}

#[test]
fn a_new_selection_waits_for_a_running_save_and_zero_is_never_a_run() {
    let state = TagState::default();
    assert_eq!(state.replace(vec![PathBuf::from("a.mp3")]), Ok(1));
    let running = claim(&state.running).unwrap();
    assert_eq!(state.replace(Vec::new()), Err(RUNNING.into()));
    drop(running);
    assert_eq!(state.replace(Vec::new()), Ok(2));
    assert!(!state.stopped(0));
    state.cancel_run.store(5, Ordering::Release);
    assert!(state.stopped(5));
    assert!(!state.stopped(6));
}
