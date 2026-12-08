use super::*;
use std::cell::{Cell, RefCell};
use std::fs;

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

/// A ledger in memory: what is recorded now, and everything ever recorded.
#[derive(Default)]
struct Book {
    kept: RefCell<Vec<Partial>>,
    ever: Cell<usize>,
    refuse: bool,
}

impl Ledger for Book {
    fn record(&self, partial: &Partial) -> Result<(), String> {
        if self.refuse {
            return Err("The job history could not be saved.".into());
        }
        // The file is still deleting itself: it is recorded before it is kept.
        assert!(partial.path.exists());
        self.kept.borrow_mut().push(partial.clone());
        self.ever.set(self.ever.get() + 1);
        Ok(())
    }

    fn forget(&self, partial: &Partial) {
        assert!(!partial.path.exists(), "forgotten while still there");
        self.kept.borrow_mut().retain(|kept| kept != partial);
    }
}

/// Copies with a fresh ledger, and checks it holds nothing afterwards.
fn tagged(source: &Path, edit: &TagEdit, stop: &dyn Fn() -> bool) -> JobEnd {
    let book = Book::default();
    let end = tag_copy(source, edit, &book, stop);
    assert!(book.kept.borrow().is_empty(), "{end:?} left a record");
    end
}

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
        let JobEnd::Finished { output, .. } = tagged(&source, &titled("أغنية"), NEVER) else {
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
    let first = tagged(&source, &titled("One"), NEVER);
    let second = tagged(&source, &titled("Two"), NEVER);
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
        let end = tagged(path, &titled("Title"), NEVER);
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
    let end = tagged(&source, &edit, NEVER);
    assert!(
        matches!(&end, JobEnd::Failed { message, cleaned: true } if message == "The track number must be from 1 to 9999."),
        "{end:?}"
    );
    assert_eq!(names(&dir), ["song.mp3"]);
}

#[test]
fn a_stopped_copy_leaves_nothing_at_any_step() {
    // Stop is asked before the copy is made, after each chunk is copied, after it is copied,
    // and after it is tagged.
    for asked in 1..=4 {
        let dir = TempDir::new("tag-stop");
        let source = copy(&dir, "tone.flac", "song.flac");
        let calls = Cell::new(0);
        let stop = || {
            calls.set(calls.get() + 1);
            calls.get() >= asked
        };
        let end = tagged(&source, &titled("Title"), &stop);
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
    let last = save_all(
        &[(4, good), (7, fake), (9, ogg)],
        &titled("Title"),
        &Book::default(),
        &AtomicBool::new(false),
        NEVER,
        &|update| updates.borrow_mut().push(update),
    );
    updates.borrow_mut().push(last);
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
    let last = save_all(
        &[(0, first), (1, second)],
        &titled("Title"),
        &Book::default(),
        &AtomicBool::new(false),
        &|| saved.get(),
        &|update| {
            saved.set(matches!(update, TagUpdate::File { .. }));
            updates.borrow_mut().push(update);
        },
    );
    updates.borrow_mut().push(last);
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
    let last = save_all(
        &[(0, only)],
        &titled("Title"),
        &Book::default(),
        &AtomicBool::new(false),
        // Before the file, then inside it.
        &|| {
            asked.set(asked.get() + 1);
            asked.get() > 2
        },
        &|update| updates.borrow_mut().push(update),
    );
    updates.borrow_mut().push(last);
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
    let chosen = write::load_cover(&png).unwrap();
    let first = state.choose_cover(chosen.clone()).unwrap();
    let second = state.choose_cover(chosen.clone()).unwrap();
    assert_ne!(first, second);
    assert_eq!(
        state.load_cover(first),
        Err("Choose the cover image again.".into())
    );
    assert_eq!(state.load_cover(second), Ok(chosen.clone()));
    // The image saved is the one chosen and previewed, whatever becomes of its file.
    image::RgbImage::new(30, 30).save(&png).unwrap();
    assert_ne!(write::load_cover(&png).unwrap(), chosen);
    assert_eq!(state.load_cover(second), Ok(chosen.clone()));
    fs::write(&png, b"no longer an image").unwrap();
    assert_eq!(state.load_cover(second), Ok(chosen));
}

#[test]
fn a_preview_a_newer_one_replaced_is_dropped_before_it_is_made() {
    let state = TagState::default();
    let first = state.ask_preview();
    let second = state.ask_preview();
    let made = Cell::new(0);
    let make = || {
        made.set(made.get() + 1);
        Ok(())
    };
    assert_eq!(state.latest_preview(first, make), Err(REPLACED.into()));
    assert_eq!(made.get(), 0);
    assert_eq!(state.latest_preview(second, make), Ok(()));
    assert_eq!(made.get(), 1);
}

#[test]
fn previews_are_made_one_at_a_time_and_those_waiting_give_way_to_the_latest() {
    let state = TagState::default();
    let made = AtomicU64::new(0);
    let asked = state.ask_preview();
    std::thread::scope(|scope| {
        // A preview is being made: the next waits for it.
        let turn = state.previewing.lock().unwrap();
        let waiting = scope.spawn(|| {
            state.latest_preview(asked, || {
                made.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        });
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(made.load(Ordering::SeqCst), 0);
        // Before its turn comes, the user ticks another file.
        let latest = state.ask_preview();
        drop(turn);
        assert_eq!(waiting.join().unwrap(), Err(REPLACED.into()));
        assert_eq!(made.load(Ordering::SeqCst), 0);
        assert_eq!(
            state.latest_preview(latest, || {
                made.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }),
            Ok(())
        );
    });
    assert_eq!(made.load(Ordering::SeqCst), 1);
    // A preview that panics does not stop the next.
    let latest = state.ask_preview();
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        state.one_preview_at_a_time(|| panic!("a bad image"))
    }));
    assert!(panicked.is_err());
    assert_eq!(state.latest_preview(latest, || Ok(7)), Ok(7));
}

