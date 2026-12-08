//! The Zip tool's own choice of files and folders, and the command that zips them (#135).
//!
//! The files and folders are chosen with the file or folder dialog, separately from the
//! other tools' selections, and only ones on a local drive and reached through no link are
//! kept. Zipping runs as one conversion job, so the existing Cancel and Show in folder
//! commands work on it, and it reports over the same channel as a merge. It is not listed
//! in Recent conversions, but its temporary file is recorded while it is written, so one
//! that a crash leaves behind is removed at the next launch.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use tauri::Manager;
use tauri::ipc::Channel;
use tauri_plugin_dialog::DialogExt;

use crate::checksum::claim;
use crate::convert_job::JobEnd;
use crate::inputs::{self, Skipped};
use crate::job_store::Partial;
use crate::output_file::ReservedOutput;
use crate::{ConvertEvent, LastOutput, MAIN_WINDOW, convert_job, job_history, zip_job};

/// The most files and folders one zip may be made from, as chosen; folders count once.
pub const MAX_ITEMS: usize = 1000;

/// What the Zip tool has chosen, separate from the other tools' selections.
#[derive(Default)]
pub struct ZipState {
    /// The chosen files and folders, and their version, bumped whenever they change.
    chosen: Mutex<(Vec<Chosen>, u64)>,
    picking: AtomicBool,
}

/// One chosen file or folder, and which it was when it was checked, so the choice is shown
/// without looking at the disk again.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Chosen {
    path: PathBuf,
    folder: bool,
}

impl ZipState {
    /// Adds `kept` to the choice, or replaces the choice with it when `add` is false, and
    /// returns the choice as the page shows it and its new version. A pick that kept
    /// nothing leaves the choice as it was, under the same version.
    fn pick(&self, kept: Vec<Chosen>, add: bool) -> Result<(Vec<ZipItem>, u64), String> {
        let mut chosen = self
            .chosen
            .lock()
            .map_err(|_| "The choice could not be updated.")?;
        if !kept.is_empty() {
            let items = combine(&chosen.0, kept, add)?;
            let version = chosen.1.wrapping_add(1);
            *chosen = (items, version);
        }
        Ok((view(&chosen.0), chosen.1))
    }

    /// Empties the choice and returns its new version.
    fn clear(&self) -> Result<u64, String> {
        let mut chosen = self
            .chosen
            .lock()
            .map_err(|_| "The choice could not be updated.")?;
        let version = chosen.1.wrapping_add(1);
        *chosen = (Vec::new(), version);
        Ok(version)
    }

    /// The chosen paths, if the choice is still version `version` and holds something.
    fn sources(&self, version: u64) -> Result<Vec<PathBuf>, String> {
        let chosen = self
            .chosen
            .lock()
            .map_err(|_| "The choice could not be read.")?;
        if chosen.1 != version {
            return Err("The chosen files and folders changed. Zip them again.".into());
        }
        if chosen.0.is_empty() {
            return Err("Choose files or folders to zip first.".into());
        }
        Ok(chosen.0.iter().map(|item| item.path.clone()).collect())
    }
}

/// One chosen file or folder, as the page shows it.
#[derive(Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ZipItem {
    pub name: String,
    pub folder: bool,
}

/// The dialog's result.
#[derive(Debug, PartialEq, Eq, serde::Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ZipPick {
    Chosen {
        /// Everything chosen so far, in order.
        items: Vec<ZipItem>,
        /// Such as "1 item skipped: 1 linked item"; `None` if nothing was left out.
        skipped: Option<String>,
        /// Sent back to zip exactly these items.
        version: u64,
    },
    Cancelled,
}

/// Keeps the picked `paths` that are on a local drive and reached through no link: plain
/// files when `folders` is false, plain folders, not whole drives, when it is true. At most
/// [`inputs::MAX_OFFERED_ITEMS`] are looked at.
fn local(paths: &[PathBuf], folders: bool) -> Result<(Vec<Chosen>, Skipped), String> {
    inputs::check_offered_count(paths.len())?;
    let chosen = |path: PathBuf| Chosen {
        path,
        folder: folders,
    };
    if !folders {
        let accepted = inputs::classify_any_file(paths)?;
        return Ok((
            accepted.paths.into_iter().map(chosen).collect(),
            accepted.skipped,
        ));
    }
    let mut kept: Vec<Chosen> = Vec::new();
    let mut skipped = Skipped::default();
    for path in paths {
        // A whole drive cannot be zipped as one item: it has no name.
        if path.file_name().is_none() {
            skipped.folders += 1;
            continue;
        }
        // A folder is a skipped item to this check, which only accepts files.
        let checked = inputs::classify_any_file(std::slice::from_ref(path))?;
        let left = checked.skipped;
        if left.folders == 1 {
            if !kept.iter().any(|item| &item.path == path) {
                kept.push(chosen(path.clone()));
            }
        } else {
            skipped.links += left.links;
            skipped.not_local += left.not_local;
            skipped.unavailable += left.unavailable;
            // A file offered by the folder dialog is not what it asked for.
            skipped.unsupported += left.unsupported + checked.paths.len();
        }
    }
    Ok((kept, skipped))
}

