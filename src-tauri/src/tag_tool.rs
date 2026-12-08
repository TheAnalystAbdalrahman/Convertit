//! The Tags tool's native side (#133): music files chosen for tag editing, their tags, a
//! chosen cover image, and edited copies saved beside the files.
//!
//! Chosen paths stay in Rust. The page gets names, the tags read from each file and the size
//! of a chosen cover, and names files by their place in the selection and a cover by its
//! number. An edit is made in a copy, written under a temporary name beside its source and
//! published as `<name> tagged.<extension>` once its tags read back; the source is never
//! changed. A cover is read and checked once, when it is chosen; that image is the one its
//! preview shows and the one set in every file.
//!
//! A copy's temporary file is recorded in the job history before it stops deleting itself,
//! so one a crash leaves is removed at the next launch. The source is held open, with no
//! writer allowed, while it is copied. Closing the window stops a save and waits for it.
//!
//! Covers are shown on the page as small PNG previews made here, as `data:` URLs. One is
//! made at a time, and a request a newer one replaced is dropped before it is made.

use std::collections::HashSet;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use tauri::Manager;
use tauri::ipc::Channel;
use tauri_plugin_dialog::DialogExt;

use crate::audio_tags::write::{self, CoverImage, TagEdit};
use crate::audio_tags::{self, AudioFormat, TagError, Tags};
use crate::convert_job::{self, JobEnd};
use crate::job_history::JobHistory;
use crate::job_store::Partial;
use crate::output_file::{PublishError, ReservedOutput, drive_full};
use crate::{free_space, image_convert, inputs, media_split};

const MAIN_WINDOW: &str = "main";
const RUNNING: &str = "Tagged copies are being saved. Stop them or wait until they finish.";
/// The music files the Tags tool takes, as the file dialog offers them.
const MUSIC: [&str; 5] = ["mp3", "m4a", "flac", "ogg", "opus"];
const COVERS: [&str; 3] = ["jpg", "jpeg", "png"];
/// What a copy's name adds to its source's, as in `song tagged.mp3`.
const LABEL: &str = "tagged";
/// How much of a file is copied between asks whether to stop.
const CHUNK: usize = 1 << 20;
const IN_USE: &str = "Another program is writing to this file. Try again once it has finished.";
/// A preview dropped because a newer one was asked for.
const REPLACED: &str = "A newer preview was asked for.";
/// The longest side of a cover's preview, in pixels.
const PREVIEW_SIDE: u32 = 192;

/// Files and a cover chosen for Tags. Separate from the other tools' selections.
#[derive(Default)]
pub struct TagState {
    /// The paths and their version, bumped whenever they change.
    selection: Mutex<(Vec<PathBuf>, u64)>,
    /// The chosen cover image, as it was read and checked, and its number. The page names it
    /// by that number.
    cover: Mutex<Option<(u64, CoverImage)>>,
    covers: AtomicU64,
    /// Held while a preview is made, so one is made at a time. It guards no data.
    previewing: Mutex<()>,
    /// The latest preview of a chosen file's cover asked for.
    previews_asked: AtomicU64,
    picking: AtomicBool,
    /// Set, and read, only while `selection` is locked, so a new choice of files never
    /// overlaps a save of the old one.
    running: AtomicBool,
    runs: Mutex<Runs>,
}

/// The save that is running, by the page's ID for it, and what was asked of it.
#[derive(Default)]
struct Runs {
    /// The running save's ID; 0 when none runs.
    active: u64,
    /// The running save was asked to stop. It stays asked until the save ends.
    stop: bool,
    /// Saves the page asked to stop before they were let in, so a Stop sent with a slow start
    /// still stops it. Each stays until its save is let in or refused. Only saves not yet
    /// seen are kept, and a full list takes no more, so no Stop takes another's place.
    early: Vec<u64>,
    /// Every save let in or refused since launch, one number each. A Stop for one of them
    /// is late, and ignored: the page numbers saves at random, so only this tells.
    seen: HashSet<u64>,
    /// The window asked to close: close it once the save has cleaned up.
    close_after: bool,
}

impl Runs {
    /// Notes that save `run` was let in or refused, so a Stop for it from now on is late.
    fn see(&mut self, run: u64) {
        self.early.retain(|&early| early != run);
        self.seen.insert(run);
    }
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

    /// Remembers `image` as the chosen cover and returns the number the page names it by.
    fn choose_cover(&self, image: CoverImage) -> Result<u64, String> {
        let mut cover = self
            .cover
            .lock()
            .map_err(|_| "The cover could not be chosen.")?;
        let id = self.covers.fetch_add(1, Ordering::Relaxed) + 1;
        *cover = Some((id, image));
        Ok(id)
    }