#[test]
fn a_new_selection_waits_for_a_running_save_and_zero_is_never_a_run() {
    let state = TagState::default();
    assert_eq!(state.replace(vec![PathBuf::from("a.mp3")]), Ok(1));
    let running = claim(&state.running).unwrap();
    assert_eq!(state.replace(Vec::new()), Err(RUNNING.into()));
    drop(running);
    assert_eq!(state.replace(Vec::new()), Ok(2));
    assert!(state.start(0).is_err());
    state.cancel(0);
    state.start(5).unwrap();
    assert!(!state.stopped());
    state.cancel(5);
    assert!(state.stopped());
    assert!(!state.finish());
}

#[test]
fn a_late_stop_for_another_save_never_undoes_or_makes_a_stop() {
    let state = TagState::default();
    state.start(42).unwrap();
    // A Stop for an earlier save arrives while this one runs: it is ignored.
    state.cancel(41);
    assert!(!state.stopped());
    state.cancel(42);
    // And one arriving after this save's own Stop does not undo it.
    state.cancel(41);
    assert!(state.stopped());
    state.finish();
    // After a save ends, a late Stop for it does not stop the next.
    state.cancel(42);
    state.start(43).unwrap();
    assert!(!state.stopped());
    state.finish();
    // A Stop sent before its save started still stops it, once.
    state.cancel(44);
    state.start(44).unwrap();
    assert!(state.stopped());
    state.finish();
    state.start(45).unwrap();
    assert!(!state.stopped());
    state.finish();
    // A late Stop for the last save, after an early Stop for the next, keeps the early one.
    state.cancel(46);
    state.cancel(45);
    state.start(46).unwrap();
    assert!(state.stopped());
    state.finish();
    // However many late ones follow it, for saves that ran or were refused, however long ago.
    let version = state.replace(Vec::new()).unwrap();
    let late: Vec<u64> = (100..100 + 1000).collect();
    for &run in &late {
        if run % 2 == 0 {
            state.start(run).unwrap();
            state.finish();
        } else {
            assert!(state.admit(version + 1, run, &[]).is_err());
        }
    }
    state.cancel(47);
    for &run in &late {
        state.cancel(run);
    }
    state.start(47).unwrap();
    assert!(state.stopped());
    state.finish();
    // A Stop kept for a save that is then refused is dropped with it.
    state.cancel(48);
    assert!(state.admit(version + 1, 48, &[]).is_err());
    state.start(49).unwrap();
    assert!(!state.stopped());
    state.finish();
    // A Stop for the next save, sent while another save runs, still stops it.
    state.start(51).unwrap();
    state.cancel(52);
    assert!(!state.stopped());
    state.finish();
    state.start(52).unwrap();
    assert!(state.stopped());
    state.finish();
    // Stops for saves never asked for do not push out one kept before them.
    state.cancel(50);
    for never in 5000..5000 + 2 * EARLY_STOPS as u64 {
        state.cancel(never);
    }
    state.start(53).unwrap();
    state.finish();
    state.start(50).unwrap();
    assert!(state.stopped());
    state.finish();
}

