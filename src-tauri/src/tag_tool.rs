//! The Tags tool's native side (#133): music files chosen for tag editing, their tags, a
//! chosen cover image, and edited copies saved beside the files.
//!
//! Chosen paths stay in Rust. The page gets names, the tags read from each file and the size
//! of a chosen cover, and names files by their place in the selection and a cover by its
//! number. An edit is made in a copy, written under a temporary name beside its source and
//! published as `<name> tagged.<extension>` once its tags read back; the source is never
//! changed. A cover is read and checked once per save, so every file gets the same image.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tauri::Manager;
use tauri::ipc::Channel;
use tauri_plugin_dialog::DialogExt;

use crate::audio_tags::write::{self, CoverImage, TagEdit};
use crate::audio_tags::{self, AudioFormat, TagError, Tags};
use crate::convert_job::{self, JobEnd};
use crate::output_file::{PublishError, ReservedOutput, drive_full};
use crate::{free_space, inputs, media_split};

const MAIN_WINDOW: &str = "main";
const RUNNING: &str = "Tagged copies are being saved. Stop them or wait until they finish.";
/// The music files the Tags tool takes, as the file dialog offers them.
const MUSIC: [&str; 5] = ["mp3", "m4a", "flac", "ogg", "opus"];
const COVERS: [&str; 3] = ["jpg", "jpeg", "png"];
/// What a copy's name adds to its source's, as in `song tagged.mp3`.
const LABEL: &str = "tagged";

/// Files and a cover chosen for Tags. Separate from the other tools' selections.
#[derive(Default)]
pub struct TagState {
    /// The paths and their version, bumped whenever they change.
    selection: Mutex<(Vec<PathBuf>, u64)>,
    /// The chosen cover image and its number. The page names it by that number.
    cover: Mutex<Option<(u64, PathBuf)>>,
    covers: AtomicU64,
    picking: AtomicBool,
    /// Set, and read, only while `selection` is locked, so a new choice of files never
    /// overlaps a save of the old one.
    running: AtomicBool,
    /// The page's ID of the run to stop. The page sends it with the save, so a Stop that
    /// arrives before the save has started still stops it.
    cancel_run: AtomicU64,
}

impl TagState {
    /// Replaces the selection and returns its new version, unless a save is running.
    fn replace(&self, paths: Vec<PathBuf>) -> Result<u64, String> {
        let mut selection = self
            .selection
            .lock()
            .map_err(|_| "The selection could not be updated.")?;
        if self.running.load(Ordering::Acquire) {
            return Err(RUNNING.into());
        }
        let version = selection.1.wrapping_add(1);
        *selection = (paths, version);
        Ok(version)
    }

    /// Remembers `path` as the chosen cover and returns the number the page names it by.
    fn choose_cover(&self, path: PathBuf) -> Result<u64, String> {
        let mut cover = self
            .cover
            .lock()
            .map_err(|_| "The cover could not be chosen.")?;
        let id = self.covers.fetch_add(1, Ordering::Relaxed) + 1;
        *cover = Some((id, path));
        Ok(id)
    }

    /// Reads and checks the cover the page names as `id`, which must be the latest chosen.
    fn load_cover(&self, id: u64) -> Result<CoverImage, String> {
        let path = match &*self
            .cover
            .lock()
            .map_err(|_| "The cover could not be read.")?
        {
            Some((chosen, path)) if *chosen == id => path.clone(),
            _ => return Err("Choose the cover image again.".into()),
        };
        write::load_cover(&path).map_err(|error| error.message().to_owned())
    }

    /// Whether the page asked to stop `run`. Zero is never a run.
    fn stopped(&self, run: u64) -> bool {
        run != 0 && self.cancel_run.load(Ordering::Acquire) == run
    }
}

/// Clears a flag however the command ends.
struct Flag<'a>(&'a AtomicBool);

impl Drop for Flag<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn claim(flag: &AtomicBool) -> Option<Flag<'_>> {
    flag.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .ok()
        .map(|_| Flag(flag))
}

/// One chosen file: its name, and its tags or why they cannot be read.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TagFile {
    name: String,
    tags: Option<Tags>,
    error: Option<&'static str>,
}