/// The choice after `picked` is added to `chosen`, or replaces it when `add` is false.
/// An item chosen again keeps its first place.
fn combine(chosen: &[Chosen], picked: Vec<Chosen>, add: bool) -> Result<Vec<Chosen>, String> {
    let mut items = if add { chosen.to_vec() } else { Vec::new() };
    for item in picked {
        if !items.iter().any(|kept| kept.path == item.path) {
            items.push(item);
        }
    }
    if items.len() > MAX_ITEMS {
        return Err(format!(
            "A zip can be made from up to {MAX_ITEMS} chosen files and folders. Choose a \
             folder that holds them instead."
        ));
    }
    Ok(items)
}

/// The choice as the page sees it: names and kinds, never paths, and nothing read from disk.
fn view(items: &[Chosen]) -> Vec<ZipItem> {
    items
        .iter()
        .map(|item| ZipItem {
            name: item
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            folder: item.folder,
        })
        .collect()
}

/// Opens the file dialog, or the folder dialog when `folders` is true, and adds the local
/// files or folders chosen to the Zip tool's choice, or replaces it when `add` is false.
#[tauri::command]
pub async fn choose_zip_items(
    window: tauri::WebviewWindow,
    folders: bool,
    add: bool,
    state: tauri::State<'_, ZipState>,
) -> Result<ZipPick, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Zip is only available in the main window.".into());
    }
    let _picking = claim(&state.picking).ok_or("The file dialog is already open.")?;
    let parent = window.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        let dialog = parent.dialog().file().set_parent(&parent);
        let picked = if folders {
            dialog
                .set_title("Choose folders to zip")
                .blocking_pick_folders()
        } else {
            dialog
                .set_title("Choose files to zip")
                .blocking_pick_files()
        }
        .filter(|picked| !picked.is_empty())?;
        // Counted before any is looked at, as the other tools' pickers do.
        if let Err(message) = inputs::check_offered_count(picked.len()) {
            return Some(Err(message.to_string()));
        }
        let mut offered = Vec::with_capacity(picked.len());
        let mut not_local = 0;
        for item in picked {
            match item.into_path() {
                Ok(path) => offered.push(path),
                Err(_) => not_local += 1,
            }
        }
        Some(local(&offered, folders).map(|(kept, mut skipped)| {
            skipped.not_local += not_local;
            (kept, skipped)
        }))
    })
    .await
    .map_err(|_| "The file dialog could not be opened.".to_string())?;
    let (kept, skipped) = match picked {
        None => return Ok(ZipPick::Cancelled),
        Some(result) => result?,
    };
    let (items, version) = state.pick(kept, add)?;
    Ok(ZipPick::Chosen {
        items,
        skipped: skipped.summary(),
        version,
    })
}

/// Empties the Zip tool's choice and returns its new version.
#[tauri::command]
pub fn clear_zip_items(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, ZipState>,
) -> Result<u64, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Zip is only available in the main window.".into());
    }
    state.clear()
}

/// Zips the items of version `version` into a new file next to the first. Returns the
/// job's ID, which Cancel and Show in folder name. Synchronous, like `start_merge`: the
/// job is claimed before this returns, so a Cancel sent right after always finds it.
#[tauri::command]
pub fn start_zip(
    window: tauri::WebviewWindow,
    version: u64,
    channel: Channel<ConvertEvent>,
    state: tauri::State<'_, ZipState>,
    jobs: tauri::State<'_, convert_job::ActiveJob>,
) -> Result<u64, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Zip is only available in the main window.".into());
    }
    let sources = state.sources(version)?;
    let slot = jobs.begin(1)?;
    let id = slot.id;
    std::thread::Builder::new()
        .name("convertit-zip".into())
        .spawn(move || {
            let app = window.app_handle().clone();
            let history = app.state::<job_history::JobHistory>();
            let end = run_recorded(
                &|partial| history.with(|store| store.record_loose(partial.clone())),
                // Left recorded if this fails: the next launch finds the file gone.
                &|partial| {
                    let _ = history.with(|store| store.forget_loose(partial));
                },
                |reserved| {
                    zip_job::run(&sources, &slot.cancel[0], reserved, &mut |update| {
                        let _ = channel.send(ConvertEvent::Update(update));
                    })
                },
            );
            if let JobEnd::Finished { output, .. } = &end
                && let Ok(mut last) = app.state::<LastOutput>().0.lock()
            {
                *last = Some((id, output.clone()));
            }
            // Released before the ending is sent, so the page can start the next job at once.
            let close = slot.release();
            let _ = channel.send(ConvertEvent::End((&end).into()));
            if close {
                let _ = window.close();
            }
        })
        .map(|_| id)
        .map_err(|_| "Zipping could not be started.".to_string())
}