#[test]
fn a_save_lets_the_next_in_before_it_says_it_ended() {
    let dir = TempDir::new("tag-next");
    let song = copy(&dir, "v24.mp3", "song.mp3");
    let state = TagState::default();
    let version = state.replace(vec![song]).unwrap();
    let (paths, running) = state.admit(version, 1, &[0]).unwrap();
    // While it runs, neither another save nor a new selection gets in.
    assert_eq!(state.admit(version, 2, &[0]).err(), Some(RUNNING.into()));
    let heard = RefCell::new(Vec::new());
    let close = run_save(
        &state,
        running,
        &paths,
        &titled("Title"),
        &Book::default(),
        &|update| {
            if update == TagUpdate::Done {
                // The page starts the next save, and chooses other files, as soon as it hears.
                let next = state
                    .admit(version, 2, &[0])
                    .map(|(_, running)| state.end(running));
                heard.borrow_mut().push(next.is_ok());
                heard.borrow_mut().push(state.replace(Vec::new()).is_ok());
            }
        },
    );
    assert!(!close);
    assert_eq!(heard.into_inner(), [true, true]);
}

#[test]
fn closing_the_window_stops_a_save_and_waits_for_it() {
    let state = TagState::default();
    // Nothing runs: the window closes now.
    assert!(!state.stop_for_close());
    state.start(7).unwrap();
    assert!(state.stop_for_close());
    assert!(state.stopped());
    // The save ends, and closes the window; the next does not.
    assert!(state.finish());
    state.start(8).unwrap();
    assert!(!state.finish());
}

#[test]
fn a_copy_is_recorded_while_it_exists_and_forgotten_once_it_is_gone() {
    let dir = TempDir::new("tag-ledger");
    let source = copy(&dir, "v24.mp3", "song.mp3");
    let fake = dir.0.join("fake.mp3");
    fs::write(&fake, b"text").unwrap();
    // Saved, refused, and stopped: each was recorded once, and none is recorded after.
    for (path, stop) in [
        (&source, NEVER),
        (&fake, NEVER),
        (&source, &(|| true) as &dyn Fn() -> bool),
    ] {
        let book = Book::default();
        let stopped_late = Cell::new(0);
        let stop_after_start = || {
            stopped_late.set(stopped_late.get() + 1);
            stopped_late.get() > 1 && stop()
        };
        tag_copy(path, &titled("Title"), &book, &stop_after_start);
        assert_eq!(book.ever.get(), 1);
        assert!(book.kept.borrow().is_empty());
    }
    // A copy that cannot be recorded is not made.
    let book = Book {
        refuse: true,
        ..Book::default()
    };
    let end = tag_copy(&source, &titled("Title"), &book, NEVER);
    assert!(
        matches!(end, JobEnd::Failed { cleaned: true, .. }),
        "{end:?}"
    );
    assert_eq!(names(&dir), ["fake.mp3", "song tagged.mp3", "song.mp3"]);
}

