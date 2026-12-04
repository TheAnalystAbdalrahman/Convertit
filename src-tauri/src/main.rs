#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod inputs;

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use tauri::ipc::Channel;
use tauri::{DragDropEvent, Manager, WindowEvent};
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

const MAIN_WINDOW: &str = "main";

#[derive(serde::Serialize)]
struct AppInfo {
    name: String,
    version: String,
}

/// Chosen input paths stay on the native side; only display names reach the webview.
#[derive(Default)]
struct InputSelection {
    paths: Mutex<Vec<PathBuf>>,
    /// Set while the file dialog is open or a drop is being applied.
    picking: AtomicBool,
    drop_updates: Mutex<Option<Channel<DropUpdate>>>,
}

/// Drop progress for the main window. Carries file names and counts, never paths.
#[derive(Clone, serde::Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum DropUpdate {
    Enter,
    Leave,
    Accepted {
        names: Vec<String>,
        skipped: Option<String>,
    },
    Rejected {
        message: String,
    },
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
    if window.label() != MAIN_WINDOW {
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
            .add_filter("Media (MP4, M4A, WAV)", &inputs::MEDIA_EXTENSIONS)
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
        inputs::push_unique(&mut paths, path)?;
    }
    let names = inputs::display_names(&paths);

    *selection
        .paths
        .lock()
        .map_err(|_| "The selection could not be updated.".to_string())? = paths;
    Ok(Some(names))
}

/// Registers where drop updates are sent. A later call (for example after a reload) replaces it.
#[tauri::command]
fn watch_input_drops(
    window: tauri::WebviewWindow,
    channel: Channel<DropUpdate>,
    selection: tauri::State<'_, InputSelection>,
) -> Result<(), String> {
    if window.label() != MAIN_WINDOW {
        return Err("Dropping files is only available in the main window.".into());
    }
    *selection
        .drop_updates
        .lock()
        .map_err(|_| "Dropping files could not be enabled.".to_string())? = Some(channel);
    Ok(())
}

/// Native drops are handled here so dropped paths never pass through the webview.
/// The whole main window is the drop target and updates the shared input selection;
/// the webview shows the drop zone in the Convert workspace.
fn on_window_event(window: &tauri::Window, event: &WindowEvent) {
    let WindowEvent::DragDrop(drag) = event else {
        return;
    };
    if window.label() != MAIN_WINDOW {
        return;
    }
    let selection = window.state::<InputSelection>();
    let update = match drag {
        DragDropEvent::Enter { .. } => DropUpdate::Enter,
        DragDropEvent::Leave => DropUpdate::Leave,
        DragDropEvent::Drop { paths, .. } => apply_drop(&selection, paths),
        _ => return,
    };
    let channel = selection
        .drop_updates
        .lock()
        .ok()
        .and_then(|channel| channel.clone());
    if let Some(channel) = channel {
        // A reloading page re-registers its channel; a missed update is harmless.
        let _ = channel.send(update);
    }
}

/// A successful drop replaces the selection, like a new choice in the file dialog.
/// Empty, wholly unsupported or oversized drops keep the current selection.
fn apply_drop(selection: &InputSelection, dropped: &[PathBuf]) -> DropUpdate {
    let rejected = |message: &str| DropUpdate::Rejected {
        message: message.to_string(),
    };
    if selection
        .picking
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return rejected("Close the file dialog before dropping files.");
    }
    let _guard = PickingGuard(&selection.picking);

    let inputs::Dropped { paths, skipped } = match inputs::accept_dropped(dropped) {
        Ok(accepted) => accepted,
        Err(message) => return rejected(message),
    };
    if paths.is_empty() {
        return rejected(&skipped.summary().map_or_else(
            || "No files were dropped.".to_string(),
            |summary| format!("No supported files were dropped. {summary}."),
        ));
    }
    let names = inputs::display_names(&paths);
    match selection.paths.lock() {
        Ok(mut current) => *current = paths,
        Err(_) => return rejected("The selection could not be updated."),
    }
    DropUpdate::Accepted {
        names,
        skipped: skipped.summary(),
    }
}

fn main() -> Result<(), tauri::Error> {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(InputSelection::default())
        .on_window_event(on_window_event)
        .invoke_handler(tauri::generate_handler![
            get_app_info,
            choose_input_files,
            watch_input_drops
        ])
        .run(tauri::generate_context!())
}
