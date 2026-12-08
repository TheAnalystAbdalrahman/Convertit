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
use crate::inputs::{self, Skipped};
use crate::job_store::Partial;
use crate::{ConvertEvent, LastOutput, MAIN_WINDOW, convert_job, job_history, zip_job};

/// The most files and folders one zip may be made from, as chosen; folders count once.
pub const MAX_ITEMS: usize = 1000;

/// What the Zip tool has chosen, separate from the other tools' selections.
#[derive(Default)]
pub struct ZipState {
    /// The chosen files and folders, and their version, bumped whenever they change.
    chosen: Mutex<(Vec<PathBuf>, u64)>,
    picking: AtomicBool,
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
/// files when `folders` is false, plain folders when it is true.
fn local(paths: &[PathBuf], folders: bool) -> Result<(Vec<PathBuf>, Skipped), String> {
    if !folders {
        let accepted = inputs::classify_any_file(paths)?;
        return Ok((accepted.paths, accepted.skipped));
    }
    let mut kept = Vec::new();
    let mut skipped = Skipped::default();
    for path in paths {
        // A folder is a skipped item to this check, which only accepts files.
        let checked = inputs::classify_any_file(std::slice::from_ref(path))?;
        let left = checked.skipped;
        if left.folders == 1 {
            if !kept.contains(path) {
                kept.push(path.clone());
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
fn combine(chosen: &[PathBuf], picked: Vec<PathBuf>, add: bool) -> Result<Vec<PathBuf>, String> {
    let mut items = if add { chosen.to_vec() } else { Vec::new() };
    for path in picked {
        if !items.contains(&path) {
            items.push(path);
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

fn view(items: &[PathBuf]) -> Vec<ZipItem> {
    items
        .iter()
        .map(|path| ZipItem {
            name: path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned(),
            folder: path.is_dir(),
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
    let mut chosen = state
        .chosen
        .lock()
        .map_err(|_| "The choice could not be updated.")?;
    let items = combine(&chosen.0, kept, add)?;
    let version = chosen.1.wrapping_add(1);
    *chosen = (items, version);
    Ok(ZipPick::Chosen {
        items: view(&chosen.0),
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
    let mut chosen = state
        .chosen
        .lock()
        .map_err(|_| "The choice could not be updated.")?;
    let version = chosen.1.wrapping_add(1);
    *chosen = (Vec::new(), version);
    Ok(version)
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
    let sources = {
        let chosen = state
            .chosen
            .lock()
            .map_err(|_| "The choice could not be read.")?;
        if chosen.1 != version {
            return Err("The chosen files and folders changed. Zip them again.".into());
        }
        chosen.0.clone()
    };
    if sources.is_empty() {
        return Err("Choose files or folders to zip first.".into());
    }
    let slot = jobs.begin(1)?;
    let id = slot.id;
    std::thread::Builder::new()
        .name("convertit-zip".into())
        .spawn(move || {
            let app = window.app_handle().clone();
            let history = app.state::<job_history::JobHistory>();
            let mut recorded = None;
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                zip_job::run(
                    &sources,
                    &slot.cancel[0],
                    &mut |reserved| {
                        let partial = Partial::reserved(reserved);
                        history.with(|store| store.record_loose(partial.clone()))?;
                        recorded = Some(partial);
                        Ok(())
                    },
                    &mut |update| {
                        let _ = channel.send(ConvertEvent::Update(update));
                    },
                )
            }));
            let end = run.unwrap_or_else(|_| convert_job::JobEnd::Failed {
                message: "Zipping stopped unexpectedly.".into(),
                cleaned: false,
            });
            // Published or removed: nothing is left for the next launch to remove.
            let settled = match &end {
                convert_job::JobEnd::Finished { .. } => true,
                convert_job::JobEnd::Cancelled { cleaned }
                | convert_job::JobEnd::Failed { cleaned, .. }
                | convert_job::JobEnd::Skipped { cleaned, .. } => *cleaned,
            };
            if let Some(partial) = recorded.filter(|_| settled) {
                let _ = history.with(|store| store.forget_loose(&partial));
            }
            if let convert_job::JobEnd::Finished { output, .. } = &end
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

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::pdf_info::test_pdf::TempDir;
    use std::fs;

    #[test]
    fn only_local_plain_files_or_folders_are_kept() {
        let dir = TempDir::new("zip-session");
        let folder = dir.0.join("photos");
        fs::create_dir(&folder).unwrap();
        let file = dir.0.join("notes.txt");
        fs::write(&file, "x").unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(dir.0.join("door"))
            .arg(&folder)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let through_link = dir.0.join("door");

        let (kept, skipped) = local(
            &[folder.clone(), through_link.clone(), folder.clone()],
            true,
        )
        .unwrap();
        assert_eq!(kept, std::slice::from_ref(&folder));
        assert_eq!(
            skipped.summary().as_deref(),
            Some("1 item skipped: 1 linked item")
        );

        let (kept, skipped) = local(&[file.clone(), folder.clone()], false).unwrap();
        assert_eq!(kept, std::slice::from_ref(&file));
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
        fs::remove_dir(&through_link).unwrap();
    }

    #[test]
    fn picks_add_to_or_replace_the_choice() {
        let path = |name: &str| PathBuf::from(format!("C:\\items\\{name}"));
        let chosen = vec![path("a"), path("b")];
        assert_eq!(
            combine(&chosen, vec![path("b"), path("c")], true).unwrap(),
            [path("a"), path("b"), path("c")]
        );
        assert_eq!(
            combine(&chosen, vec![path("c")], false).unwrap(),
            [path("c")]
        );

        let many: Vec<PathBuf> = (0..MAX_ITEMS).map(|i| path(&i.to_string())).collect();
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

    #[test]
    fn the_page_sees_names_and_kinds_only() {
        let dir = TempDir::new("zip-session");
        fs::create_dir(dir.0.join("photos")).unwrap();
        fs::write(dir.0.join("notes.txt"), "x").unwrap();
        let pick = ZipPick::Chosen {
            items: view(&[dir.0.join("photos"), dir.0.join("notes.txt")]),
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
}