/// The process ends after the copy's file is kept and before it is published: the next
/// launch removes it.
#[test]
fn a_copy_a_crash_leaves_is_removed_at_the_next_launch() {
    let dir = TempDir::new("tag-crash");
    let jobs = dir.0.join("jobs");
    let history = JobHistory::new(Some(jobs.clone()));
    let (reserved, _) = reserve(&dir.0, &history).unwrap();
    let temp = reserved.temp_path().to_path_buf();
    fs::write(&temp, b"half a copy").unwrap();
    reserved.abandon();
    drop(history);
    assert!(temp.exists());
    JobHistory::new(Some(jobs)).with(|_| Ok(())).unwrap();
    assert!(!temp.exists());
}

#[test]
fn a_file_another_program_writes_is_refused_and_none_can_write_it_while_copied() {
    let dir = TempDir::new("tag-writer");
    let source = copy(&dir, "tone.flac", "song.flac");
    let writer = OpenOptions::new().write(true).open(&source).unwrap();
    let end = tagged(&source, &titled("Title"), NEVER);
    assert!(
        matches!(&end, JobEnd::Failed { message, cleaned: true } if message == IN_USE),
        "{end:?}"
    );
    assert_eq!(names(&dir), ["song.flac"]);
    drop(writer);
    // While it is copied, opening it to write fails.
    let refused = Cell::new(0);
    let try_to_write = || {
        let open = OpenOptions::new().write(true).open(&source);
        if open.is_err_and(|error| error.raw_os_error() == Some(32)) {
            refused.set(refused.get() + 1);
        }
        false
    };
    assert!(matches!(
        tagged(&source, &titled("Title"), &try_to_write),
        JobEnd::Finished { .. }
    ));
    // After its one chunk. Before the file is opened, and once it is copied, it is free.
    assert_eq!(refused.get(), 1);
    assert!(OpenOptions::new().write(true).open(&source).is_ok());
}

#[test]
fn stop_is_heard_while_a_large_file_is_copied() {
    let dir = TempDir::new("tag-large");
    let source = dir.0.join("long.mp3");
    fs::write(&source, vec![0; 3 * CHUNK + 5]).unwrap();
    // Asked once before the copy and once after each of its four chunks, then before
    // tagging, which fails as this is not an MP3, and as the failed copy is removed.
    let asked = Cell::new(0);
    let count = || {
        asked.set(asked.get() + 1);
        false
    };
    assert!(matches!(
        tagged(&source, &titled("Title"), &count),
        JobEnd::Failed { .. }
    ));
    assert_eq!(asked.get(), 7);
    // Stopped after the first chunk: the copy is removed.
    let asked = Cell::new(0);
    let stop = || {
        asked.set(asked.get() + 1);
        asked.get() == 2
    };
    let end = tagged(&source, &titled("Title"), &stop);
    assert!(
        matches!(end, JobEnd::Cancelled { cleaned: true }),
        "{end:?}"
    );
    assert_eq!(names(&dir), ["long.mp3"]);
}

#[test]
fn base64_is_standard_with_padding() {
    for (bytes, text) in [
        (&b""[..], ""),
        (b"f", "Zg=="),
        (b"fo", "Zm8="),
        (b"foo", "Zm9v"),
        (b"foob", "Zm9vYg=="),
        (b"fooba", "Zm9vYmE="),
        (b"foobar", "Zm9vYmFy"),
        (&[0xFB, 0xFF, 0xBF], "+/+/"),
    ] {
        assert_eq!(base64(bytes), text);
    }
}