/// The file dialog's result.
#[derive(serde::Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum TagPick {
    Chosen {
        files: Vec<TagFile>,
        skipped: Option<String>,
        /// Sent back to save copies of exactly these files.
        version: u64,
    },
    Cancelled,
}

/// The cover dialog's result. Width and height are as the image is shown.
#[derive(serde::Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum CoverPick {
    Chosen {
        /// What an edit names this cover by.
        id: u64,
        name: String,
        width: u32,
        height: u32,
        bytes: usize,
    },
    Cancelled,
}

/// Save progress. Carries indexes and file names, never paths.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum TagUpdate {
    Started {
        count: usize,
    },
    /// One file: the name of its tagged copy, or why there is none. `cleaned` is false when
    /// a temporary file could not be removed.
    File {
        index: usize,
        saved: Option<String>,
        error: Option<String>,
        cleaned: bool,
    },
    Done,
    /// Stopped before every file was saved; a file it was working on is left without a copy.
    Cancelled {
        cleaned: bool,
    },
}

/// The tags of each of `paths`, in order.
fn read_all(paths: &[PathBuf]) -> Vec<TagFile> {
    let names = inputs::display_names(paths);
    paths
        .iter()
        .zip(names)
        .map(|(path, name)| match audio_tags::read_tags(path) {
            Ok(tags) => TagFile {
                name,
                tags: Some(tags),
                error: None,
            },
            Err(error) => TagFile {
                name,
                tags: None,
                error: Some(error.message()),
            },
        })
        .collect()
}

/// Opens the file dialog and replaces the Tags selection with the music files chosen, read.
#[tauri::command]
pub async fn choose_tag_files(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, TagState>,
) -> Result<TagPick, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Tags are only available in the main window.".into());
    }
    if state.running.load(Ordering::Acquire) {
        return Err(RUNNING.into());
    }
    let _picking = claim(&state.picking).ok_or("The file dialog is already open.")?;
    let parent = window.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        let picked = parent
            .dialog()
            .file()
            .set_parent(&parent)
            .set_title("Choose music files")
            .add_filter("Music", &MUSIC)
            .blocking_pick_files()
            .filter(|files| !files.is_empty())?;
        let mut offered = Vec::with_capacity(picked.len());
        let mut not_files = 0;
        for file in picked {
            match file.into_path() {
                Ok(path) => offered.push(path),
                Err(_) => not_files += 1,
            }
        }
        Some(inputs::classify_any_file(&offered).map(|mut accepted| {
            accepted.skipped.not_local += not_files;
            let (music, other): (Vec<_>, Vec<_>) = accepted
                .paths
                .into_iter()
                .partition(|path| AudioFormat::from_path(path).is_some());
            accepted.skipped.unsupported += other.len();
            let files = read_all(&music);
            (music, files, accepted.skipped)
        }))
    })
    .await
    .map_err(|_| "The file dialog could not be opened.".to_string())?;
    let (paths, files, skipped) = match picked {
        None => return Ok(TagPick::Cancelled),
        Some(result) => result?,
    };
    let skipped = skipped.summary();
    if paths.is_empty() {
        return Err(skipped.map_or_else(
            || "No files were chosen.".to_string(),
            |summary| format!("No music files were chosen. {summary}."),
        ));
    }
    let version = state.replace(paths)?;
    Ok(TagPick::Chosen {
        files,
        skipped,
        version,
    })
}

