//! Shows what each chosen image's metadata holds before anything is removed (#129).

use std::path::{Path, PathBuf};

use serde::Serialize;
use tauri::Manager;
use tauri::ipc::Channel;

use super::{Found, inspect};
use crate::{image_convert, inputs};

/// What the Metadata page hears about the chosen files, one at a time. Carries indexes and
/// findings, never paths.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum MetadataUpdate {
    Started {
        count: usize,
        /// Which selection these results describe.
        generation: u64,
    },
    /// One file: what its metadata holds, or why it could not be read.
    File {
        index: usize,
        found: Option<Found>,
        error: Option<String>,
    },
    Done,
    /// The selection changed, so the rest of this run was skipped.
    Superseded,
}

/// Reads what the metadata of each file of selection `generation` holds, one file at a
/// time, off the event loop, and sends each to `channel` as it is read. A newer selection
/// stops the run, or prevents it when it was committed before the run began.
#[tauri::command]
pub async fn inspect_image_metadata(
    window: tauri::WebviewWindow,
    generation: u64,
    channel: Channel<MetadataUpdate>,
) -> Result<(), String> {
    if window.label() != crate::MAIN_WINDOW {
        return Err("Metadata can only be read in the main window.".into());
    }
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let selection = app.state::<crate::InputSelection>();
        let Some(paths) = selection.paths_of(generation)? else {
            let _ = channel.send(MetadataUpdate::Superseded);
            return Ok(());
        };
        read_all(
            &paths,
            generation,
            &|| selection.generation(),
            &mut read_one,
            &mut |update| {
                let _ = channel.send(update);
            },
        );
        Ok(())
    })
    .await
    .map_err(|_| "The files' metadata could not be read.".to_string())?
    .map_err(str::to_string)
}

/// Reads `paths`, the files of selection `generation`, with `read`, and sends what it
/// finds to `send`. `current` gives the selection now: once it is another, nothing more is
/// read or sent but `superseded`. It is checked again after each read, so a result read for
/// a selection replaced meanwhile is never sent.
fn read_all(
    paths: &[PathBuf],
    generation: u64,
    current: &dyn Fn() -> Option<u64>,
    read: &mut dyn FnMut(usize, &Path) -> MetadataUpdate,
    send: &mut dyn FnMut(MetadataUpdate),
) {
    send(MetadataUpdate::Started {
        count: paths.len(),
        generation,
    });
    for (index, path) in paths.iter().enumerate() {
        let still = || current() == Some(generation);
        let update = if still() {
            Some(read(index, path))
        } else {
            None
        };
        match update {
            Some(update) if still() => send(update),
            _ => {
                send(MetadataUpdate::Superseded);
                return;
            }
        }
    }
    send(MetadataUpdate::Done);
}

/// What the metadata of the chosen file `path`, at `index`, holds.
fn read_one(index: usize, path: &Path) -> MetadataUpdate {
    let read = if inputs::has_metadata_extension(path) {
        image_convert::read_source(path).and_then(|bytes| {
            inspect(&bytes).map_err(|_| {
                "This file is not a JPEG, PNG or WebP that can be read, or its metadata is \
                 damaged."
                    .to_string()
            })
        })
    } else {
        Err("Only JPEG, PNG and WebP images are read here.".to_string())
    };
    match read {
        Ok(found) => MetadataUpdate::File {
            index,
            found: Some(found),
            error: None,
        },
        Err(error) => MetadataUpdate::File {
            index,
            found: None,
            error: Some(error),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_metadata::{jpeg, png, webp};
    use crate::pdf_info::test_pdf::TempDir;

    fn read(name: &str, bytes: Option<&[u8]>) -> MetadataUpdate {
        let tmp = TempDir::new("metadata-inspect");
        let path = tmp.0.join(name);
        if let Some(bytes) = bytes {
            std::fs::write(&path, bytes).unwrap();
        }
        read_one(3, &path)
    }

    #[test]
    fn each_image_shows_what_its_metadata_holds() {
        let MetadataUpdate::File {
            index: 3,
            found: Some(found),
            error: None,
        } = read("photo.JPG", Some(&jpeg::tests::rich()))
        else {
            panic!("the JPEG was not read");
        };
        assert!(found.location && found.personal);
        assert_eq!(found.camera.as_deref(), Some("Canon EOS R5"));
        for (name, bytes) in [
            ("plain.png", png::tests::plain()),
            ("plain.webp", webp::tests::plain()),
        ] {
            let update = read(name, Some(&bytes));
            assert!(
                matches!(&update, MetadataUpdate::File { found: Some(found), error: None, .. } if *found == Found::default()),
                "{update:?}"
            );
        }
        // As the page reads it: findings by index, never a path.
        let json = serde_json::to_value(read("rich.webp", Some(&webp::tests::rich()))).unwrap();
        assert_eq!(json["kind"], "file");
        assert_eq!(json["index"], 3);
        assert_eq!(json["found"]["location"], true);
        assert_eq!(json["found"]["camera"], "Canon EOS R5");
        assert_eq!(json["found"]["taken"], "2024:05:01 12:30:00");
        assert_eq!(json["error"], serde_json::Value::Null);
    }

    /// The kinds of the updates `read_all` sends for three files when the selection changes
    /// during read number `change`, if any.
    fn kinds(change: Option<usize>) -> Vec<String> {
        let paths: Vec<PathBuf> = ["a.jpg", "b.png", "c.webp"].map(PathBuf::from).into();
        let generation = std::cell::Cell::new(7);
        let mut sent = Vec::new();
        let mut reads = 0;
        read_all(
            &paths,
            7,
            &|| Some(generation.get()),
            &mut |index, _| {
                if Some(reads) == change {
                    generation.set(8);
                }
                reads += 1;
                MetadataUpdate::File {
                    index,
                    found: Some(Found::default()),
                    error: None,
                }
            },
            &mut |update| sent.push(serde_json::to_value(update).unwrap()["kind"].to_string()),
        );
        sent.iter()
            .map(|kind| kind.trim_matches('"').to_string())
            .collect()
    }

    #[test]
    fn a_newer_selection_stops_the_run_even_during_its_last_read() {
        assert_eq!(kinds(None), ["started", "file", "file", "file", "done"]);
        assert_eq!(kinds(Some(0)), ["started", "superseded"]);
        assert_eq!(kinds(Some(1)), ["started", "file", "superseded"]);
        // Changed while the last file was being read: its result is not sent.
        assert_eq!(kinds(Some(2)), ["started", "file", "file", "superseded"]);
    }

    #[test]
    fn other_files_damaged_files_and_missing_files_say_why() {
        let damaged = &webp::tests::rich()[..40];
        for (name, bytes, says) in [
            (
                "report.pdf",
                Some(&b"%PDF-1.7"[..]),
                "Only JPEG, PNG and WebP",
            ),
            (
                "cut.webp",
                Some(damaged),
                "not a JPEG, PNG or WebP that can be read",
            ),
            (
                "text.png",
                Some(&b"not an image"[..]),
                "not a JPEG, PNG or WebP that can be read",
            ),
            ("gone.jpg", None, "could not be opened"),
        ] {
            let update = read(name, bytes);
            assert!(
                matches!(&update, MetadataUpdate::File { index: 3, found: None, error: Some(error) } if error.contains(says)),
                "{name}: {update:?}"
            );
        }
    }
}
