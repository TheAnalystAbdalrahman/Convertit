//! The Archives tool's chosen archive to unpack, and the command that unpacks it (#135).
//!
//! The archive is chosen with the file dialog, separately from the other tools'
//! selections, and only a file on a local drive and reached through no link is kept.
//! Unpacking runs as one conversion job, so the existing Cancel and Show in folder
//! commands work on it, and it reports over the same channel as a merge. It is not listed
//! in Recent conversions.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use tauri::Manager;
use tauri::ipc::Channel;
use tauri_plugin_dialog::DialogExt;

use crate::checksum::claim;
use crate::{ConvertEvent, LastOutput, MAIN_WINDOW, convert_job, inputs, unzip_job};

/// The archive the Archives tool will unpack, separate from the other tools' selections.
#[derive(Default)]
pub struct UnzipState {
    /// The chosen archive, and its version, bumped whenever it changes.
    chosen: Mutex<(Option<PathBuf>, u64)>,
    picking: AtomicBool,
}

/// The dialog's result.
#[derive(Debug, PartialEq, Eq, serde::Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ArchivePick {
    Chosen {
        /// The archive's file name.
        name: String,
        /// Sent back to unpack exactly this archive.
        version: u64,
    },
    Cancelled,
}

/// Keeps `path` if it is a plain file on a local drive reached through no link, or says
/// why it was not kept.
fn local(path: PathBuf) -> Result<PathBuf, String> {
    let accepted = inputs::classify_any_file(std::slice::from_ref(&path))?;
    match accepted.paths.into_iter().next() {
        Some(kept) => Ok(kept),
        None => Err(accepted.skipped.summary().map_or_else(
            || "This archive cannot be unpacked.".to_string(),
            |summary| format!("This archive cannot be unpacked ({summary})."),
        )),
    }
}

/// Opens the file dialog for one Zip or 7z archive, and makes it the one to unpack.
#[tauri::command]
pub async fn choose_archive(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, UnzipState>,
) -> Result<ArchivePick, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Archives are only available in the main window.".into());
    }
    let _picking = claim(&state.picking).ok_or("The file dialog is already open.")?;
    let parent = window.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        let picked = parent
            .dialog()
            .file()
            .set_parent(&parent)
            .set_title("Choose an archive to unpack")
            .add_filter("Zip and 7z archives", &["zip", "7z"])
            .blocking_pick_file()?;
        Some(
            picked
                .into_path()
                .map_err(|_| "Choose an archive on this computer.".to_string())
                .and_then(local),
        )
    })
    .await
    .map_err(|_| "The file dialog could not be opened.".to_string())?;
    let archive = match picked {
        None => return Ok(ArchivePick::Cancelled),
        Some(result) => result?,
    };
    let mut chosen = state
        .chosen
        .lock()
        .map_err(|_| "The choice could not be updated.")?;
    let version = chosen.1.wrapping_add(1);
    let name = archive
        .file_name()
        .unwrap_or(archive.as_os_str())
        .to_string_lossy()
        .into_owned();
    *chosen = (Some(archive), version);
    Ok(ArchivePick::Chosen { name, version })
}

/// Unpacks the archive of version `version` into a new folder next to it. Returns the
/// job's ID, which Cancel and Show in folder name. Synchronous, like `start_zip`: the job
/// is claimed before this returns, so a Cancel sent right after always finds it.
#[tauri::command]
pub fn start_unzip(
    window: tauri::WebviewWindow,
    version: u64,
    channel: Channel<ConvertEvent>,
    state: tauri::State<'_, UnzipState>,
    jobs: tauri::State<'_, convert_job::ActiveJob>,
) -> Result<u64, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Archives are only available in the main window.".into());
    }
    let archive = {
        let chosen = state
            .chosen
            .lock()
            .map_err(|_| "The choice could not be read.")?;
        if chosen.1 != version {
            return Err("The chosen archive changed. Unpack it again.".into());
        }
        chosen.0.clone()
    };
    let Some(archive) = archive else {
        return Err("Choose an archive to unpack first.".into());
    };
    let slot = jobs.begin(1)?;
    let id = slot.id;
    std::thread::Builder::new()
        .name("convertit-unzip".into())
        .spawn(move || {
            let app = window.app_handle().clone();
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                unzip_job::run(&archive, &slot.cancel[0], &mut |update| {
                    let _ = channel.send(ConvertEvent::Update(update));
                })
            }));
            let end = run.unwrap_or_else(|_| convert_job::JobEnd::Failed {
                message: "Unpacking stopped unexpectedly.".into(),
                cleaned: false,
            });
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
        .map_err(|_| "Unpacking could not be started.".to_string())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::pdf_info::test_pdf::TempDir;
    use std::fs;

    #[test]
    fn only_a_local_plain_file_is_kept() {
        let dir = TempDir::new("unzip-session");
        let archive = dir.0.join("photos.zip");
        fs::write(&archive, "x").unwrap();
        assert_eq!(local(archive.clone()), Ok(archive.clone()));

        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(dir.0.join("door"))
            .arg(&dir.0)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let through_link = local(dir.0.join("door").join("photos.zip")).unwrap_err();
        assert!(
            through_link.starts_with("This archive cannot be unpacked ("),
            "{through_link}"
        );
        assert!(local(dir.0.clone()).is_err());
    }
}