/// Opens the file dialog for a JPEG or PNG image to set as the cover, and checks it.
#[tauri::command]
pub async fn choose_cover_image(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, TagState>,
) -> Result<CoverPick, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Tags are only available in the main window.".into());
    }
    if state.running.load(Ordering::Acquire) {
        return Err(RUNNING.into());
    }
    let _picking = claim(&state.picking).ok_or("The file dialog is already open.")?;
    let parent = window.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        let path = parent
            .dialog()
            .file()
            .set_parent(&parent)
            .set_title("Choose a cover image")
            .add_filter("JPEG or PNG image", &COVERS)
            .blocking_pick_file()?
            .into_path()
            .map_err(|_| "Choose an image on a local drive.".to_string());
        Some(path.and_then(|path| {
            let accepted =
                inputs::classify_any_file(std::slice::from_ref(&path)).map_err(str::to_string)?;
            let Some(path) = accepted.paths.into_iter().next() else {
                return Err("Choose an image file on a local drive, not a link.".into());
            };
            let image = write::load_cover(&path).map_err(|error| error.message().to_owned())?;
            Ok((path, image))
        }))
    })
    .await
    .map_err(|_| "The file dialog could not be opened.".to_string())?;
    let (path, image) = match picked {
        None => return Ok(CoverPick::Cancelled),
        Some(result) => result?,
    };
    let name = inputs::display_names(std::slice::from_ref(&path)).remove(0);
    let id = state.choose_cover(path)?;
    Ok(CoverPick::Chosen {
        id,
        name,
        width: image.width(),
        height: image.height(),
        bytes: image.bytes().len(),
    })
}

/// Saves a tagged copy of each chosen file at `files`, each with `edit`, beside its source.
/// `version` must be the selection's, and `edit`'s cover the latest chosen.
#[tauri::command]
pub async fn save_tagged_copies(
    window: tauri::WebviewWindow,
    version: u64,
    run: u64,
    files: Vec<usize>,
    edit: TagEdit<u64>,
    channel: Channel<TagUpdate>,
) -> Result<(), String> {
    if window.label() != MAIN_WINDOW {
        return Err("Tags are only available in the main window.".into());
    }
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<TagState>();
        let (paths, _running) = {
            let selection = state
                .selection
                .lock()
                .map_err(|_| "The selection could not be read.")?;
            if selection.1 != version {
                return Err("The chosen files changed. Choose them again.".to_string());
            }
            let paths = chosen(&selection.0, &files)?;
            let running = claim(&state.running).ok_or(RUNNING)?;
            (paths, running)
        };
        edit.check().map_err(|error| error.message().to_owned())?;
        let edit = edit.with_cover(|id| state.load_cover(id))?;
        let cancel = AtomicBool::new(false);
        save_all(&paths, &edit, &cancel, &|| state.stopped(run), &|update| {
            // A page that is gone no longer listens; the copies are still saved.
            let _ = channel.send(update);
        });
        Ok(())
    })
    .await
    .map_err(|_| "The copies could not be saved.".to_string())?
}

/// The paths at `files`, in order. An index outside the selection, or one given twice, is
/// refused, so the page cannot ask for anything it was not shown.
fn chosen(selection: &[PathBuf], files: &[usize]) -> Result<Vec<(usize, PathBuf)>, String> {
    let mut seen = vec![false; selection.len()];
    let mut paths = Vec::with_capacity(files.len());
    for &index in files {
        match seen.get_mut(index) {
            Some(taken) if !*taken => {
                *taken = true;
                paths.push((index, selection[index].clone()));
            }
            _ => return Err("The chosen files changed. Choose them again.".into()),
        }
    }
    if paths.is_empty() {
        return Err("Choose the files to save tagged copies of.".into());
    }
    Ok(paths)
}

/// Saves each file's copy in turn, sending its outcome. `stopped` is asked before each file
/// and while it is copied; once it says so, `cancel` is set and the run ends as cancelled.
fn save_all(
    paths: &[(usize, PathBuf)],
    edit: &TagEdit,
    cancel: &AtomicBool,
    stopped: &dyn Fn() -> bool,
    send: &dyn Fn(TagUpdate),
) {
    send(TagUpdate::Started { count: paths.len() });
    for (index, path) in paths {
        if stopped() {
            send(TagUpdate::Cancelled { cleaned: true });
            return;
        }
        let end = tag_copy(path, edit, &|| {
            if stopped() {
                cancel.store(true, Ordering::SeqCst);
            }
            cancel.load(Ordering::SeqCst)
        });
        let index = *index;
        match end {
            JobEnd::Finished { output, .. } => send(TagUpdate::File {
                index,
                saved: output
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned()),
                error: None,
                cleaned: true,
            }),
            JobEnd::Failed { message, cleaned } | JobEnd::Skipped { message, cleaned } => {
                send(TagUpdate::File {
                    index,
                    saved: None,
                    error: Some(message),
                    cleaned,
                });
            }
            JobEnd::Cancelled { cleaned } => {
                send(TagUpdate::Cancelled { cleaned });
                return;
            }
        }
    }
    send(TagUpdate::Done);
}