    /// The cover the page names as `id`, which must be the latest chosen, as it was when chosen:
    /// a file changed since is not read again.
    fn load_cover(&self, id: u64) -> Result<CoverImage, String> {
        match &*self
            .cover
            .lock()
            .map_err(|_| "The cover could not be read.")?
        {
            Some((chosen, image)) if *chosen == id => Ok(image.clone()),
            _ => Err("Choose the cover image again.".into()),
        }
    }

    /// Runs `make` once no other preview is being made.
    fn one_preview_at_a_time<T>(&self, make: impl FnOnce() -> T) -> T {
        let _turn = self
            .previewing
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        make()
    }

    /// Asks for a preview of a chosen file's cover, replacing any asked for before.
    fn ask_preview(&self) -> u64 {
        self.previews_asked.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Runs `make` for the preview asked for as `asked`, once no other preview is being made,
    /// unless a newer one was asked for by then: then it is dropped without being made.
    fn latest_preview<T>(
        &self,
        asked: u64,
        make: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        self.one_preview_at_a_time(|| {
            if self.previews_asked.load(Ordering::Acquire) != asked {
                return Err(REPLACED.into());
            }
            make()
        })
    }

    /// Marks save `run` as running, stopped already if the page asked before it started.
    /// Zero is never a run.
    fn start(&self, run: u64) -> Result<(), String> {
        if run == 0 {
            return Err("The copies could not be saved.".into());
        }
        let mut runs = self
            .runs
            .lock()
            .map_err(|_| "The copies could not be saved.")?;
        runs.stop = runs.early.contains(&run);
        runs.active = run;
        runs.close_after = false;
        runs.see(run);
        Ok(())
    }

    /// Notes that save `run` was refused, so a Stop for it from now on is late.
    fn refused(&self, run: u64) {
        if let Ok(mut runs) = self.runs.lock() {
            runs.see(run);
        }
    }

    /// Asks save `run` to stop. A Stop for a save not yet let in or refused is kept until it
    /// is; one for a save already seen is ignored, so a late Stop never stops another.
    fn cancel(&self, run: u64) {
        let Ok(mut runs) = self.runs.lock() else {
            return;
        };
        if run == 0 {
            return;
        }
        if runs.active == run {
            runs.stop = true;
        } else if !runs.seen.contains(&run)
            && !runs.early.contains(&run)
            && runs.early.len() < EARLY_STOPS
        {
            runs.early.push(run);
        }
    }

    /// Whether the running save was asked to stop.
    fn stopped(&self) -> bool {
        // A poisoned lock means a panic elsewhere; stopping is the safe answer.
        self.runs.lock().map_or(true, |runs| runs.stop)
    }

    /// Asks the running save to stop and the window to close once it has cleaned up. Returns
    /// `false` when no save runs, so the window can close now.
    pub fn stop_for_close(&self) -> bool {
        let Ok(mut runs) = self.runs.lock() else {
            return false;
        };
        if runs.active == 0 {
            return false;
        }
        runs.stop = true;
        runs.close_after = true;
        true
    }

    /// Ends the running save. Returns whether the window asked to close while it ran.
    fn finish(&self) -> bool {
        match self.runs.lock() {
            Ok(mut runs) => {
                runs.active = 0;
                runs.stop = false;
                std::mem::take(&mut runs.close_after)
            }
            Err(_) => true,
        }
    }

    /// Admits save `run` of the files at `files` in selection `version`: their paths, and the
    /// guard that keeps another save and a new selection out until [`TagState::end`].
    fn admit(
        &self,
        version: u64,
        run: u64,
        files: &[usize],
    ) -> Result<(Vec<(usize, PathBuf)>, Flag<'_>), String> {
        let admitted = self.try_admit(version, run, files);
        if admitted.is_err() {
            self.refused(run);
        }
        admitted
    }

    fn try_admit(
        &self,
        version: u64,
        run: u64,
        files: &[usize],
    ) -> Result<(Vec<(usize, PathBuf)>, Flag<'_>), String> {
        let selection = self
            .selection
            .lock()
            .map_err(|_| "The selection could not be read.")?;
        if selection.1 != version {
            return Err("The chosen files changed. Choose them again.".into());
        }
        let paths = chosen(&selection.0, files)?;
        let running = claim(&self.running).ok_or(RUNNING)?;
        self.start(run)?;
        Ok((paths, running))
    }

    /// Ends the save `running` admitted, letting the next save and a new selection in.
    /// Returns whether the window asked to close while it ran.
    fn end(&self, running: Flag<'_>) -> bool {
        let close = self.finish();
        drop(running);
        close
    }
}

/// How many early Stops are kept at once. The page sends at most one, for its one save
/// waiting to start; the limit only bounds a page that sends Stops for saves it never asks
/// for, and then the Stops already kept stay.
const EARLY_STOPS: usize = 64;

/// Where a copy's temporary file is recorded before it stops deleting itself, so one that a
/// crash leaves behind is removed at the next launch.
pub trait Ledger {
    fn record(&self, partial: &Partial) -> Result<(), String>;
    /// Called once the file is gone, published or removed.
    fn forget(&self, partial: &Partial);
}

impl Ledger for JobHistory {
    fn record(&self, partial: &Partial) -> Result<(), String> {
        self.with(|store| store.record_loose(partial.clone()))
            .map_err(|error| format!("The copy could not be started. {error}"))
    }

