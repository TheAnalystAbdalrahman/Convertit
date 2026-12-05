#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use tauri_plugin_dialog::DialogExt;

// Convert starts inspecting selected files once the probe runner lands (#14).
#[cfg_attr(not(test), allow(dead_code))]
mod media_probe;
// Conversion jobs start using the planner when output reservation lands (#8, #15).
#[cfg_attr(not(test), allow(dead_code))]
mod output_path;
// The Rename workspace starts using the preview engine in the UI PR for #11.
#[cfg_attr(not(test), allow(dead_code))]
mod rename_preview;
// Probing (#14) and conversion jobs (#15, #16) run their engine through this module.
#[cfg_attr(not(test), allow(dead_code))]
mod engine_process;
// Conversion jobs (#15) reserve and publish their outputs through this module.
#[cfg_attr(not(test), allow(dead_code))]
mod output_file;

#[derive(serde::Serialize)]
struct AppInfo {
    name: String,
    version: String,
}

/// Chosen input paths stay on the native side; only display names reach the webview.
#[derive(Default)]
struct InputSelection {
    paths: Mutex<Vec<PathBuf>>,
    picking: AtomicBool,
}

/// Clears the picking flag however the command exits.
struct PickingGuard<'a>(&'a AtomicBool);

impl Drop for PickingGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[tauri::command]
fn get_app_info(app: tauri::AppHandle) -> AppInfo {
    let package = app.package_info();
    AppInfo {
        name: package.name.clone(),
        version: package.version.to_string(),
    }
}

/// Opens the native file dialog. `Ok(None)` means cancelled; the previous selection is kept.
#[tauri::command]
async fn choose_input_files(
    window: tauri::WebviewWindow,
    selection: tauri::State<'_, InputSelection>,
) -> Result<Option<Vec<String>>, String> {
    if window.label() != "main" {
        return Err("File selection is only available in the main window.".into());
    }
    if selection
        .picking
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return Err("The file dialog is already open.".into());
    }
    let _guard = PickingGuard(&selection.picking);

    // blocking_pick_files must not run on the main thread.
    let parent = window.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        parent
            .dialog()
            .file()
            .set_parent(&parent)
            .set_title("Choose media files")
            .add_filter("Media (MP4, M4A, WAV)", &["mp4", "m4a", "wav"])
            .blocking_pick_files()
    })
    .await
    .map_err(|_| "The file dialog could not be opened.".to_string())?;

    let Some(picked) = picked.filter(|files| !files.is_empty()) else {
        return Ok(None);
    };

    let mut paths: Vec<PathBuf> = Vec::with_capacity(picked.len());
    for file in picked {
        let path = file
            .into_path()
            .map_err(|_| "A selected item is not a local file.".to_string())?;
        if !paths.contains(&path) {
            paths.push(path);
        }
    }

    if paths.len() > 1000 {
        return Err("You can choose up to 1,000 files at a time.".into());
    }

    let names = paths
        .iter()
        .map(|path| {
            path.file_name().map_or_else(
                || "Unnamed file".to_string(),
                |name| name.to_string_lossy().into_owned(),
            )
        })
        .collect();

    *selection
        .paths
        .lock()
        .map_err(|_| "The selection could not be updated.".to_string())? = paths;
    Ok(Some(names))
}

fn main() -> Result<(), tauri::Error> {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(InputSelection::default())
        .invoke_handler(tauri::generate_handler![get_app_info, choose_input_files])
        .run(tauri::generate_context!())
}