#[test]
fn a_preview_is_a_small_png_of_the_image_as_it_is_shown() {
    let mut wide = Vec::new();
    image::RgbImage::from_pixel(400, 200, image::Rgb([200, 30, 30]))
        .write_to(&mut io::Cursor::new(&mut wide), image::ImageFormat::Png)
        .unwrap();
    let png = preview_png(&wide).unwrap();
    let small = image::load_from_memory_with_format(&png, image::ImageFormat::Png).unwrap();
    assert_eq!((small.width(), small.height()), (192, 96));
    assert_eq!(small.to_rgba8().get_pixel(10, 10).0, [200, 30, 30, 255]);
    // A small image stays its own size.
    let mut tiny = Vec::new();
    image::RgbImage::new(20, 10)
        .write_to(&mut io::Cursor::new(&mut tiny), image::ImageFormat::Jpeg)
        .unwrap();
    let small = image::load_from_memory(&preview_png(&tiny).unwrap()).unwrap();
    assert_eq!((small.width(), small.height()), (20, 10));
    assert!(
        preview(&tiny)
            .unwrap()
            .starts_with("data:image/png;base64,iVBORw0KGgo")
    );
    assert_eq!(preview(b"GIF89a not shown"), None);
}

#[test]
fn a_preview_keeps_the_colour_profile_of_its_pixels() {
    use image::ImageDecoder;
    use image::ImageEncoder;
    // A stand-in profile, with the colour space at bytes 16 to 20 of its header.
    let profile = |space: &[u8; 4]| {
        let mut profile: Vec<u8> = (0..=255u8).cycle().take(400).collect();
        profile[16..20].copy_from_slice(space);
        profile
    };
    let with_profile = |image: image::DynamicImage, icc: Vec<u8>| {
        let mut png = Vec::new();
        let mut encoder = image::codecs::png::PngEncoder::new(&mut png);
        encoder.set_icc_profile(icc).unwrap();
        image.write_with_encoder(encoder).unwrap();
        png
    };
    let profile_of = |png: &[u8]| {
        image::codecs::png::PngDecoder::new(io::Cursor::new(png))
            .unwrap()
            .icc_profile()
            .unwrap()
    };
    let colour = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
        400,
        300,
        image::Rgb([10, 200, 90]),
    ));
    let rgb = profile(b"RGB ");
    let small = preview_png(&with_profile(colour.clone(), rgb.clone())).unwrap();
    assert_eq!(profile_of(&small), Some(rgb));
    let grey = image::DynamicImage::ImageLuma8(colour.to_luma8());
    let grey_profile = profile(b"GRAY");
    let small = preview_png(&with_profile(grey, grey_profile.clone())).unwrap();
    assert_eq!(profile_of(&small), Some(grey_profile));
    assert!(!image::load_from_memory(&small).unwrap().color().has_color());
    // Without a profile, none is added.
    let mut plain = Vec::new();
    colour
        .write_to(&mut io::Cursor::new(&mut plain), image::ImageFormat::Png)
        .unwrap();
    assert_eq!(profile_of(&preview_png(&plain).unwrap()), None);
}

#[test]
fn the_cover_a_file_shows_is_read_as_the_file_holds_it() {
    let dir = TempDir::new("tag-read-cover");
    let png = dir.0.join("front.png");
    image::RgbImage::new(20, 10).save(&png).unwrap();
    let untagged = copy(&dir, "untagged.mp3", "untagged.mp3");
    assert_eq!(audio_tags::read_cover(&untagged), Ok(None));
    for fixture in ["v24.mp3", "aac.m4a", "tone.flac", "vorbis.ogg"] {
        let source = copy(&dir, fixture, fixture);
        let edit = TagEdit {
            cover: Change::Set(write::load_cover(&png).unwrap()),
            ..TagEdit::default()
        };
        let JobEnd::Finished { output, .. } = tagged(&source, &edit, NEVER) else {
            panic!("{fixture}: no copy");
        };
        assert_eq!(
            audio_tags::read_cover(&output),
            Ok(Some(fs::read(&png).unwrap())),
            "{fixture}"
        );
    }
    let text = dir.0.join("notes.txt");
    fs::write(&text, b"notes").unwrap();
    assert_eq!(audio_tags::read_cover(&text), Err(TagError::Unsupported));
}