/// Runs `job`, recording its temporary output with `record` once `job` reserves it, and
/// forgetting it with `forget` once it is published or removed. One left behind, or a job
/// that panicked, stays recorded so the next launch removes it.
fn run_recorded(
    record: &dyn Fn(&Partial) -> Result<(), String>,
    forget: &dyn Fn(&Partial),
    job: impl FnOnce(&mut dyn FnMut(&ReservedOutput) -> Result<(), String>) -> JobEnd,
) -> JobEnd {
    let mut recorded = None;
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        job(&mut |reserved| {
            let partial = Partial::reserved(reserved);
            record(&partial)?;
            recorded = Some(partial);
            Ok(())
        })
    }));
    let end = run.unwrap_or_else(|_| JobEnd::Failed {
        message: "Zipping stopped unexpectedly.".into(),
        cleaned: false,
    });
    // Published or removed: nothing is left for the next launch to remove.
    let settled = match &end {
        JobEnd::Finished { .. } => true,
        JobEnd::Cancelled { cleaned }
        | JobEnd::Failed { cleaned, .. }
        | JobEnd::Skipped { cleaned, .. } => *cleaned,
    };
    if let Some(partial) = recorded.filter(|_| settled) {
        forget(&partial);
    }
    end
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::pdf_info::test_pdf::TempDir;
    use std::cell::RefCell;
    use std::fs;

    fn chosen_file(path: PathBuf) -> Chosen {
        Chosen {
            path,
            folder: false,
        }
    }

    #[test]
    fn only_local_plain_files_or_folders_are_kept() {
        let dir = TempDir::new("zip-session");
        let folder = dir.0.join("photos");
        fs::create_dir_all(folder.join("sub")).unwrap();
        let file = dir.0.join("notes.txt");
        fs::write(&file, "x").unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(dir.0.join("door"))
            .arg(&folder)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let door = dir.0.join("door");
        let through_door = door.join("sub");
        let chosen_folder = Chosen {
            path: folder.clone(),
            folder: true,
        };

        // The link itself, a folder reached through it, and a whole drive are left out.
        let (kept, skipped) = local(
            &[
                folder.clone(),
                door.clone(),
                through_door,
                PathBuf::from(r"C:\"),
                folder.clone(),
            ],
            true,
        )
        .unwrap();
        assert_eq!(kept, std::slice::from_ref(&chosen_folder));
        assert_eq!(
            skipped.summary().as_deref(),
            Some("3 items skipped: 1 folder, 2 linked items")
        );

        let (kept, skipped) = local(&[file.clone(), folder.clone()], false).unwrap();
        assert_eq!(kept, [chosen_file(file.clone())]);
        assert_eq!(
            skipped.summary().as_deref(),
            Some("1 item skipped: 1 folder")
        );

        let (kept, skipped) = local(std::slice::from_ref(&file), true).unwrap();
        assert!(kept.is_empty());
        assert_eq!(
            skipped.summary().as_deref(),
            Some("1 item skipped: 1 unsupported file")
        );

        // More than the dialog may offer is refused before any is looked at, folders too.
        let many = vec![folder.clone(); inputs::MAX_OFFERED_ITEMS + 1];
        assert_eq!(local(&many, true).unwrap_err(), inputs::TOO_MANY_ITEMS);
        assert_eq!(local(&many, false).unwrap_err(), inputs::TOO_MANY_ITEMS);
        fs::remove_dir(&door).unwrap();
    }

    #[test]
    fn picks_add_to_or_replace_the_choice() {
        let path = |name: &str| chosen_file(PathBuf::from(format!("C:\\items\\{name}")));
        let chosen = vec![path("a"), path("b")];
        assert_eq!(
            combine(&chosen, vec![path("b"), path("c")], true).unwrap(),
            [path("a"), path("b"), path("c")]
        );
        assert_eq!(
            combine(&chosen, vec![path("c")], false).unwrap(),
            [path("c")]
        );

        let many: Vec<Chosen> = (0..MAX_ITEMS).map(|i| path(&i.to_string())).collect();
        assert_eq!(
            combine(&many, vec![path("0")], true).unwrap().len(),
            MAX_ITEMS
        );
        assert_eq!(
            combine(&many, vec![path("one more")], true).unwrap_err(),
            "A zip can be made from up to 1000 chosen files and folders. Choose a folder that \
             holds them instead."
        );
    }

    /// The page sees names and kinds as they were when checked: nothing is read from disk,
    /// so these need not exist.
    #[test]
    fn the_page_sees_names_and_kinds_only() {
        let pick = ZipPick::Chosen {
            items: view(&[
                Chosen {
                    path: PathBuf::from(r"C:\nowhere\photos"),
                    folder: true,
                },
                chosen_file(PathBuf::from(r"C:\nowhere\notes.txt")),
            ]),
            skipped: None,
            version: 3,
        };
        assert_eq!(
            serde_json::to_value(&pick).unwrap(),
            serde_json::json!({
                "kind": "chosen",
                "items": [
                    { "name": "photos", "folder": true },
                    { "name": "notes.txt", "folder": false },
                ],
                "skipped": null,
                "version": 3,
            })
        );
    }

    #[test]
    fn the_choice_changes_only_by_picks_that_keep_something_and_by_clearing() {
        let state = ZipState::default();
        let a = chosen_file(PathBuf::from(r"C:\items\a.txt"));
        let b = chosen_file(PathBuf::from(r"C:\items\b.txt"));
        assert_eq!(
            state.sources(0).unwrap_err(),
            "Choose files or folders to zip first."
        );

        let (items, first) = state.pick(vec![a.clone()], false).unwrap();
        assert_eq!((items.len(), first), (1, 1));
        assert_eq!(state.sources(first).unwrap(), std::slice::from_ref(&a.path));

        // A pick that kept nothing leaves the choice and its version, even when replacing.
        let (items, same) = state.pick(Vec::new(), false).unwrap();
        assert_eq!((items.len(), same), (1, first));

        let (items, second) = state.pick(vec![b.clone()], true).unwrap();
        assert_eq!((items.len(), second), (2, 2));
        assert_eq!(
            state.sources(first).unwrap_err(),
            "The chosen files and folders changed. Zip them again."
        );
        assert_eq!(state.sources(second).unwrap(), [a.path, b.path]);

        let cleared = state.clear().unwrap();
        assert_eq!(cleared, 3);
        assert_eq!(
            state.sources(second).unwrap_err(),
            "The chosen files and folders changed. Zip them again."
        );
        assert_eq!(
            state.sources(cleared).unwrap_err(),
            "Choose files or folders to zip first."
        );
    }

    /// A temporary output is forgotten once published or removed, and stays recorded for
    /// the next launch when it may be left behind, including after a panic.
    #[test]
    fn a_temporary_zip_stays_recorded_until_it_is_gone() {
        let dir = TempDir::new("zip-session");
        let log = RefCell::new(Vec::new());
        let record = |_: &Partial| -> Result<(), String> {
            log.borrow_mut().push("record");
            Ok(())
        };
        let forget = |_: &Partial| log.borrow_mut().push("forget");
        let ending = |end: fn() -> JobEnd| {
            log.borrow_mut().clear();
            let ended = run_recorded(&record, &forget, |reserved| {
                let output = ReservedOutput::create(&dir.0).unwrap();
                reserved(&output).unwrap();
                end()
            });
            (ended, log.borrow().clone())
        };

        let (_, calls) = ending(|| JobEnd::Cancelled { cleaned: true });
        assert_eq!(calls, ["record", "forget"]);
        let (_, calls) = ending(|| JobEnd::Failed {
            message: "x".into(),
            cleaned: false,
        });
        assert_eq!(calls, ["record"]);
        let (ended, calls) = ending(|| panic!("the job panicked"));
        assert_eq!(
            ended,
            JobEnd::Failed {
                message: "Zipping stopped unexpectedly.".into(),
                cleaned: false,
            }
        );
        assert_eq!(calls, ["record"]);

        // A recording that fails stops the job before it writes, and nothing is forgotten.
        log.borrow_mut().clear();
        let refused = |_: &Partial| -> Result<(), String> { Err("no room".into()) };
        let ended = run_recorded(&refused, &forget, |reserved| {
            let output = ReservedOutput::create(&dir.0).unwrap();
            match reserved(&output) {
                Ok(()) => JobEnd::Cancelled { cleaned: true },
                Err(message) => JobEnd::Failed {
                    message,
                    cleaned: true,
                },
            }
        });
        assert_eq!(
            ended,
            JobEnd::Failed {
                message: "no room".into(),
                cleaned: true,
            }
        );
        assert!(log.borrow().is_empty());
    }
}