    fn forget(&self, partial: &Partial) {
        // Left recorded if this fails: the next launch finds the file gone and forgets it.
        let _ = self.with(|store| store.forget_loose(partial));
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
        /// A small PNG of it, as a `data:` URL.
        preview: Option<String>,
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
    let bytes = image.bytes().len();
    let (width, height) = (image.width(), image.height());
    let app = window.app_handle().clone();
    let (image, preview) = tauri::async_runtime::spawn_blocking(move || {
        let preview = app
            .state::<TagState>()
            .one_preview_at_a_time(|| preview(image.bytes()));
        (image, preview)
    })
    .await
    .map_err(|_| "The cover image could not be chosen.".to_string())?;
    // The image read and checked now is the one shown and the one saved.
    let id = state.choose_cover(image)?;
    Ok(CoverPick::Chosen {
        id,
        name,
        width,
        height,
        bytes,
        preview,
    })
}

/// A small PNG of the cover the chosen file at `index` shows, as a `data:` URL, or `None` when
/// it has none, or none that can be shown. `version` must be the selection's.
#[tauri::command]
pub async fn cover_preview(
    window: tauri::WebviewWindow,
    version: u64,
    index: usize,
) -> Result<Option<String>, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Tags are only available in the main window.".into());
    }
    let app = window.app_handle().clone();
    let asked = app.state::<TagState>().ask_preview();
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<TagState>();
        state.latest_preview(asked, || {
            let path = {
                let selection = state
                    .selection
                    .lock()
                    .map_err(|_| "The selection could not be read.")?;
                match selection.0.get(index) {
                    Some(path) if selection.1 == version => path.clone(),
                    _ => return Err("The chosen files changed. Choose them again.".to_string()),
                }
            };
            let cover =
                audio_tags::read_cover(&path).map_err(|error| error.message().to_owned())?;
            Ok(cover.and_then(|bytes| preview(&bytes)))
        })
    })
    .await
    .map_err(|_| "The cover could not be shown.".to_string())?
}

/// `image`, a JPEG, PNG or WebP file, as a PNG at most [`PREVIEW_SIDE`] pixels on its longer
/// side, shown as it is turned, with its colour profile, in a `data:` URL. `None` for an image
/// that cannot be decoded within the converter's limits.
fn preview(image: &[u8]) -> Option<String> {
    preview_png(image).map(|png| format!("data:image/png;base64,{}", base64(&png)))
}

fn preview_png(image: &[u8]) -> Option<Vec<u8>> {
    use image::ImageEncoder;
    let decoded = image_convert::decode(image).ok()?;
    let image = decoded.image;
    // Made smaller to fit, never larger.
    let small = if image.width() > PREVIEW_SIDE || image.height() > PREVIEW_SIDE {
        image.thumbnail(PREVIEW_SIDE, PREVIEW_SIDE)
    } else {
        image
    };
    // Grey stays grey, so a grey profile still fits it; the decoder keeps only a profile
    // that fits the pixels.
    let small = if small.color().has_color() {
        image::DynamicImage::ImageRgba8(small.into_rgba8())
    } else {
        image::DynamicImage::ImageLumaA8(small.into_luma_alpha8())
    };
    let mut png = Vec::new();
    let mut encoder = image::codecs::png::PngEncoder::new(&mut png);
    if let Some(icc) = decoded.icc {
        // The pixels are still in the profile's colour space, so it is kept with them.
        encoder.set_icc_profile(icc).ok()?;
    }
    small.write_with_encoder(encoder).ok()?;
    Some(png)
}