/// Copies `source` beside it with `edit` made in its tags, as `<name> tagged.<extension>`.
/// `stop` is asked between steps; a copy that is stopped or fails is removed.
pub fn tag_copy(source: &Path, edit: &TagEdit, stop: &dyn Fn() -> bool) -> JobEnd {
    let failed = |message: &str| JobEnd::Failed {
        message: message.to_owned(),
        cleaned: true,
    };
    if stop() {
        return JobEnd::Cancelled { cleaned: true };
    }
    let Some(format) = AudioFormat::from_path(source) else {
        return failed(TagError::Unsupported.message());
    };
    let (Some(dir), Some(stem), Some(extension)) = (
        source.parent(),
        source.file_stem().map(|stem| stem.to_string_lossy()),
        source.extension().and_then(|extension| extension.to_str()),
    ) else {
        return failed(TagError::Unsupported.message());
    };
    let before = match fs::symlink_metadata(source) {
        Ok(meta) if meta.is_file() => meta,
        _ => return failed("This file could not be read."),
    };
    let cover = match &edit.cover {
        write::Change::Set(image) => image.bytes().len() as u64,
        _ => 0,
    };
    if let Err(message) = free_space::check(dir, Some(before.len().saturating_add(cover))) {
        return failed(&message);
    }
    let cancel = AtomicBool::new(false);
    let discard = |reserved: ReservedOutput, message: String| {
        if stop() {
            cancel.store(true, Ordering::SeqCst);
        }
        convert_job::discard(reserved, &cancel, message)
    };
    let not_created =
        |error: PublishError| format!("The copy could not be created next to the file. {error}");
    let mut reserved = match ReservedOutput::create(dir) {
        Ok(reserved) => reserved,
        Err(error) => return failed(&not_created(error)),
    };
    if let Err(error) = reserved.keep() {
        return discard(reserved, not_created(error));
    }
    if let Err(message) = copy_into(source, reserved.temp_path(), &before) {
        return discard(reserved, message);
    }
    if stop() {
        return discard(reserved, String::new());
    }
    if let Err(error) = write::edit(reserved.temp_path(), format, edit) {
        return discard(reserved, error.message().to_owned());
    }
    if stop() {
        return discard(reserved, String::new());
    }
    let extension = extension.to_ascii_lowercase();
    // Planned from a name in another folder, so the planner does not skip the name as the
    // source's own.
    let named = PathBuf::from(LABEL).join(media_split::named_part(&stem, LABEL, &extension));
    convert_job::publish_planned(reserved, dir, &named, &extension)
}

/// Copies `source`, as `before` describes it, into `temp`. A source that changes while it is
/// copied is refused rather than copied half old and half new.
fn copy_into(source: &Path, temp: &Path, before: &Metadata) -> Result<(), String> {
    let unreadable = || "This file could not be read.".to_string();
    let mut from = File::open(source).map_err(|_| unreadable())?;
    let mut to = OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(temp)
        .map_err(|error| not_written(error.kind()))?;
    io::copy(&mut from, &mut to).map_err(|error| match error.kind() {
        kind if drive_full(kind).is_some() => not_written(kind),
        _ => unreadable(),
    })?;
    to.sync_all().map_err(|error| not_written(error.kind()))?;
    let after = from.metadata().map_err(|_| unreadable())?;
    if after.len() != before.len() || after.modified().ok() != before.modified().ok() {
        return Err("The file changed while it was copied. Try again once it has settled.".into());
    }
    Ok(())
}

fn not_written(kind: io::ErrorKind) -> String {
    match drive_full(kind) {
        Some(reason) => format!("The copy could not be written. {reason}"),
        None => "The copy could not be written.".to_string(),
    }
}

/// Stops the save running as `run`.
#[tauri::command]
pub fn cancel_tagging(run: u64, state: tauri::State<'_, TagState>) {
    state.cancel_run.store(run, Ordering::Release);
}

#[cfg(test)]
mod tests;
