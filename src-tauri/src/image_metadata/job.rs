//! Removes an image's metadata into a new file next to it, as a job (#129).
//!
//! The source is only read. The new file has the same format and extension, in lower case,
//! and is published as `<stem> no location.<ext>` or `<stem> no personal data.<ext>`, or
//! the first free name after it. A file with nothing to remove is skipped, and nothing is
//! written.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::{Mode, remove};
use crate::convert_job::{self, JobEnd};
use crate::image_convert;
use crate::media_split;
use crate::output_file::{PublishError, ReservedOutput};

impl Mode {
    /// What the new file's name says was removed.
    fn label(self) -> &'static str {
        match self {
            Self::Location => "no location",
            Self::All => "no personal data",
        }
    }
}

/// Removes what `mode` names from `source` into a new file next to it. `reserved` hears
/// about the temporary output before anything is written to it, and setting `cancel` stops
/// the job at the next step. Ends as finished, skipped when there is nothing to remove,
/// cancelled or failed; a failure leaves no temporary file behind.
pub fn run(
    source: &Path,
    mode: Mode,
    cancel: &AtomicBool,
    reserved: &mut dyn FnMut(&ReservedOutput) -> Result<(), String>,
) -> JobEnd {
    let cancelled = || cancel.load(Ordering::SeqCst);
    let stop = |message: String| {
        if cancelled() {
            JobEnd::Cancelled { cleaned: true }
        } else {
            JobEnd::Failed {
                message,
                cleaned: true,
            }
        }
    };
    let bytes = match image_convert::read_source(source) {
        Ok(bytes) => bytes,
        Err(message) => return stop(message),
    };
    if cancelled() {
        return JobEnd::Cancelled { cleaned: true };
    }
    let cleaned = match remove(&bytes, mode) {
        Ok(Some(cleaned)) => cleaned,
        Ok(None) => {
            let message = match mode {
                Mode::Location => "Nothing to remove: it holds no location.",
                Mode::All => "Nothing to remove: it holds no personal data.",
            };
            return JobEnd::Skipped {
                message: message.into(),
                cleaned: true,
            };
        }
        Err(_) => {
            return stop(
                "This file is not a JPEG, PNG or WebP that can be read, or its metadata is \
                 damaged, so nothing was removed."
                    .into(),
            );
        }
    };
    if cancelled() {
        return JobEnd::Cancelled { cleaned: true };
    }
    let Some(dir) = source.parent() else {
        return stop("The file has no folder.".into());
    };
    if let Err(message) = crate::free_space::check(dir, Some(cleaned.len() as u64)) {
        return stop(message);
    }
    let not_created = |error: PublishError| {
        format!("The new file could not be created next to the file. {error}")
    };
    let mut reservation = match ReservedOutput::create(dir) {
        Ok(reservation) => reservation,
        Err(error) => return stop(not_created(error)),
    };
    if let Err(message) = reserved(&reservation) {
        return convert_job::discard(reservation, cancel, message);
    }
    if let Err(error) = reservation.keep() {
        return convert_job::discard(reservation, cancel, not_created(error));
    }
    let written = image_convert::write_all(reservation.temp_path(), &cleaned)
        .map_err(|error| image_convert::not_written(error.kind()))
        .and_then(|()| {
            fs::read(reservation.temp_path())
                .map_err(|_| "The new file could not be read back.".to_string())
        })
        .and_then(|written| {
            (written == cleaned)
                .then_some(())
                .ok_or_else(|| "The new file was not written as it should be.".to_string())
        });
    if let Err(message) = written {
        return convert_job::discard(reservation, cancel, message);
    }
    if cancelled() {
        return convert_job::discard(reservation, cancel, String::new());
    }
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    let extension = source
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    // Planned from a name in another folder, so the planner does not skip the name as the
    // source's own.
    let named =
        PathBuf::from("metadata").join(media_split::named_part(&stem, mode.label(), &extension));
    convert_job::publish_planned(reservation, dir, &named, &extension)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_metadata::inspect;
    use crate::image_metadata::jpeg::tests::rich as rich_jpeg;
    use crate::image_metadata::png::tests::rich as rich_png;
    use crate::image_metadata::webp::tests::rich as rich_webp;
    use crate::pdf_info::test_pdf::TempDir;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn run_on(source: &Path, mode: Mode) -> JobEnd {
        run(source, mode, &AtomicBool::new(false), &mut |_| Ok(()))
    }

    #[test]
    fn each_format_gets_a_new_file_next_to_it_and_the_source_is_unchanged() {
        for (name, bytes) in [
            ("photo.JPG", rich_jpeg()),
            ("photo.png", rich_png()),
            ("photo.webp", rich_webp()),
        ] {
            let tmp = TempDir::new("metadata");
            let source = tmp.0.join(name);
            fs::write(&source, &bytes).unwrap();
            let (stem, extension) = name.split_once('.').unwrap();
            // The output planner writes the extension in lower case.
            let extension = extension.to_lowercase();
            for (mode, label) in [
                (Mode::Location, "no location"),
                (Mode::All, "no personal data"),
            ] {
                let JobEnd::Finished { output, .. } = run_on(&source, mode) else {
                    panic!("{name} {mode:?} did not finish");
                };
                assert_eq!(output, tmp.0.join(format!("{stem} {label}.{extension}")));
                let found = inspect(&fs::read(&output).unwrap()).unwrap();
                assert!(!found.location);
                assert_eq!(found.personal, mode == Mode::Location);
            }
            assert_eq!(fs::read(&source).unwrap(), bytes);
            // A second run takes the next free name.
            let JobEnd::Finished { output, .. } = run_on(&source, Mode::All) else {
                panic!("{name} did not finish again");
            };
            assert_eq!(
                output,
                tmp.0
                    .join(format!("{stem} no personal data (1).{extension}"))
            );
        }
    }

    #[test]
    fn nothing_to_remove_is_skipped_and_writes_nothing() {
        let tmp = TempDir::new("metadata-nothing");
        let source = tmp.0.join("plain.png");
        fs::write(&source, crate::image_metadata::png::tests::plain()).unwrap();
        for mode in [Mode::Location, Mode::All] {
            let end = run_on(&source, mode);
            assert!(
                matches!(&end, JobEnd::Skipped { message, cleaned: true } if message.starts_with("Nothing to remove")),
                "{end:?}"
            );
        }
        assert_eq!(names(&tmp.0), ["plain.png"]);
    }

    #[test]
    fn unreadable_files_fail_and_write_nothing() {
        let tmp = TempDir::new("metadata-unreadable");
        let damaged = &rich_webp()[..40];
        for (name, bytes) in [("notes.jpg", &b"not an image"[..]), ("cut.webp", damaged)] {
            fs::write(tmp.0.join(name), bytes).unwrap();
            let end = run_on(&tmp.0.join(name), Mode::All);
            assert!(
                matches!(&end, JobEnd::Failed { message, cleaned: true } if message.contains("nothing was removed")),
                "{end:?}"
            );
        }
        let missing = run_on(&tmp.0.join("missing.png"), Mode::All);
        assert!(matches!(missing, JobEnd::Failed { cleaned: true, .. }));
        assert_eq!(names(&tmp.0), ["cut.webp", "notes.jpg"]);
    }

    #[test]
    fn cancelling_leaves_nothing_behind() {
        let tmp = TempDir::new("metadata-cancel");
        let source = tmp.0.join("photo.png");
        fs::write(&source, rich_png()).unwrap();
        let end = run(&source, Mode::All, &AtomicBool::new(true), &mut |_| Ok(()));
        assert!(matches!(end, JobEnd::Cancelled { cleaned: true }));
        // Cancelled once the temporary file exists.
        let cancel = AtomicBool::new(false);
        let end = run(&source, Mode::All, &cancel, &mut |reserved| {
            assert!(reserved.temp_path().exists());
            cancel.store(true, Ordering::SeqCst);
            Ok(())
        });
        assert!(
            matches!(end, JobEnd::Cancelled { cleaned: true }),
            "{end:?}"
        );
        assert_eq!(names(&tmp.0), ["photo.png"]);
    }
}