/// `bytes` in standard Base64, with padding.
fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let group = chunk.iter().enumerate().fold(0u32, |group, (at, &byte)| {
            group | u32::from(byte) << (16 - 8 * at)
        });
        for at in 0..4 {
            if at <= chunk.len() {
                let digit = (group >> (18 - 6 * at)) & 0x3F;
                text.push(char::from(DIGITS[digit as usize]));
            } else {
                text.push('=');
            }
        }
    }
    text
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
        let (paths, running) = state.admit(version, run, &files)?;
        let ready = edit
            .check()
            .map_err(|error| error.message().to_owned())
            .and_then(|()| edit.with_cover(|id| state.load_cover(id)));
        let (close, saved) = match ready {
            Ok(edit) => {
                let history = app.state::<JobHistory>();
                let send = |update| {
                    // A page that is gone no longer listens; the copies are still saved.
                    let _ = channel.send(update);
                };
                (
                    run_save(&state, running, &paths, &edit, history.inner(), &send),
                    Ok(()),
                )
            }
            Err(message) => (state.end(running), Err(message)),
        };
        if close {
            let _ = window.close();
        }
        saved
    })
    .await
    .map_err(|_| "The copies could not be saved.".to_string())?
}

/// Runs a save [`TagState::admit`] let in, and ends it before sending its last update, so
/// the page can start the next save, or choose other files, as soon as it hears this one
/// ended. Returns whether the window asked to close while it ran.
fn run_save(
    state: &TagState,
    running: Flag<'_>,
    paths: &[(usize, PathBuf)],
    edit: &TagEdit,
    ledger: &dyn Ledger,
    send: &dyn Fn(TagUpdate),
) -> bool {
    let cancel = AtomicBool::new(false);
    let last = save_all(paths, edit, ledger, &cancel, &|| state.stopped(), send);
    let close = state.end(running);
    send(last);
    close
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

/// Saves each file's copy in turn, sending its outcome, and returns the update that ends the
/// run, [`TagUpdate::Done`] or [`TagUpdate::Cancelled`], for the caller to send. `stopped` is
/// asked before each file and while it is copied; once it says so, `cancel` is set and the
/// run ends as cancelled.
fn save_all(
    paths: &[(usize, PathBuf)],
    edit: &TagEdit,
    ledger: &dyn Ledger,
    cancel: &AtomicBool,
    stopped: &dyn Fn() -> bool,
    send: &dyn Fn(TagUpdate),
) -> TagUpdate {
    send(TagUpdate::Started { count: paths.len() });
    for (index, path) in paths {
        if stopped() {
            return TagUpdate::Cancelled { cleaned: true };
        }
        let end = tag_copy(path, edit, ledger, &|| {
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
            JobEnd::Cancelled { cleaned } => return TagUpdate::Cancelled { cleaned },
        }
    }
    TagUpdate::Done
}

/// Copies `source` beside it with `edit` made in its tags, as `<name> tagged.<extension>`.
/// `stop` is asked between steps and while the file is copied; a copy that is stopped or
/// fails is removed. The temporary file is recorded in `ledger` until it is gone.
pub fn tag_copy(
    source: &Path,
    edit: &TagEdit,
    ledger: &dyn Ledger,
    stop: &dyn Fn() -> bool,
) -> JobEnd {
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
    // Held until the copy is made, so no other program can write the file meanwhile.
    let (mut from, before) = match open_source(source) {
        Ok(opened) => opened,
        Err(message) => return failed(message),
    };
    let cover = match &edit.cover {
        write::Change::Set(image) => image.bytes().len() as u64,
        _ => 0,
    };
    if let Err(message) = free_space::check(dir, Some(before.len().saturating_add(cover))) {
        return failed(&message);
    }
    let cancel = AtomicBool::new(false);
    // `None` when the copy was stopped; a copy that failed ends as cancelled too if a stop
    // was asked for meanwhile.
    let discard = |reserved: ReservedOutput, message: Option<String>| {
        if message.is_none() || stop() {
            cancel.store(true, Ordering::SeqCst);
        }
        convert_job::discard(reserved, &cancel, message.unwrap_or_default())
    };
    let (reserved, partial) = match reserve(dir, ledger) {
        Ok(reserved) => reserved,
        Err(end) => return end,
    };
    let end = (|| {
        if let Err(copied) = copy_into(&mut from, reserved.temp_path(), &before, stop) {
            let message = match copied {
                Copied::Stopped => None,
                Copied::Failed(message) => Some(message),
            };
            return discard(reserved, message);
        }
        drop(from);
        fill_and_publish(
            reserved, format, edit, dir, &stem, extension, stop, &discard,
        )
    })();
    let gone = match &end {
        JobEnd::Finished { .. } => true,
        JobEnd::Cancelled { cleaned }
        | JobEnd::Failed { cleaned, .. }
        | JobEnd::Skipped { cleaned, .. } => *cleaned,
    };
    if gone {
        ledger.forget(&partial);
    }
    end
}

/// Reserves a temporary file in `dir` and records it in `ledger` before keeping it. The file
/// deletes itself if the process ends before it is recorded, and is removed at the next
/// launch if the process ends after.
fn reserve(dir: &Path, ledger: &dyn Ledger) -> Result<(ReservedOutput, Partial), JobEnd> {
    let not_created =
        |error: PublishError| format!("The copy could not be created next to the file. {error}");
    let failed = |message: String, cleaned: bool| JobEnd::Failed { message, cleaned };
    let mut reserved =
        ReservedOutput::create(dir).map_err(|error| failed(not_created(error), true))?;
    let partial = Partial::reserved(&reserved);
    // Not recorded: dropping it removes it.
    ledger
        .record(&partial)
        .map_err(|message| failed(message, true))?;
    if let Err(error) = reserved.keep() {
        let cleaned = reserved.discard().is_ok();
        if cleaned {
            ledger.forget(&partial);
        }
        return Err(failed(not_created(error), cleaned));
    }
    Ok((reserved, partial))
}

/// Tags the copy in `reserved` and publishes it beside its source.
#[allow(clippy::too_many_arguments)]
fn fill_and_publish(
    reserved: ReservedOutput,
    format: AudioFormat,
    edit: &TagEdit,
    dir: &Path,
    stem: &str,
    extension: &str,
    stop: &dyn Fn() -> bool,
    discard: &dyn Fn(ReservedOutput, Option<String>) -> JobEnd,
) -> JobEnd {
    if stop() {
        return discard(reserved, None);
    }
    if let Err(error) = write::edit(reserved.temp_path(), format, edit) {
        return discard(reserved, Some(error.message().to_owned()));
    }
    if stop() {
        return discard(reserved, None);
    }
    let extension = extension.to_ascii_lowercase();
    // Planned from a name in another folder, so the planner does not skip the name as the
    // source's own.
    let named = PathBuf::from(LABEL).join(media_split::named_part(stem, LABEL, &extension));
    convert_job::publish_planned(reserved, dir, &named, &extension)
}

/// Opens `source` itself, never a link's target, to copy it. Others may keep reading it, but
/// nobody can write, rename or delete it until the handle closes, so the copy cannot be half
/// old and half new. A file another program already has open for writing is refused.
fn open_source(source: &Path) -> Result<(File, Metadata), &'static str> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
    let unreadable = "This file could not be read.";
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        // A link opened here is the link itself, which is refused below.
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(source)
        .map_err(|error| match error.raw_os_error() {
            // ERROR_SHARING_VIOLATION
            Some(32) => IN_USE,
            _ => unreadable,
        })?;
    match file.metadata() {
        Ok(meta) if meta.is_file() => Ok((file, meta)),
        _ => Err(unreadable),
    }
}

/// Why a copy was not made.
enum Copied {
    Stopped,
    Failed(String),
}

/// Copies `from`, as `before` describes it, into `temp`, asking `stop` after each chunk.
fn copy_into(
    from: &mut File,
    temp: &Path,
    before: &Metadata,
    stop: &dyn Fn() -> bool,
) -> Result<(), Copied> {
    let unreadable = || Copied::Failed("This file could not be read.".into());
    let unwritten = |error: io::Error| Copied::Failed(not_written(error.kind()));
    let mut to = OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(temp)
        .map_err(unwritten)?;
    let mut chunk = vec![0; CHUNK];
    loop {
        let read = match from.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(unreadable()),
        };
        to.write_all(&chunk[..read]).map_err(unwritten)?;
        if stop() {
            return Err(Copied::Stopped);
        }
    }
    to.sync_all().map_err(unwritten)?;
    // Nobody could write it while it was held; checked as well, in case anything did.
    let after = from.metadata().map_err(|_| unreadable())?;
    if after.len() != before.len() || after.modified().ok() != before.modified().ok() {
        return Err(Copied::Failed(
            "The file changed while it was copied. Try again once it has settled.".into(),
        ));
    }
    Ok(())
}

fn not_written(kind: io::ErrorKind) -> String {
    match drive_full(kind) {
        Some(reason) => format!("The copy could not be written. {reason}"),
        None => "The copy could not be written.".to_string(),
    }
}

/// Stops the save running as `run`, or about to.
#[tauri::command]
pub fn cancel_tagging(run: u64, state: tauri::State<'_, TagState>) {
    state.cancel(run);
}

#[cfg(test)]
mod tests;
