#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod archive_name;
mod inputs;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tauri::ipc::Channel;
use tauri::{DragDropEvent, Manager, WindowEvent};
use tauri_plugin_dialog::DialogExt;

mod audio_tags;
mod batch;
mod checksum;
mod checksum_list;
mod convert_job;
mod detail;
mod duplicates;
mod engine_locator;
mod engine_process;
mod filter_escape;
mod free_space;
mod heif_decode;
mod heif_engine;
mod heif_header;
mod image_convert;
mod image_metadata;
mod image_pdf;
mod job_history;
mod job_store;
mod jpeg_fit;
mod launch;
mod media_convert;
mod media_inspect;
mod media_join;
mod media_probe;
mod media_split;
mod output_file;
mod output_path;
mod pdf_edit;
mod pdf_engine;
mod pdf_info;
mod pdf_merge;
mod pdf_optimize;
mod pdf_pages;
mod pdf_password;
mod pdf_split;
mod photo_pdf;
mod portable;
mod recycle;
mod rename_apply;
mod rename_preview;
mod rename_session;
mod subtitle_burn;
mod subtitle_extract;
mod subtitle_job;
mod subtitle_session;
mod subtitle_text;
mod tag_tool;
mod un7z;
mod unzip;
mod unzip_job;
mod unzip_session;
mod video_convert;
mod video_job;
mod zip_create;
mod zip_job;
mod zip_session;

const MAIN_WINDOW: &str = "main";
const BUSY: &str = "Wait until the file dialog is closed and earlier files have been checked.";
const SELECTION_FAILED: &str = "The selection could not be updated.";
const LEFT_CONVERT: &str = "You left Convert before the dropped files were checked.";
const LEFT_CONVERT_OPENED: &str = "You left Convert before the opened files were checked.";

#[derive(serde::Serialize)]
struct AppInfo {
    name: String,
    version: String,
}

/// Selection state, changed only under one short lock that is never held across an await.
#[derive(Default)]
struct Shared {
    paths: Vec<PathBuf>,
    /// Drops are only accepted while the page reports the Convert workspace. Starts false, so
    /// nothing is accepted before the page has said which workspace is showing.
    convert_active: bool,
    /// Bumped by every picker run, drop and workspace change. Work started under an older value
    /// is stale and cannot commit.
    epoch: u64,
    /// Bumped only when `paths` changes. Inspection of an older selection stops early.
    generation: u64,
}

/// Chosen input paths stay on the native side; only display names reach the webview.
#[derive(Default)]
struct InputSelection {
    shared: Mutex<Shared>,
    /// Held while the file dialog is open or a drop is being checked: one operation at a time.
    busy: Arc<AtomicBool>,
    drop_updates: Mutex<Option<Channel<DropUpdate>>>,
}

/// Releases the busy flag however the operation ends, including from the drop worker.
#[derive(Debug)]
struct BusyGuard(Arc<AtomicBool>);

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl InputSelection {
    fn try_busy(&self) -> Option<BusyGuard> {
        self.busy
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| BusyGuard(Arc::clone(&self.busy)))
    }

    /// Starts an operation in Convert and returns its token, or `None` outside Convert.
    fn begin(&self) -> Result<Option<u64>, &'static str> {
        let mut shared = self.shared.lock().map_err(|_| SELECTION_FAILED)?;
        if !shared.convert_active {
            return Ok(None);
        }
        shared.epoch = shared.epoch.wrapping_add(1);
        Ok(Some(shared.epoch))
    }

    fn convert_active(&self) -> bool {
        self.shared.lock().is_ok_and(|shared| shared.convert_active)
    }

    /// A workspace change makes every operation in progress stale.
    fn set_convert_active(&self, active: bool) -> Result<(), &'static str> {
        let mut shared = self.shared.lock().map_err(|_| SELECTION_FAILED)?;
        if shared.convert_active != active {
            shared.convert_active = active;
            shared.epoch = shared.epoch.wrapping_add(1);
        }
        Ok(())
    }

    fn is_current(&self, token: u64) -> bool {
        self.shared
            .lock()
            .is_ok_and(|shared| shared.convert_active && shared.epoch == token)
    }

    /// Replaces the selection only if `token` is still current, and returns the new
    /// selection's generation. `Ok(None)` means stale.
    fn commit(&self, token: u64, paths: Vec<PathBuf>) -> Result<Option<u64>, &'static str> {
        let mut shared = self.shared.lock().map_err(|_| SELECTION_FAILED)?;
        if !shared.convert_active || shared.epoch != token {
            return Ok(None);
        }
        shared.paths = paths;
        shared.generation = shared.generation.wrapping_add(1);
        Ok(Some(shared.generation))
    }

    /// The chosen paths and their generation.
    #[cfg(test)]
    fn snapshot(&self) -> Result<(Vec<PathBuf>, u64), &'static str> {
        let shared = self.shared.lock().map_err(|_| SELECTION_FAILED)?;
        Ok((shared.paths.clone(), shared.generation))
    }

    /// The paths of selection `generation`, or `None` once another selection replaced it.
    fn paths_of(&self, generation: u64) -> Result<Option<Vec<PathBuf>>, &'static str> {
        let shared = self.shared.lock().map_err(|_| SELECTION_FAILED)?;
        Ok((shared.generation == generation).then(|| shared.paths.clone()))
    }

    fn generation(&self) -> Option<u64> {
        self.shared.lock().ok().map(|shared| shared.generation)
    }

    /// The file at `index` of selection `generation`, the one the page inspected and chose
    /// settings for. A newer selection refuses, so its file never gets the older choices.
    fn source(&self, index: usize, generation: u64) -> Result<PathBuf, &'static str> {
        let shared = self.shared.lock().map_err(|_| SELECTION_FAILED)?;
        if shared.generation != generation {
            return Err("The chosen files changed. Check the file and track, then convert again.");
        }
        shared
            .paths
            .get(index)
            .cloned()
            .ok_or("That file is no longer chosen.")
    }

    fn drop_channel(&self) -> Option<Channel<DropUpdate>> {
        self.drop_updates
            .lock()
            .ok()
            .and_then(|channel| channel.clone())
    }
}

/// Drop progress for the main window. Carries file names and counts, never paths.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum DropUpdate {
    Enter,
    Leave,
    /// Dropped outside Convert: nothing was inspected and the selection is unchanged.
    Ignored,
    /// Files Convertit was started with, or started again with, are waiting. The page
    /// shows an input tool, then asks for them with [`open_launch_files`].
    FilesWaiting,
    /// `opened`: the files came from a launch, not a drop.
    Checking {
        count: usize,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        opened: bool,
    },
    Accepted {
        names: Vec<String>,
        skipped: Option<String>,
        /// The committed selection; inspection is asked for this one only.
        generation: u64,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        opened: bool,
    },
    Rejected {
        message: String,
    },
}

/// The file dialog's result. Errors are returned as rejections.
#[derive(serde::Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum PickOutcome {
    Chosen {
        names: Vec<String>,
        skipped: Option<String>,
        /// The committed selection; inspection is asked for this one only.
        generation: u64,
    },
    Cancelled,
    /// The workspace changed while the dialog was open, so its result was discarded.
    Stale,
}

/// How a classified picker choice or drop ended.
enum Settled {
    Committed {
        names: Vec<String>,
        skipped: Option<String>,
        generation: u64,
    },
    Rejected(String),
    Stale,
}

/// Commits a classified selection under `token`, the same way for the dialog and drops.
/// Empty, unsupported or oversized offers keep the current selection; stale ones change nothing.
fn settle(
    selection: &InputSelection,
    token: u64,
    classified: Result<inputs::Accepted, &'static str>,
    verb: &str,
) -> Settled {
    if !selection.is_current(token) {
        return Settled::Stale;
    }
    let accepted = match classified {
        Ok(accepted) => accepted,
        Err(message) => return Settled::Rejected(message.to_string()),
    };
    let skipped = accepted.skipped.summary();
    if accepted.paths.is_empty() {
        return Settled::Rejected(skipped.map_or_else(
            || format!("No files were {verb}."),
            |summary| format!("No supported files were {verb}. {summary}."),
        ));
    }
    let names = inputs::display_names(&accepted.paths);
    match selection.commit(token, accepted.paths) {
        Ok(Some(generation)) => Settled::Committed {
            names,
            skipped,
            generation,
        },
        Ok(None) => Settled::Stale,
        Err(message) => Settled::Rejected(message.to_string()),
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

/// Opens the native file dialog, then applies the same bound and local-path policy as drops.
/// Cancelled, rejected and stale results keep the previous selection.
#[tauri::command]
async fn choose_input_files(
    window: tauri::WebviewWindow,
    selection: tauri::State<'_, InputSelection>,
) -> Result<PickOutcome, String> {
    if window.label() != MAIN_WINDOW {
        return Err("File selection is only available in the main window.".into());
    }
    let _busy = selection.try_busy().ok_or_else(|| BUSY.to_string())?;
    let token = selection
        .begin()?
        .ok_or_else(|| "Choose files from the Convert workspace.".to_string())?;

    // The dialog and the metadata checks are blocking: neither runs on the main thread.
    const SUPPORTED_FILES: &str =
        "Supported files (MP4, MOV, MKV, WebM, M4A, WAV, JPEG, PNG, WebP, HEIC, AVIF, PDF)";
    let parent = window.clone();
    let classified = tauri::async_runtime::spawn_blocking(move || {
        let picked = parent
            .dialog()
            .file()
            .set_parent(&parent)
            .set_title("Choose media files, images or PDFs")
            .add_filter(SUPPORTED_FILES, &inputs::CONVERT_EXTENSIONS)
            .add_filter(
                "Media (MP4, MOV, MKV, WebM, M4A, WAV)",
                &inputs::MEDIA_EXTENSIONS,
            )
            .add_filter(
                "Images (JPEG, PNG, WebP, HEIC, AVIF)",
                &inputs::IMAGE_EXTENSIONS,
            )
            .add_filter("PDF documents (PDF)", &inputs::PDF_EXTENSIONS)
            .blocking_pick_files()
            .filter(|files| !files.is_empty())?;
        if let Err(message) = inputs::check_offered_count(picked.len()) {
            return Some(Err(message));
        }
        let mut offered = Vec::with_capacity(picked.len());
        let mut not_files = 0;
        for file in picked {
            match file.into_path() {
                Ok(path) => offered.push(path),
                Err(_) => not_files += 1,
            }
        }
        Some(inputs::classify(&offered).map(|mut accepted| {
            accepted.skipped.not_local += not_files;
            accepted
        }))
    })
    .await
    .map_err(|_| "The file dialog could not be opened.".to_string())?;

    let Some(classified) = classified else {
        return Ok(if selection.is_current(token) {
            PickOutcome::Cancelled
        } else {
            PickOutcome::Stale
        });
    };
    match settle(&selection, token, classified, "chosen") {
        Settled::Committed {
            names,
            skipped,
            generation,
        } => Ok(PickOutcome::Chosen {
            names,
            skipped,
            generation,
        }),
        Settled::Stale => Ok(PickOutcome::Stale),
        Settled::Rejected(message) => Err(message),
    }
}

/// Inspection progress for the chosen files. Carries indexes and details, never paths.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum InspectUpdate {
    Started {
        count: usize,
        /// Which selection these results describe; Start sends it back.
        generation: u64,
    },
    /// One file: `summary` for media, `image` for an image, `pdf` for a PDF, or `error`.
    File {
        index: usize,
        summary: Option<media_inspect::MediaSummary>,
        image: Option<image_convert::ImageSummary>,
        pdf: Option<pdf_info::PdfInfo>,
        error: Option<String>,
    },
    Done,
    /// The selection changed, so the rest of this run was skipped.
    Superseded,
}

/// Inspects selection `generation` one file at a time, off the event loop: media with
/// FFprobe, images by reading their headers, and PDFs' page counts with qpdf.
/// Results go to `channel` as they arrive. A newer selection stops the run, or prevents it
/// when it was committed before the run began.
#[tauri::command]
async fn inspect_inputs(
    window: tauri::WebviewWindow,
    generation: u64,
    channel: Channel<InspectUpdate>,
) -> Result<(), String> {
    if window.label() != MAIN_WINDOW {
        return Err("Inspection is only available in the main window.".into());
    }
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let selection = app.state::<InputSelection>();
        let Some(paths) = selection.paths_of(generation)? else {
            let _ = channel.send(InspectUpdate::Superseded);
            return Ok(());
        };
        let _ = channel.send(InspectUpdate::Started {
            count: paths.len(),
            generation,
        });
        // Each engine is looked up at most once per run, so a missing or damaged one is not
        // verified again for every file. The next selection tries again.
        let media = std::cell::OnceCell::new();
        let pdf = std::cell::OnceCell::new();
        for (index, path) in paths.iter().enumerate() {
            if selection.generation() != Some(generation) {
                let _ = channel.send(InspectUpdate::Superseded);
                return Ok(());
            }
            let update = inspect_one(
                index,
                path,
                &|| once(&media, || app.state::<media_inspect::EngineCache>().get()),
                &|| once(&pdf, || app.state::<pdf_engine::PdfEngineCache>().get()),
            );
            let _ = channel.send(update);
        }
        let _ = channel.send(InspectUpdate::Done);
        Ok(())
    })
    .await
    .map_err(|_| "The files could not be inspected.".to_string())?
    .map_err(str::to_string)
}

/// The result `cell` holds, or `get`'s result stored in it: a failure is kept too.
fn once<T: Clone>(
    cell: &std::cell::OnceCell<Result<T, String>>,
    get: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    cell.get_or_init(get).clone()
}

/// Inspects one chosen file. Each engine is fetched only for a file that needs it, so
/// images and PDFs are read even where FFmpeg is missing, as in an installer without it.
fn inspect_one(
    index: usize,
    path: &std::path::Path,
    media_engine: &dyn Fn() -> Result<engine_locator::Engine, String>,
    pdf_engine: &dyn Fn() -> Result<pdf_engine::PdfEngine, String>,
) -> InspectUpdate {
    let failed = |error: String| InspectUpdate::File {
        index,
        summary: None,
        image: None,
        pdf: None,
        error: Some(error),
    };
    if inputs::has_image_extension(path) {
        match image_convert::inspect(path) {
            Ok(image) => InspectUpdate::File {
                index,
                summary: None,
                image: Some(image),
                pdf: None,
                error: None,
            },
            Err(error) => failed(error.to_string()),
        }
    } else if inputs::has_pdf_extension(path) {
        match pdf_engine()
            .and_then(|qpdf| pdf_info::page_count(&qpdf, path).map_err(|e| e.to_string()))
        {
            Ok(pdf) => InspectUpdate::File {
                index,
                summary: None,
                image: None,
                pdf: Some(pdf),
                error: None,
            },
            Err(error) => failed(error),
        }
    } else {
        // A missing FFmpeg fails only the media files.
        match media_engine().and_then(|engine| media_inspect::inspect_file(&engine, path)) {
            Ok(info) => InspectUpdate::File {
                index,
                summary: Some((&info).into()),
                image: None,
                pdf: None,
                error: None,
            },
            Err(error) => failed(error),
        }
    }
}

/// A file's size in bytes before and after a job.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
struct Sizes {
    before: u64,
    after: u64,
}

/// How a conversion ended, as the page sees it: the output's file name, never its path.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum ConvertEnd {
    /// `larger`: the converted file takes more space than the original. `sizes`: the
    /// original's and the output's sizes in bytes, when a batch could read both.
    Finished {
        name: String,
        larger: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        sizes: Option<Sizes>,
        /// Something the user would not expect, such as "Keep original" converting.
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// The file was left as it is, and nothing was made; `message` says why.
    Skipped {
        message: String,
        cleaned: bool,
    },
    Cancelled {
        cleaned: bool,
    },
    Failed {
        message: String,
        cleaned: bool,
    },
}

impl From<&convert_job::JobEnd> for ConvertEnd {
    fn from(end: &convert_job::JobEnd) -> Self {
        match end {
            convert_job::JobEnd::Finished {
                output,
                larger,
                note,
            } => Self::Finished {
                larger: *larger,
                sizes: None,
                note: note.clone(),
                name: output
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            },
            convert_job::JobEnd::Cancelled { cleaned } => Self::Cancelled { cleaned: *cleaned },
            convert_job::JobEnd::Failed { message, cleaned } => Self::Failed {
                message: message.clone(),
                cleaned: *cleaned,
            },
            convert_job::JobEnd::Skipped { message, cleaned } => Self::Skipped {
                message: message.clone(),
                cleaned: *cleaned,
            },
        }
    }
}

/// Everything the page hears about one conversion: progress, then exactly one ending.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(untagged)]
enum ConvertEvent {
    Update(convert_job::JobUpdate),
    End(ConvertEnd),
}

/// Merges the files at `order` of selection `generation`, in that order, into one file
/// next to the first, without re-encoding (#30). Returns the job's ID, which Cancel names.
/// Synchronous on purpose: the job is claimed before this returns, so a Cancel sent right
/// after Start always finds it. The work runs on its own thread and reports over `channel`,
/// ending with exactly one [`ConvertEnd`]. The job checks that the files can be merged before it writes
/// anything, and its ending says why it could not. For PDFs, `pages` may give the pages to
/// take from each file in `order`, as typed (blank: every page); the job checks them.
///
/// With `size_limit`, the files are photos and become the pages of one PDF of at most that
/// many bytes (#259): one photo is enough, and they are encoded again to fit. `pages` then
/// holds, for each photo, its turns and the areas marked to keep sharp (#261), written as
/// `photo_pdf::PageMarks` are.
// Each part of a merge is passed separately.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
fn start_merge(
    window: tauri::WebviewWindow,
    generation: u64,
    order: Vec<usize>,
    pages: Option<Vec<String>>,
    size_limit: Option<u64>,
    channel: Channel<ConvertEvent>,
    selection: tauri::State<'_, InputSelection>,
    jobs: tauri::State<'_, convert_job::ActiveJob>,
) -> Result<u64, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Merging is only available in the main window.".into());
    }
    // Refused here, nothing is claimed, recorded or run.
    let (mut sources, pages, preset) =
        merge_plan(&selection, generation, &order, pages, size_limit)?;
    let source = sources.remove(0);
    let slot = jobs.begin(1)?;
    spawn_job(
        window,
        slot,
        Plan::New {
            source,
            also: sources,
            pages,
            preset,
            track: None,
        },
        channel,
    )
}

/// A small picture of a page, as a `data:` URL, and its size in pixels.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct PagePreview {
    url: String,
    width: u32,
    height: u32,
}

/// A small picture of chosen photo `index` of selection `generation` as its page will show
/// it after `turns` quarter turns clockwise, for marking areas to keep sharp (#261). The
/// photo is only read. Only the latest preview asked for is made, one at a time: an older
/// one still waiting is refused. `request` numbers the page's requests, each higher than
/// the last.
#[tauri::command]
async fn photo_preview(
    window: tauri::WebviewWindow,
    generation: u64,
    index: usize,
    turns: u8,
    request: u64,
) -> Result<PagePreview, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Merging is only available in the main window.".into());
    }
    let app = window.app_handle().clone();
    // One photo is read at a time, and only for the latest preview asked for: `request`,
    // the page's own count, says which that is, in whatever order requests get here.
    app.state::<photo_pdf::PreviewGate>().ask(request);
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<photo_pdf::PreviewGate>().latest(request, || {
            let source = app.state::<InputSelection>().source(index, generation)?;
            let shown = photo_pdf::preview(&source, turns, &AtomicBool::new(false), &|| {
                app.state::<heif_engine::HeifEngineCache>().get()
            })?;
            Ok(PagePreview {
                url: format!("data:image/jpeg;base64,{}", tag_tool::base64(&shown.jpeg)),
                width: shown.width,
                height: shown.height,
            })
        })
    })
    .await
    .map_err(|_| "The photo could not be shown.".to_string())?
}

/// Starts a subtitle job on chosen file `item` of selection `generation`: a track saved as
/// text, or subtitles burned into a converted video, from one of its tracks or from the
/// subtitle file the page names as `subtitle_file`. Returns the job's ID, like [`start_merge`].
#[tauri::command]
#[allow(clippy::too_many_arguments)]
fn start_subtitles(
    window: tauri::WebviewWindow,
    generation: u64,
    item: usize,
    preset: job_store::JobPreset,
    subtitle_file: Option<u64>,
    channel: Channel<ConvertEvent>,
    selection: tauri::State<'_, InputSelection>,
    subtitles: tauri::State<'_, subtitle_session::SubtitleState>,
    jobs: tauri::State<'_, convert_job::ActiveJob>,
) -> Result<u64, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Subtitles are only available in the main window.".into());
    }
    let also = subtitles.files_for(&preset, subtitle_file)?;
    let source = selection.source(item, generation).map_err(String::from)?;
    let slot = jobs.begin(1)?;
    spawn_job(
        window,
        slot,
        Plan::New {
            source,
            also,
            pages: Vec::new(),
            preset,
            track: None,
        },
        channel,
    )
}

/// The page selections for a merge of `sources`: one per file, or none for every page of
/// every file. Only PDFs take them.
fn merge_pages(sources: &[PathBuf], pages: Option<Vec<String>>) -> Result<Vec<String>, String> {
    let Some(pages) = pages.filter(|pages| pages.iter().any(|text| !text.trim().is_empty())) else {
        return Ok(Vec::new());
    };
    if pages.len() != sources.len() {
        return Err("The page list does not match the files to merge.".into());
    }
    if !sources
        .first()
        .is_some_and(|source| inputs::has_pdf_extension(source))
    {
        return Err("Pages can only be chosen when merging PDFs.".into());
    }
    if pages
        .iter()
        .any(|text| text.len() > pdf_pages::MAX_SELECTION_LEN)
    {
        return Err(pdf_pages::SelectionError::TooLong.to_string());
    }
    Ok(pages)
}

/// The files to merge, in order. A file may appear more than once; fewer than two files
/// or more than [`media_join::MAX_JOIN_FILES`] are refused.
fn merge_sources(
    selection: &InputSelection,
    generation: u64,
    order: &[usize],
) -> Result<Vec<PathBuf>, String> {
    if order.len() < 2 {
        return Err(media_join::JoinError::TooFew.to_string());
    }
    if order.len() > media_join::MAX_JOIN_FILES {
        return Err(media_join::JoinError::TooMany.to_string());
    }
    order
        .iter()
        .map(|&index| selection.source(index, generation).map_err(String::from))
        .collect()
}

/// What a merge of the files at `order` joins, the pages it takes and how: photos into one
/// PDF of at most `size_limit` bytes, or else files of one kind joined as they are.
fn merge_plan(
    selection: &InputSelection,
    generation: u64,
    order: &[usize],
    pages: Option<Vec<String>>,
    size_limit: Option<u64>,
) -> Result<(Vec<PathBuf>, Vec<String>, job_store::JobPreset), String> {
    match size_limit {
        Some(photos_pdf) => {
            photo_pdf::check_limit(photos_pdf)?;
            let sources = photo_sources(selection, generation, order)?;
            // For photos, `pages` holds each one's turns and marked areas.
            let marks = photo_pdf::check_marks(pages, sources.len())?;
            let preset = job_store::PhotosPdfPreset { photos_pdf };
            Ok((sources, marks, job_store::JobPreset::PhotosPdf(preset)))
        }
        None => {
            let sources = merge_sources(selection, generation, order)?;
            let pages = merge_pages(&sources, pages)?;
            let merge = job_store::JobPreset::Merge(job_store::MergePreset::Merge);
            Ok((sources, pages, merge))
        }
    }
}

/// The photos to make into one PDF, in order. A photo may appear more than once; none, or
/// more than [`media_join::MAX_JOIN_FILES`], are refused.
fn photo_sources(
    selection: &InputSelection,
    generation: u64,
    order: &[usize],
) -> Result<Vec<PathBuf>, String> {
    if order.is_empty() {
        return Err("Choose at least one photo.".into());
    }
    if order.len() > media_join::MAX_JOIN_FILES {
        return Err(format!(
            "Up to {} photos can go into one PDF.",
            media_join::MAX_JOIN_FILES
        ));
    }
    order
        .iter()
        .map(|&index| selection.source(index, generation).map_err(String::from))
        .collect()
}

/// Converts recorded job `record` again, if it failed, was cancelled or was interrupted and
/// its source is unchanged. Returns the job's ID, which Cancel names, like
/// [`start_merge`].
#[tauri::command]
fn retry_conversion(
    window: tauri::WebviewWindow,
    record: String,
    channel: Channel<ConvertEvent>,
    jobs: tauri::State<'_, convert_job::ActiveJob>,
) -> Result<u64, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Conversion is only available in the main window.".into());
    }
    let slot = jobs.begin(1)?;
    spawn_job(window, slot, Plan::Retry(record), channel)
}

/// What a conversion runs: a new job for a chosen file, or a recorded one again. A merge
/// joins `also` after `source`; other jobs leave it empty.
enum Plan {
    New {
        source: PathBuf,
        also: Vec<PathBuf>,
        /// The pages of each PDF a merge takes, `source` first; empty for every page.
        pages: Vec<String>,
        preset: job_store::JobPreset,
        track: Option<u32>,
    },
    Retry(String),
}

/// Runs `plan` on its own thread in the claimed `slot`, reporting over `channel`.
fn spawn_job(
    window: tauri::WebviewWindow,
    slot: convert_job::JobSlot,
    plan: Plan,
    channel: Channel<ConvertEvent>,
) -> Result<u64, String> {
    spawn_job_with_password(window, slot, plan, None, channel)
}

/// [`spawn_job`] for a job that needs `password`, which is kept only in memory for the run
/// and never recorded with the job.
fn spawn_job_with_password(
    window: tauri::WebviewWindow,
    slot: convert_job::JobSlot,
    plan: Plan,
    password: Option<pdf_password::Password>,
    channel: Channel<ConvertEvent>,
) -> Result<u64, String> {
    let id = slot.id;
    // A PDF made from photos says what the photos take and what it takes.
    let photos: Option<Vec<PathBuf>> = match &plan {
        Plan::New {
            source,
            also,
            preset: job_store::JobPreset::PhotosPdf(_),
            ..
        } => Some(std::iter::once(source).chain(also).cloned().collect()),
        _ => None,
    };
    std::thread::Builder::new()
        .name("convertit-convert".into())
        .spawn(move || {
            let app = window.app_handle().clone();
            let end = convert_one(
                &app,
                plan,
                password.as_ref(),
                &slot.cancel[0],
                &mut |update| {
                    let _ = channel.send(ConvertEvent::Update(update));
                },
            );
            if let convert_job::JobEnd::Finished { output, .. } = &end
                && let Ok(mut last) = app.state::<LastOutput>().0.lock()
            {
                *last = Some((id, output.clone()));
            }
            // Released before the ending is sent, so the page can start the next job at once.
            let close = slot.release();
            let mut ending = ConvertEnd::from(&end);
            if let (
                Some(photos),
                ConvertEnd::Finished { sizes, .. },
                convert_job::JobEnd::Finished { output, .. },
            ) = (&photos, &mut ending, &end)
            {
                *sizes = joined_sizes(photos, output);
            }
            let _ = channel.send(ConvertEvent::End(ending));
            if close {
                let _ = window.close();
            }
        })
        .map(|_| id)
        .map_err(|_| "The conversion could not be started.".to_string())
}

/// Runs `plan` until it ends or `cancel` is set, recording it in the job history, and
/// returns how it ended. `report` hears its progress. A conversion cancelled before it
/// starts ends at once and is not recorded. `password`, for a job that needs one, is not
/// recorded.
fn convert_one(
    app: &tauri::AppHandle,
    plan: Plan,
    password: Option<&pdf_password::Password>,
    cancel: &AtomicBool,
    report: &mut dyn FnMut(convert_job::JobUpdate),
) -> convert_job::JobEnd {
    if cancel.load(Ordering::SeqCst) {
        return convert_job::JobEnd::Cancelled { cleaned: true };
    }
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let history = app.state::<job_history::JobHistory>();
        let (record, source, also, pages, preset, track) = record_start(&history, plan)?;
        let end = run_preset(
            preset,
            &source,
            &also,
            &pages,
            track,
            password,
            cancel,
            &mut |reserved| {
                let partial = job_store::Partial::reserved(reserved);
                history.with(|store| store.record_partial(&record, partial))
            },
            report,
            &|| app.state::<media_inspect::EngineCache>().get(),
            &|| app.state::<pdf_engine::PdfEngineCache>().get(),
            &|| app.state::<heif_engine::HeifEngineCache>().get(),
            &*history,
        );
        // If this cannot be saved, the next launch marks the job interrupted and removes
        // any output it left.
        let (state, details) = job_history::ending(&end);
        let _ = history.with(|store| store.transition(&record, state, details));
        Ok(end)
    }));
    match run {
        Ok(Ok(end)) => end,
        Ok(Err(message)) => convert_job::JobEnd::Failed {
            message,
            cleaned: true,
        },
        Err(_) => convert_job::JobEnd::Failed {
            message: "The conversion stopped unexpectedly.".into(),
            cleaned: false,
        },
    }
}

/// Converts `source` with `preset`: audio with the media engine, which `engine` finds,
/// and images without it, but for HEIC and AVIF, which the helper `heif_engine` finds
/// reads. `track` applies to audio only; images report no progress. A
/// merge joins `also` after `source`: PDFs, by the first file's type, with the PDF engine,
/// which `pdf_engine` finds, taking `pages` from each (none: every page), and media with
/// the media engine.
// Each part of a job is passed separately.
#[allow(clippy::too_many_arguments)]
fn run_preset(
    preset: job_store::JobPreset,
    source: &std::path::Path,
    also: &[PathBuf],
    pages: &[String],
    track: Option<u32>,
    password: Option<&pdf_password::Password>,
    cancel: &AtomicBool,
    reserved: &mut dyn FnMut(&output_file::ReservedOutput) -> Result<(), String>,
    report: &mut dyn FnMut(convert_job::JobUpdate),
    engine: &dyn Fn() -> Result<engine_locator::Engine, String>,
    pdf_engine: &dyn Fn() -> Result<pdf_engine::PdfEngine, String>,
    heif_engine: &dyn Fn() -> Result<heif_engine::HeifEngine, String>,
    ledger: &dyn job_history::Ledger,
) -> convert_job::JobEnd {
    match preset {
        job_store::JobPreset::Media(preset) => match engine() {
            Ok(engine) => {
                convert_job::run_job(&engine, source, preset, track, cancel, reserved, report)
            }
            Err(message) => convert_job::JobEnd::Failed {
                message,
                cleaned: true,
            },
        },
        job_store::JobPreset::Image(preset) => {
            image_convert::run_image_job(source, preset, cancel, reserved, heif_engine)
        }
        job_store::JobPreset::Video(preset) => match engine() {
            Ok(engine) => video_job::run_video(&engine, source, preset, cancel, reserved, report),
            Err(message) => convert_job::JobEnd::Failed {
                message,
                cleaned: true,
            },
        },
        job_store::JobPreset::ExtractSubtitles(preset) => match engine() {
            Ok(engine) => subtitle_job::run_extract(
                &engine,
                source,
                preset.extract_subtitles,
                cancel,
                reserved,
                report,
            ),
            Err(message) => convert_job::JobEnd::Failed {
                message,
                cleaned: true,
            },
        },
        job_store::JobPreset::Burn(preset) => match engine() {
            Ok(engine) => {
                let burn = match preset.burn {
                    job_store::BurnChoice::Track(index) => video_job::Burn {
                        source: subtitle_burn::BurnSource::Track(index),
                        file: None,
                        code_page: 0,
                        ledger,
                    },
                    job_store::BurnChoice::File(file) => video_job::Burn {
                        source: subtitle_burn::BurnSource::File,
                        file: also.first().map(PathBuf::as_path),
                        code_page: file.code_page,
                        ledger,
                    },
                };
                video_job::run_burn(
                    &engine,
                    source,
                    preset.video_preset(),
                    burn,
                    cancel,
                    reserved,
                    report,
                )
            }
            Err(message) => convert_job::JobEnd::Failed {
                message,
                cleaned: true,
            },
        },
        job_store::JobPreset::Metadata(preset) => {
            image_metadata::job::run(source, preset.metadata, cancel, reserved)
        }
        job_store::JobPreset::Cut(preset) => match engine() {
            Ok(engine) => convert_job::run_cut(
                &engine,
                source,
                preset.part,
                preset.cut,
                track,
                cancel,
                reserved,
                report,
            ),
            Err(message) => convert_job::JobEnd::Failed {
                message,
                cleaned: true,
            },
        },
        job_store::JobPreset::Optimize(job_store::OptimizePreset::PdfOptimize) => {
            match pdf_engine() {
                Ok(qpdf) => pdf_optimize::run(&qpdf, source, cancel, reserved, report),
                Err(message) => convert_job::JobEnd::Failed {
                    message,
                    cleaned: true,
                },
            }
        }
        job_store::JobPreset::PdfPages(preset) => match pdf_engine() {
            Ok(qpdf) => pdf_split::run(&qpdf, source, preset.pdf_pages, cancel, reserved, report),
            Err(message) => convert_job::JobEnd::Failed {
                message,
                cleaned: true,
            },
        },
        job_store::JobPreset::PdfProtect(preset) => match pdf_engine() {
            Ok(qpdf) => pdf_password::run(
                &qpdf,
                source,
                preset.pdf_protect,
                password,
                cancel,
                reserved,
                report,
            ),
            Err(message) => convert_job::JobEnd::Failed {
                message,
                cleaned: true,
            },
        },
        job_store::JobPreset::PdfUnlock(_) => match pdf_engine() {
            Ok(qpdf) => {
                pdf_password::unlock::run(&qpdf, source, password, cancel, reserved, report)
            }
            Err(message) => convert_job::JobEnd::Failed {
                message,
                cleaned: true,
            },
        },
        job_store::JobPreset::PdfEdit(preset) => match pdf_engine() {
            Ok(qpdf) => {
                let typed = pages.first().map_or("", String::as_str);
                pdf_edit::run(
                    &qpdf,
                    source,
                    preset.pdf_edit,
                    typed,
                    cancel,
                    reserved,
                    report,
                )
            }
            Err(message) => convert_job::JobEnd::Failed {
                message,
                cleaned: true,
            },
        },
        job_store::JobPreset::PhotosPdf(preset) => {
            let sources: Vec<PathBuf> = std::iter::once(source.to_path_buf())
                .chain(also.iter().cloned())
                .collect();
            photo_pdf::run(
                &sources,
                pages,
                preset.photos_pdf,
                cancel,
                reserved,
                report,
                heif_engine,
            )
        }
        job_store::JobPreset::Merge(_) if inputs::has_pdf_extension(source) => {
            let sources: Vec<PathBuf> = std::iter::once(source.to_path_buf())
                .chain(also.iter().cloned())
                .collect();
            match pdf_engine() {
                Ok(qpdf) => pdf_merge::run(&qpdf, &sources, pages, cancel, reserved, report),
                Err(message) => convert_job::JobEnd::Failed {
                    message,
                    cleaned: true,
                },
            }
        }
        job_store::JobPreset::Merge(_) => match engine() {
            Ok(engine) => {
                let sources: Vec<PathBuf> = std::iter::once(source.to_path_buf())
                    .chain(also.iter().cloned())
                    .collect();
                convert_job::run_join(&engine, &sources, cancel, reserved, report)
            }
            Err(message) => convert_job::JobEnd::Failed {
                message,
                cleaned: true,
            },
        },
    }
}

/// One file of a batch: its place in the selection, and the audio track to use when the
/// file has several.
#[derive(Debug, Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct BatchItem {
    index: usize,
    track: Option<u32>,
}

/// Everything the page hears about a batch: each item's progress and its one ending, named
/// by the item's place in the request, then one summary once every item has ended.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum BatchEvent {
    Item {
        item: usize,
        event: ConvertEvent,
    },
    Done {
        succeeded: usize,
        failed: usize,
        cancelled: usize,
        skipped: usize,
    },
}

/// The size of the file at `path` in bytes, if it can be read.
fn size_of(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|metadata| metadata.len())
}

/// What `sources` take together and what `output`, made from them, takes; `None` if any
/// cannot be read. A source named twice is counted twice, as it is used twice.
fn joined_sizes(sources: &[PathBuf], output: &Path) -> Option<Sizes> {
    let before = sources
        .iter()
        .try_fold(0u64, |total, source| total.checked_add(size_of(source)?))?;
    Some(Sizes {
        before,
        after: size_of(output)?,
    })
}

/// The files the latest batch converted, by item. Its "Show in folder" opens only these.
#[derive(Default)]
struct BatchOutputs(Mutex<(u64, Vec<Option<PathBuf>>)>);

/// How many conversions may run at once on this computer: the default and the most.
#[tauri::command]
fn conversion_limits() -> batch::AtOnce {
    batch::AtOnce::here()
}

/// Converts `items` of selection `generation` with `preset`, at most `at_once` at a time
/// (kept within [`conversion_limits`]). Items start in the order given; one that fails
/// leaves the rest running.
///
/// Returns the batch's job ID: Cancel names it to stop the whole batch, and
/// [`cancel_batch_item`] to stop one item. Synchronous for the same reason as
/// [`start_merge`].
#[tauri::command]
// Tauri passes each command argument separately.
#[allow(clippy::too_many_arguments)]
fn start_batch(
    window: tauri::WebviewWindow,
    generation: u64,
    items: Vec<BatchItem>,
    preset: job_store::JobPreset,
    at_once: usize,
    channel: Channel<BatchEvent>,
    selection: tauri::State<'_, InputSelection>,
    jobs: tauri::State<'_, convert_job::ActiveJob>,
    outputs: tauri::State<'_, BatchOutputs>,
) -> Result<u64, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Conversion is only available in the main window.".into());
    }
    let sources = batch_sources(&selection, generation, &items, preset)?;
    let plans = sources
        .into_iter()
        .zip(&items)
        .map(|(source, item)| (source, preset, item.track))
        .collect();
    run_batch(window, plans, at_once, channel, &jobs, &outputs)
}

/// Runs `plans`, each a source, what to make of it and the audio track, as one batch: at
/// most `at_once` at a time, each reported by its place in `plans`, then one summary.
fn run_batch(
    window: tauri::WebviewWindow,
    plans: Vec<(PathBuf, job_store::JobPreset, Option<u32>)>,
    at_once: usize,
    channel: Channel<BatchEvent>,
    jobs: &convert_job::ActiveJob,
    outputs: &BatchOutputs,
) -> Result<u64, String> {
    let slot = jobs.begin(plans.len())?;
    let id = slot.id;
    if let Ok(mut latest) = outputs.0.lock() {
        *latest = (id, vec![None; plans.len()]);
    }
    let limit = batch::AtOnce::here().clamp(at_once);
    std::thread::Builder::new()
        .name("convertit-batch".into())
        .spawn(move || {
            let app = window.app_handle().clone();
            let tally = [(); 4].map(|_| std::sync::atomic::AtomicUsize::new(0));
            batch::run_all(plans.len(), limit, |item| {
                let send = |event| {
                    let _ = channel.send(BatchEvent::Item { item, event });
                };
                let (source, preset, track) = plans[item].clone();
                let plan = Plan::New {
                    source: source.clone(),
                    also: Vec::new(),
                    pages: Vec::new(),
                    preset,
                    track,
                };
                let end = convert_one(&app, plan, None, &slot.cancel[item], &mut |update| {
                    send(ConvertEvent::Update(update));
                });
                let counted = match &end {
                    convert_job::JobEnd::Finished { output, .. } => {
                        if let Ok(mut latest) = app.state::<BatchOutputs>().0.lock()
                            && latest.0 == id
                        {
                            latest.1[item] = Some(output.clone());
                        }
                        0
                    }
                    convert_job::JobEnd::Failed { .. } => 1,
                    convert_job::JobEnd::Cancelled { .. } => 2,
                    convert_job::JobEnd::Skipped { .. } => 3,
                };
                tally[counted].fetch_add(1, Ordering::SeqCst);
                let mut ending = ConvertEnd::from(&end);
                if let (
                    ConvertEnd::Finished { sizes, .. },
                    convert_job::JobEnd::Finished { output, .. },
                ) = (&mut ending, &end)
                {
                    *sizes = size_of(&source)
                        .zip(size_of(output))
                        .map(|(before, after)| Sizes { before, after });
                }
                send(ConvertEvent::End(ending));
            });
            let [succeeded, failed, cancelled, skipped] = tally.map(|count| count.into_inner());
            let close = slot.release();
            let _ = channel.send(BatchEvent::Done {
                succeeded,
                failed,
                cancelled,
                skipped,
            });
            if close {
                let _ = window.close();
            }
        })
        .map(|_| id)
        .map_err(|_| "The conversion could not be started.".to_string())
}

/// Cuts `parts` out of the file at `index` of selection `generation`, each part a new file
/// next to it, at most `at_once` at a time, as a batch: progress, Cancel and Show in folder
/// work for each part as for the items of [`start_batch`]. A fast cut reports where it
/// really starts and ends. `track` picks the audio track an accurate cut re-encodes.
///
/// The parts are checked before anything is claimed: 1 to 20 of them, each ending after it
/// starts and lasting at least 0.1 seconds, none listed twice. Each job then checks its
/// part against the file's length.
#[tauri::command]
// Tauri passes each command argument separately.
#[allow(clippy::too_many_arguments)]
fn start_split(
    window: tauri::WebviewWindow,
    generation: u64,
    index: usize,
    parts: Vec<media_split::Part>,
    cut: media_split::CutMode,
    track: Option<u32>,
    at_once: usize,
    channel: Channel<BatchEvent>,
    selection: tauri::State<'_, InputSelection>,
    jobs: tauri::State<'_, convert_job::ActiveJob>,
    outputs: tauri::State<'_, BatchOutputs>,
) -> Result<u64, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Splitting is only available in the main window.".into());
    }
    let plans = split_plans(&selection, generation, index, &parts, cut, track)?;
    run_batch(window, plans, at_once, channel, &jobs, &outputs)
}

/// Copies each of `ranges` of the PDF at `index` of selection `generation` into a new PDF
/// next to it, at most `at_once` at a time, as a batch like [`start_split`]. The ranges are
/// checked before anything is claimed: 1 to [`pdf_split::MAX_RANGES`] of them, none
/// starting at page 0 or ending before it starts. Each job then checks its range against
/// the file's page count. Ranges may overlap.
#[tauri::command]
// Tauri passes each command argument separately.
#[allow(clippy::too_many_arguments)]
fn start_pdf_split(
    window: tauri::WebviewWindow,
    generation: u64,
    index: usize,
    ranges: Vec<pdf_split::PageRange>,
    at_once: usize,
    channel: Channel<BatchEvent>,
    selection: tauri::State<'_, InputSelection>,
    jobs: tauri::State<'_, convert_job::ActiveJob>,
    outputs: tauri::State<'_, BatchOutputs>,
) -> Result<u64, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Splitting is only available in the main window.".into());
    }
    let plans = pdf_split_plans(&selection, generation, index, &ranges)?;
    run_batch(window, plans, at_once, channel, &jobs, &outputs)
}

/// One plan for each range of the chosen PDF, in order.
fn pdf_split_plans(
    selection: &InputSelection,
    generation: u64,
    index: usize,
    ranges: &[pdf_split::PageRange],
) -> Result<Vec<(PathBuf, job_store::JobPreset, Option<u32>)>, String> {
    pdf_split::check_ranges(ranges).map_err(|error| error.to_string())?;
    let source = selection.source(index, generation)?;
    if !inputs::has_pdf_extension(&source) {
        return Err("Only a PDF can be split into pages.".into());
    }
    Ok(ranges
        .iter()
        .map(|&pdf_pages| {
            let preset = job_store::JobPreset::PdfPages(job_store::PdfPagesPreset { pdf_pages });
            (source.clone(), preset, None)
        })
        .collect())
}

/// One plan for each part of the chosen file, in order, after the checks that need no
/// probe: the file's length is checked by each job.
fn split_plans(
    selection: &InputSelection,
    generation: u64,
    index: usize,
    parts: &[media_split::Part],
    cut: media_split::CutMode,
    track: Option<u32>,
) -> Result<Vec<(PathBuf, job_store::JobPreset, Option<u32>)>, String> {
    media_split::check_parts(parts, Some(u64::MAX)).map_err(|error| error.to_string())?;
    if let media_split::CutMode::Accurate(preset) = cut
        && preset.copies()
    {
        return Err(media_split::SplitError::CopyNotAccurate.to_string());
    }
    let source = selection.source(index, generation)?;
    Ok(parts
        .iter()
        .map(|&part| {
            let preset = job_store::JobPreset::Cut(job_store::CutPreset { part, cut });
            (source.clone(), preset, track)
        })
        .collect())
}

/// The source of each item, in order. Refuses an empty or oversized batch, a file named
/// twice, items of a selection other than `generation`, and a merge, which joins several
/// files into one job.
fn batch_sources(
    selection: &InputSelection,
    generation: u64,
    items: &[BatchItem],
    preset: job_store::JobPreset,
) -> Result<Vec<PathBuf>, String> {
    if matches!(
        preset,
        job_store::JobPreset::Merge(_) | job_store::JobPreset::PhotosPdf(_)
    ) {
        return Err("Files are merged from the Merge page, not converted as a batch.".into());
    }
    if matches!(
        preset,
        job_store::JobPreset::Cut(_) | job_store::JobPreset::PdfPages(_)
    ) {
        return Err("Files are split from the Split page, not converted as a batch.".into());
    }
    if matches!(preset, job_store::JobPreset::PdfEdit(_)) {
        return Err("PDF pages are changed from the Pages page, not converted as a batch.".into());
    }
    if matches!(preset, job_store::JobPreset::PdfProtect(_)) {
        return Err("PDFs are protected one at a time, not converted as a batch.".into());
    }
    if matches!(preset, job_store::JobPreset::PdfUnlock(_)) {
        return Err("Passwords are removed one PDF at a time, not converted as a batch.".into());
    }
    if matches!(preset, job_store::JobPreset::ExtractSubtitles(_)) {
        return Err("Subtitles are saved one video at a time, not converted as a batch.".into());
    }
    if matches!(preset, job_store::JobPreset::Burn(_)) {
        return Err(
            "Subtitles are burned in one video at a time, not converted as a batch.".into(),
        );
    }
    if items.is_empty() {
        return Err("Choose at least one file to convert.".into());
    }
    if items.len() > inputs::MAX_OFFERED_ITEMS {
        return Err("A batch can hold at most 1,000 files.".into());
    }
    let mut seen = std::collections::HashSet::new();
    if !items.iter().all(|item| seen.insert(item.index)) {
        return Err("A file appears twice in this batch.".into());
    }
    let sources = items
        .iter()
        .map(|item| {
            selection
                .source(item.index, generation)
                .map_err(String::from)
        })
        .collect::<Result<Vec<_>, _>>()?;
    if matches!(preset, job_store::JobPreset::Metadata(_))
        && !sources
            .iter()
            .all(|source| inputs::has_metadata_extension(source))
    {
        return Err("Metadata can only be removed from JPEG, PNG and WebP images.".into());
    }
    let optimize = matches!(preset, job_store::JobPreset::Optimize(_));
    if optimize
        && !sources
            .iter()
            .all(|source| inputs::has_pdf_extension(source))
    {
        return Err("Only PDFs can be optimized.".into());
    }
    Ok(sources)
}

/// Asks item `item` of batch `job` to stop; `false` if it has already ended.
#[tauri::command]
fn cancel_batch_item(
    window: tauri::WebviewWindow,
    job: u64,
    item: usize,
    jobs: tauri::State<'_, convert_job::ActiveJob>,
) -> Result<bool, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Conversion is only available in the main window.".into());
    }
    Ok(jobs.cancel_item(job, item))
}

/// Opens File Explorer with the file item `item` of batch `job` converted to selected.
#[tauri::command]
fn show_batch_output(
    window: tauri::WebviewWindow,
    job: u64,
    item: usize,
    outputs: tauri::State<'_, BatchOutputs>,
) -> Result<(), String> {
    if window.label() != MAIN_WINDOW {
        return Err("Conversion is only available in the main window.".into());
    }
    let path = outputs
        .0
        .lock()
        .ok()
        .and_then(|latest| {
            (latest.0 == job)
                .then(|| latest.1.get(item).cloned().flatten())
                .flatten()
        })
        .ok_or("There is no converted file to show.")?;
    reveal_in_explorer(&path).map_err(|_| "File Explorer could not be opened.".to_string())
}

/// What [`record_start`] recorded: the job's ID, its source and the files a merge joins
/// after it with the pages it takes from each, and how to convert them.
type Started = (
    String,
    PathBuf,
    Vec<PathBuf>,
    Vec<String>,
    job_store::JobPreset,
    Option<u32>,
);

/// Records `plan` as a running job: a new one, or a recorded one queued again after its
/// sources were checked. Returns the job's ID and what to convert. Nothing runs unless this
/// worked.
fn record_start(history: &job_history::JobHistory, plan: Plan) -> Result<Started, String> {
    use job_store::JobState::Running;
    match plan {
        Plan::New {
            source,
            also,
            pages,
            preset,
            track,
        } => {
            let fingerprint = job_store::Fingerprint::of(&source).map_err(|_| {
                "The file could not be read. Check it and convert again.".to_string()
            })?;
            let joined =
                also.iter()
                    .map(|path| {
                        job_store::Fingerprint::of(path).map_err(|_| {
                            let name = path.file_name().unwrap_or_default().to_string_lossy();
                            let again = match preset {
                                job_store::JobPreset::Merge(_)
                                | job_store::JobPreset::PhotosPdf(_) => "merge again",
                                _ => "try again",
                            };
                            format!("\"{name}\" could not be read. Check it and {again}.")
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
            history.with(|store| {
                let id = match preset {
                    job_store::JobPreset::Merge(_) => {
                        store.queue_merge(fingerprint, joined, pages.clone())?
                    }
                    job_store::JobPreset::PhotosPdf(photos) => {
                        store.queue_photos(fingerprint, joined, pages.clone(), photos)?
                    }
                    job_store::JobPreset::PdfEdit(_) => {
                        store.queue_pages(fingerprint, pages.clone(), preset)?
                    }
                    job_store::JobPreset::Burn(burn) => {
                        store.queue_burn(fingerprint, joined.into_iter().next(), burn)?
                    }
                    _ => store.queue(fingerprint, preset, track)?,
                };
                store.transition(&id, Running, Default::default())?;
                Ok((id, source, also, pages, preset, track))
            })
        }
        Plan::Retry(id) => history.with(|store| {
            store.retry(&id)?;
            store.transition(&id, Running, Default::default())?;
            let job = store.get(&id).ok_or(job_store::JobError::UnknownJob)?;
            let also = job.also.iter().map(|joined| joined.path.clone()).collect();
            Ok((
                id.clone(),
                job.source.path.clone(),
                also,
                job.pages.clone(),
                job.preset,
                job.track,
            ))
        }),
    }
}

/// The job history, most recently changed first.
#[tauri::command]
async fn list_jobs(window: tauri::WebviewWindow) -> Result<job_history::HistoryView, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Conversion is only available in the main window.".into());
    }
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || app.state::<job_history::JobHistory>().view())
        .await
        .map_err(|_| "The job history could not be read.".to_string())?
}

/// Removes finished jobs from the history. Converted files and sources stay as they are.
#[tauri::command]
async fn clear_finished_jobs(window: tauri::WebviewWindow) -> Result<usize, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Conversion is only available in the main window.".into());
    }
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || app.state::<job_history::JobHistory>().clear())
        .await
        .map_err(|_| "The job history could not be cleared.".to_string())?
}

/// The file the last single job made, with that job's ID: the only path "Show in folder"
/// may open.
#[derive(Default)]
struct LastOutput(Mutex<Option<(u64, PathBuf)>>);

impl LastOutput {
    /// The file job `job` made, if it is still the last one.
    fn of(&self, job: u64) -> Option<PathBuf> {
        let last = self.0.lock().ok()?;
        last.as_ref()
            .filter(|(id, _)| *id == job)
            .map(|(_, path)| path.clone())
    }
}

/// Opens File Explorer with the file job `job` made selected, if no later job has made one.
#[tauri::command]
fn show_conversion_output(
    window: tauri::WebviewWindow,
    job: u64,
    last: tauri::State<'_, LastOutput>,
) -> Result<(), String> {
    if window.label() != MAIN_WINDOW {
        return Err("Conversion is only available in the main window.".into());
    }
    let path = last.of(job).ok_or("There is no converted file to show.")?;
    reveal_in_explorer(&path).map_err(|_| "File Explorer could not be opened.".to_string())
}

/// Starts File Explorer with `path` selected. Explorer reports odd exit codes even on
/// success, so only a failure to start counts.
#[cfg(windows)]
fn reveal_in_explorer(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    let windows =
        std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    let target = explorer_target(path).ok_or(std::io::ErrorKind::InvalidInput)?;
    let explorer = || {
        let mut command = std::process::Command::new(windows.join("explorer.exe"));
        command.raw_arg(format!("/select,\"{target}\""));
        command
    };
    // Explorer leaves the job that ends engines with Convertit, so closing Convertit never
    // closes the user's Explorer window. A job Convertit was started in may forbid leaving;
    // Explorer then starts as usual.
    explorer()
        .creation_flags(windows_sys::Win32::System::Threading::CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
        .or_else(|_| explorer().spawn())
        .map(drop)
}

/// The path as Explorer's `/select,` expects it: a plain drive path such as `C:\x\a.mp3`,
/// without the `\\?\` prefix. `None` for anything else, including a path with a quote,
/// which would end the quoted argument (Windows file names cannot contain one).
fn explorer_target(path: &std::path::Path) -> Option<String> {
    let path = path.to_str()?;
    let plain = path.strip_prefix(r"\\?\").unwrap_or(path);
    let bytes = plain.as_bytes();
    let drive =
        bytes.len() > 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\';
    // A quote would end Explorer's quoted argument early; a trailing backslash would escape
    // the closing quote.
    (drive && !plain.contains('"') && !plain.ends_with('\\')).then(|| plain.to_string())
}

#[cfg(not(windows))]
fn reveal_in_explorer(_path: &std::path::Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// Asks job `job`, as the command that started it numbered it, to stop; `false` if it is no
/// longer running.
#[tauri::command]
fn cancel_conversion(
    window: tauri::WebviewWindow,
    job: u64,
    jobs: tauri::State<'_, convert_job::ActiveJob>,
) -> Result<bool, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Conversion is only available in the main window.".into());
    }
    Ok(jobs.cancel(job))
}

/// The page reports whether Convert is showing. Drops are ignored anywhere else.
#[tauri::command]
fn set_input_workspace(
    window: tauri::WebviewWindow,
    convert: bool,
    selection: tauri::State<'_, InputSelection>,
) -> Result<(), String> {
    if window.label() != MAIN_WINDOW {
        return Err("Workspaces are only available in the main window.".into());
    }
    Ok(selection.set_convert_active(convert)?)
}

/// Registers where drop updates are sent. A later call (for example after a reload) replaces it.
#[tauri::command]
fn watch_input_drops(
    window: tauri::WebviewWindow,
    channel: Channel<DropUpdate>,
    selection: tauri::State<'_, InputSelection>,
    launched: tauri::State<'_, launch::LaunchFiles>,
) -> Result<(), String> {
    if window.label() != MAIN_WINDOW {
        return Err("Dropping files is only available in the main window.".into());
    }
    *selection
        .drop_updates
        .lock()
        .map_err(|_| "Dropping files could not be enabled.".to_string())? = Some(channel);
    // A page that was told about launched files and then reloaded before taking them is
    // told again.
    launched.retell();
    Ok(())
}

/// Native drops are handled here so dropped paths never pass through the webview.
///
/// The OS drop target is the whole main window, but drops are only accepted while Convert is
/// showing; elsewhere they are ignored and the page is told so. This handler runs on the event
/// loop, so it does no file-system work of its own: it checks the workspace and the item count,
/// then hands at most [`inputs::MAX_OFFERED_ITEMS`] paths to one blocking worker.
///
/// Residual limit: before this runs, Tauri 2.13 itself calls `is_file()` on every dropped path
/// and registers each one in its internal fs scope (recursively for anything not a file), on
/// the event loop. That work is neither bounded nor policy-checked by this app, so a slow or
/// network path can still stall the window there. The scope grants nothing on its own: the
/// app's capabilities include no fs plugin or asset-protocol permission.
fn on_window_event(window: &tauri::Window, event: &WindowEvent) {
    if let WindowEvent::CloseRequested { api, .. } = event
        && window.label() == MAIN_WINDOW
    {
        // Both are asked, so a conversion and a save of tagged copies running together
        // both stop.
        let converting = window.state::<convert_job::ActiveJob>().cancel_for_close();
        let tagging = window.state::<tag_tool::TagState>().stop_for_close();
        if converting || tagging {
            // Closing now would leave FFmpeg running and temporary files behind. Each is
            // stopped, and its worker closes the window once it has cleaned up.
            api.prevent_close();
            return;
        }
    }
    let WindowEvent::DragDrop(drag) = event else {
        return;
    };
    if window.label() != MAIN_WINDOW {
        return;
    }
    let selection = window.state::<InputSelection>();
    // With no page listening, nobody could see what a drop did, so it is ignored.
    let Some(channel) = selection.drop_channel() else {
        return;
    };
    // A reloading page re-registers its channel; a missed update is harmless.
    match drag {
        DragDropEvent::Enter { .. } if selection.convert_active() => {
            let _ = channel.send(DropUpdate::Enter);
        }
        DragDropEvent::Leave => {
            let _ = channel.send(DropUpdate::Leave);
        }
        DragDropEvent::Drop { paths, .. } => match admit_drop(&selection, paths.len()) {
            Err(update) => {
                let _ = channel.send(update);
            }
            Ok((busy, token)) => {
                check_offered(
                    window.app_handle(),
                    &channel,
                    busy,
                    token,
                    paths.clone(),
                    false,
                );
            }
        },
        _ => {}
    }
}

/// Decides on the event loop, without file-system access, whether a drop of `count` items is
/// checked. On success the caller owns the busy flag until the worker finishes.
fn admit_drop(selection: &InputSelection, count: usize) -> Result<(BusyGuard, u64), DropUpdate> {
    let rejected = |message: &str| DropUpdate::Rejected {
        message: message.to_string(),
    };
    if !selection.convert_active() {
        return Err(DropUpdate::Ignored);
    }
    if count == 0 {
        return Err(rejected("No files were dropped."));
    }
    inputs::check_offered_count(count).map_err(rejected)?;
    let busy = selection.try_busy().ok_or_else(|| rejected(BUSY))?;
    match selection.begin() {
        Ok(Some(token)) => Ok((busy, token)),
        Ok(None) => Err(DropUpdate::Ignored),
        Err(message) => Err(rejected(message)),
    }
}

/// Checks `offered` paths, dropped or `opened` from a launch, on one blocking worker that
/// owns `busy`, and sends the result. Tells the page first, so the result always follows.
fn check_offered(
    app: &tauri::AppHandle,
    channel: &Channel<DropUpdate>,
    busy: BusyGuard,
    token: u64,
    offered: Vec<PathBuf>,
    opened: bool,
) {
    let _ = channel.send(DropUpdate::Checking {
        count: offered.len(),
        opened,
    });
    let app = app.clone();
    let channel = channel.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _busy = busy;
        let selection = app.state::<InputSelection>();
        let classified = inputs::classify(&offered);
        let _ = channel.send(drop_result(&selection, token, classified, opened));
    });
}

/// A successful drop replaces the selection, like a new choice in the file dialog. Files
/// opened from a launch do the same.
fn drop_result(
    selection: &InputSelection,
    token: u64,
    classified: Result<inputs::Accepted, &'static str>,
    opened: bool,
) -> DropUpdate {
    let verb = if opened { "opened" } else { "dropped" };
    match settle(selection, token, classified, verb) {
        Settled::Committed {
            names,
            skipped,
            generation,
        } => DropUpdate::Accepted {
            names,
            skipped,
            generation,
            opened,
        },
        Settled::Rejected(message) => DropUpdate::Rejected { message },
        Settled::Stale => DropUpdate::Rejected {
            message: if opened {
                LEFT_CONVERT_OPENED
            } else {
                LEFT_CONVERT
            }
            .to_string(),
        },
    }
}

/// Tells the page that launched files are waiting, if it listens and no picker run or
/// check is under way. Returns whether it was told; [`launch::LaunchFiles::run_teller`]
/// tries again otherwise.
fn tell_files_waiting(app: &tauri::AppHandle) -> bool {
    let selection = app.state::<InputSelection>();
    if selection.busy.load(Ordering::Acquire) {
        return false;
    }
    selection
        .drop_channel()
        .is_some_and(|channel| channel.send(DropUpdate::FilesWaiting).is_ok())
}

/// What opening the launched files does now.
#[derive(Debug)]
enum Opening {
    /// They cannot be taken now and keep waiting; the page is told again.
    Later,
    /// None have settled yet; the teller tells the page when they do.
    NotYet,
    /// They were let go, for the reason the update gives.
    Refused(DropUpdate),
    /// They are taken, to be checked under `busy` and `token` like a drop.
    Check {
        busy: BusyGuard,
        token: u64,
        paths: Vec<PathBuf>,
    },
}

/// Decides what opening the launched files does at `now`, as a drop of them would.
fn open_waiting(
    selection: &InputSelection,
    launched: &launch::LaunchFiles,
    now: std::time::Instant,
) -> Opening {
    let count = launched.settled_count(now);
    if count == 0 {
        return Opening::NotYet;
    }
    match admit_drop(selection, count) {
        Err(DropUpdate::Ignored) => Opening::Later,
        Err(DropUpdate::Rejected { message }) if message == BUSY => Opening::Later,
        Err(update) => {
            launched.take_settled(now);
            Opening::Refused(update)
        }
        Ok((busy, token)) => {
            let paths = launched.take_settled(now);
            if paths.is_empty() {
                Opening::NotYet
            } else {
                Opening::Check { busy, token, paths }
            }
        }
    }
}

/// Opens the launched files that have settled as the selection, checked like a drop, with
/// progress and the result sent to the drop channel. Returns whether any were taken. The
/// page calls it while an input tool shows. When they cannot be taken now (no page
/// listening, another tool showing, a picker run or check under way), they keep waiting
/// and the page is told again.
#[tauri::command]
fn open_launch_files(
    window: tauri::WebviewWindow,
    selection: tauri::State<'_, InputSelection>,
    launched: tauri::State<'_, launch::LaunchFiles>,
) -> Result<bool, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Opening files is only available in the main window.".into());
    }
    let opening = match selection.drop_channel() {
        Some(channel) => (
            channel,
            open_waiting(&selection, &launched, std::time::Instant::now()),
        ),
        None => {
            launched.retell();
            return Ok(false);
        }
    };
    match opening {
        (_, Opening::Later) => {
            launched.retell();
            Ok(false)
        }
        (_, Opening::NotYet) => Ok(false),
        (channel, Opening::Refused(update)) => {
            let _ = channel.send(update);
            Ok(true)
        }
        (channel, Opening::Check { busy, token, paths }) => {
            check_offered(window.app_handle(), &channel, busy, token, paths, true);
            Ok(true)
        }
    }
}

/// Sets up what the window needs and makes it. `portable` is a portable copy's data folder.
fn set_up(app: &mut tauri::App, portable: Option<&Path>) -> Result<(), Box<dyn std::error::Error>> {
    let data = match portable {
        Some(dir) => dir.to_path_buf(),
        None => app.path().app_local_data_dir()?,
    };
    // Settles any rename a crash interrupted before the page can start another.
    app.manage(rename_session::RenameJournal::open(
        data.join(portable::RENAME_JOURNAL),
    ));
    app.manage(job_history::JobHistory::new(Some(
        data.join(portable::JOBS),
    )));
    // The main window is made here, not from the configuration alone, so a portable
    // copy can give WebView2 its own folder.
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|window| window.label == MAIN_WINDOW)
        .cloned()
        .ok_or("The main window is missing from the configuration.")?;
    let mut window = tauri::WebviewWindowBuilder::from_config(app.handle(), &config)?;
    if let Some(dir) = portable {
        window = window.data_directory(dir.join(portable::WEBVIEW));
    }
    window.build()?;
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let cwd = std::env::current_dir().unwrap_or_default();
    app.state::<launch::LaunchFiles>().add(
        launch::files_from_args(&args, &cwd),
        std::time::Instant::now(),
    );
    // Without this thread, launched files are never offered; nothing else depends on it.
    let teller = app.handle().clone();
    let _ = std::thread::Builder::new()
        .name("convertit-launch-files".into())
        .spawn(move || {
            teller
                .state::<launch::LaunchFiles>()
                .run_teller(|| tell_files_waiting(&teller))
        });
    // Recovering the last session may remove files, so it runs off the event loop.
    // A conversion started meanwhile waits for it.
    let handle = app.handle().clone();
    std::thread::spawn(move || {
        let _ = handle.state::<job_history::JobHistory>().with(|_| Ok(()));
    });
    Ok(())
}

fn main() -> Result<(), tauri::Error> {
    // A portable copy keeps its data beside it, and stops before Tauri starts if it cannot,
    // so no second start can hand its files to a copy that is about to close.
    let portable = portable::exe_dir().as_deref().and_then(portable::data_dir);
    // WebView2 draws the window. Without it Tauri would fail to start with a message of its
    // own in release builds only.
    if tauri::webview_version().is_err() {
        portable::show_error(&portable::missing_webview_message(portable.is_some()));
        std::process::exit(1);
    }
    if let Some(dir) = &portable
        && let Err((path, error)) = portable::check_data(dir)
    {
        portable::show_error(&portable::unwritable_message(&path, &error));
        std::process::exit(1);
    }
    tauri::Builder::default()
        // First, so a second start hands its files over before it sets anything else up.
        .plugin(tauri_plugin_single_instance::init(|app, args, cwd| {
            if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
            let args: Vec<std::ffi::OsString> = args.into_iter().map(Into::into).collect();
            let files = launch::files_from_args(&args, Path::new(&cwd));
            app.state::<launch::LaunchFiles>()
                .add(files, std::time::Instant::now());
        }))
        .plugin(tauri_plugin_dialog::init())
        .manage(launch::LaunchFiles::default())
        .manage(InputSelection::default())
        .manage(rename_session::RenameSelection::default())
        .manage(checksum::ChecksumState::default())
        .manage(duplicates::DuplicateState::default())
        .manage(tag_tool::TagState::default())
        .manage(zip_session::ZipState::default())
        .manage(unzip_session::UnzipState::default())
        .manage(subtitle_session::SubtitleState::default())
        .manage(media_inspect::EngineCache::default())
        .manage(pdf_engine::PdfEngineCache::default())
        .manage(heif_engine::HeifEngineCache::default())
        .manage(photo_pdf::PreviewGate::default())
        .manage(convert_job::ActiveJob::default())
        .manage(LastOutput::default())
        .manage(BatchOutputs::default())
        .setup(move |app| {
            // Tauri would turn an error here into a panic, which a release build, having no
            // console, ends without a word.
            if let Err(error) = set_up(app, portable.as_deref()) {
                portable::show_error(&portable::startup_failed_message(
                    portable.as_deref(),
                    &error,
                ));
                std::process::exit(1);
            }
            Ok(())
        })
        .on_window_event(on_window_event)
        .invoke_handler(tauri::generate_handler![
            get_app_info,
            choose_input_files,
            set_input_workspace,
            watch_input_drops,
            open_launch_files,
            rename_session::choose_rename_files,
            rename_session::preview_renames,
            rename_session::rename_status,
            rename_session::apply_renames,
            rename_session::undo_renames,
            checksum::choose_checksum_files,
            checksum::open_checksum_list,
            checksum::compute_checksums,
            checksum::cancel_checksums,
            checksum::export_checksums,
            duplicates::choose_duplicate_folders,
            duplicates::scan_duplicates,
            duplicates::cancel_duplicates,
            duplicates::recycle_duplicates,
            tag_tool::choose_tag_files,
            tag_tool::choose_cover_image,
            tag_tool::cover_preview,
            tag_tool::save_tagged_copies,
            tag_tool::cancel_tagging,
            zip_session::choose_zip_items,
            zip_session::clear_zip_items,
            zip_session::start_zip,
            unzip_session::choose_archive,
            unzip_session::start_unzip,
            inspect_inputs,
            start_merge,
            photo_preview,
            subtitle_session::choose_subtitle_file,
            subtitle_session::subtitle_code_pages,
            start_subtitles,
            retry_conversion,
            conversion_limits,
            start_batch,
            start_split,
            start_pdf_split,
            pdf_edit::start_pdf_edit,
            image_metadata::command::inspect_image_metadata,
            pdf_password::start_pdf_protect,
            pdf_password::unlock::start_pdf_unlock,
            cancel_batch_item,
            show_batch_output,
            cancel_conversion,
            show_conversion_output,
            list_jobs,
            clear_finished_jobs
        ])
        .run(tauri::generate_context!())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ledger for jobs that reserve nothing outside their output.
    struct NoLedger;

    impl job_history::Ledger for NoLedger {
        fn record(&self, _: &job_store::Partial) -> Result<(), String> {
            Ok(())
        }

        fn forget(&self, _: &job_store::Partial) {}
    }

    /// The commands registered with `generate_handler!` in this file, in order.
    fn registered_commands() -> Vec<String> {
        let source = include_str!("main.rs");
        let start = source
            .find("generate_handler![")
            .expect("main.rs registers its commands with generate_handler!")
            + "generate_handler![".len();
        let end = start + source[start..].find(']').expect("the command list ends");
        source[start..end]
            .split(',')
            .map(|name| name.trim().rsplit("::").next().unwrap_or("").to_string())
            .filter(|name| !name.is_empty())
            .collect()
    }

    #[test]
    fn every_command_is_in_the_app_manifest_and_the_window_capability() {
        // An app manifest makes Tauri refuse any command it does not list, and the
        // window may only call the commands its capability allows. A command left
        // out of either is registered but cannot be called from the window.
        let commands = registered_commands();
        assert!(commands.len() > 40, "found only {commands:?}");
        let manifest = include_str!("../build.rs");
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let allowed: Vec<&str> = config["app"]["security"]["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|capability| capability["identifier"] == "main-window")
            .expect("the main window has a capability")["permissions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|permission| permission.as_str())
            .collect();
        let not_in_manifest: Vec<&String> = commands
            .iter()
            .filter(|name| !manifest.contains(&format!("\"{name}\"")))
            .collect();
        let not_allowed: Vec<&String> = commands
            .iter()
            .filter(|name| !allowed.contains(&format!("allow-{}", name.replace('_', "-")).as_str()))
            .collect();
        assert!(
            not_in_manifest.is_empty(),
            "missing from build.rs: {not_in_manifest:?}"
        );
        assert!(
            not_allowed.is_empty(),
            "missing from the main-window capability: {not_allowed:?}"
        );
    }

    #[test]
    fn images_and_pdfs_are_inspected_without_the_media_engine() {
        let dir =
            std::env::temp_dir().join(format!("convertit-main-inspect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let picture = dir.join("picture.png");
        image::RgbImage::new(4, 4).save(&picture).unwrap();
        let no_media =
            || -> Result<engine_locator::Engine, String> { Err("FFmpeg is missing.".into()) };
        let no_pdf = || -> Result<pdf_engine::PdfEngine, String> { Err("qpdf is missing.".into()) };
        let media_asked = std::cell::Cell::new(0);
        let counting_media = || {
            media_asked.set(media_asked.get() + 1);
            no_media()
        };

        let InspectUpdate::File {
            index: 0,
            image: Some(_),
            error: None,
            ..
        } = inspect_one(0, &picture, &counting_media, &|| {
            panic!("images do not need qpdf")
        })
        else {
            panic!("the image was not inspected");
        };
        let InspectUpdate::File {
            index: 1,
            error: Some(error),
            ..
        } = inspect_one(1, &dir.join("report.pdf"), &counting_media, &no_pdf)
        else {
            panic!("a PDF without qpdf should fail on its own");
        };
        assert_eq!(error, "qpdf is missing.");
        assert_eq!(media_asked.get(), 0, "images and PDFs must not need FFmpeg");

        let InspectUpdate::File {
            index: 2,
            error: Some(error),
            ..
        } = inspect_one(2, &dir.join("talk.mp4"), &counting_media, &no_pdf)
        else {
            panic!("a media file without FFmpeg should fail on its own");
        };
        assert_eq!(error, "FFmpeg is missing.");
        assert_eq!(media_asked.get(), 1);

        // A HEIC is read from its boxes, with no engine at all.
        let heic = dir.join("photo.HEIC");
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../fixtures/heif/grid-rotated.heic");
        std::fs::copy(fixture, &heic).unwrap();
        let InspectUpdate::File {
            image: Some(image),
            error: None,
            ..
        } = inspect_one(3, &heic, &counting_media, &no_pdf)
        else {
            panic!("the HEIC was not inspected");
        };
        assert_eq!(
            (image.format, image.width, image.height),
            (image_convert::SourceFormat::Heic, 112, 176)
        );
        assert_eq!(media_asked.get(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pdf_is_read_with_qpdf_while_ffmpeg_is_missing() {
        use pdf_info::test_pdf::{self, TempDir};
        let Some(qpdf) = test_pdf::engine() else {
            return;
        };
        let dir = TempDir::new("inspect");
        let report = dir.0.join("report.pdf");
        std::fs::write(&report, test_pdf::build(3, true)).unwrap();
        let update = inspect_one(
            0,
            &report,
            &|| panic!("a PDF does not need FFmpeg"),
            &|| Ok(qpdf.clone()),
        );
        let InspectUpdate::File {
            pdf: Some(info),
            error: None,
            ..
        } = update
        else {
            panic!("the PDF was not read: {update:?}");
        };
        assert_eq!(info.pages, 3);
    }

    #[test]
    fn an_engine_lookup_runs_once_per_run_even_when_it_fails() {
        let cell = std::cell::OnceCell::new();
        let lookups = std::cell::Cell::new(0);
        let get = || {
            lookups.set(lookups.get() + 1);
            Err::<u8, String>("damaged".into())
        };
        for _ in 0..3 {
            assert_eq!(once(&cell, get), Err("damaged".to_string()));
        }
        assert_eq!(lookups.get(), 1);
        let fresh = std::cell::OnceCell::new();
        assert_eq!(once(&fresh, || Ok(7u8)), Ok(7));
    }

    #[test]
    fn image_presets_run_without_the_media_engine() {
        use image_convert::{Format, ImagePreset, Quality};
        // Reservation wants the canonical drive path, not an 8.3 alias.
        let base =
            std::env::temp_dir().join(format!("convertit-main-image-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir(&base).unwrap();
        let canonical = std::fs::canonicalize(&base).unwrap();
        let dir = canonical
            .to_str()
            .and_then(|s| s.strip_prefix(r"\\?\"))
            .map(PathBuf::from)
            .unwrap_or(canonical);
        let source = dir.join("picture.png");
        let picture =
            image::RgbImage::from_fn(16, 16, |x, y| image::Rgb([x as u8 * 16, y as u8 * 16, 80]));
        picture.save(&source).unwrap();
        let preset = job_store::JobPreset::Image(ImagePreset {
            format: Format::Webp,
            quality: Quality::Balanced,
        });
        let end = run_preset(
            preset,
            &source,
            &[],
            &[],
            None,
            None,
            &AtomicBool::new(false),
            &mut |_| Ok(()),
            &mut |_| panic!("images report no progress"),
            &|| panic!("images do not need the media engine"),
            &|| panic!("images do not need the PDF engine"),
            &|| panic!("these jobs do not need the HEIC and AVIF reader"),
            &NoLedger,
        );
        let convert_job::JobEnd::Finished { output, .. } = end else {
            panic!("the image did not convert: {end:?}");
        };
        assert_eq!(output, dir.join("picture.webp"));
        let end = run_preset(
            media_convert::Preset::Mp3.into(),
            &source,
            &[],
            &[],
            None,
            None,
            &AtomicBool::new(false),
            &mut |_| Ok(()),
            &mut |_| {},
            &|| Err("The media engine is missing.".into()),
            &|| panic!("media jobs do not need the PDF engine"),
            &|| panic!("these jobs do not need the HEIC and AVIF reader"),
            &NoLedger,
        );
        assert!(matches!(
            end,
            convert_job::JobEnd::Failed { ref message, cleaned: true }
                if message == "The media engine is missing."
        ));
        // A merge needs the media engine too.
        let end = run_preset(
            job_store::JobPreset::Merge(job_store::MergePreset::Merge),
            &source,
            std::slice::from_ref(&source),
            &[],
            None,
            None,
            &AtomicBool::new(false),
            &mut |_| Ok(()),
            &mut |_| {},
            &|| Err("The media engine is missing.".into()),
            &|| panic!("media jobs do not need the PDF engine"),
            &|| panic!("these jobs do not need the HEIC and AVIF reader"),
            &NoLedger,
        );
        assert!(matches!(
            end,
            convert_job::JobEnd::Failed { ref message, cleaned: true }
                if message == "The media engine is missing."
        ));
        // A merge whose first file is a PDF needs the PDF engine instead.
        let pdf = dir.join("first.PDF");
        let end = run_preset(
            job_store::JobPreset::Merge(job_store::MergePreset::Merge),
            &pdf,
            std::slice::from_ref(&source),
            &[],
            None,
            None,
            &AtomicBool::new(false),
            &mut |_| Ok(()),
            &mut |_| {},
            &|| panic!("PDF merges do not need the media engine"),
            &|| Err("The PDF engine is missing.".into()),
            &|| panic!("these jobs do not need the HEIC and AVIF reader"),
            &NoLedger,
        );
        assert!(matches!(
            end,
            convert_job::JobEnd::Failed { ref message, cleaned: true }
                if message == "The PDF engine is missing."
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn merge_pages_are_one_per_file_and_only_for_pdfs() {
        let pdfs = [PathBuf::from(r"C:\a.PDF"), PathBuf::from(r"C:\b.pdf")];
        let blank = || Some(vec![String::new(), " ".to_string()]);
        assert_eq!(merge_pages(&pdfs, None), Ok(Vec::new()));
        assert_eq!(merge_pages(&pdfs, blank()), Ok(Vec::new()));
        let chosen = vec!["2-1".to_string(), String::new()];
        assert_eq!(merge_pages(&pdfs, Some(chosen.clone())), Ok(chosen));
        assert_eq!(
            merge_pages(&pdfs, Some(vec!["1".into()])),
            Err("The page list does not match the files to merge.".into())
        );
        let media = [PathBuf::from(r"C:\a.m4a"), PathBuf::from(r"C:\b.pdf")];
        assert_eq!(
            merge_pages(&media, Some(vec!["1".into(), String::new()])),
            Err("Pages can only be chosen when merging PDFs.".into())
        );
        assert_eq!(merge_pages(&media, blank()), Ok(Vec::new()));
        assert_eq!(
            merge_pages(&pdfs, Some(vec!["1,".repeat(600), String::new()])),
            Err("This page list is too long.".into())
        );
    }

    #[test]
    fn conversion_events_reach_the_page_without_paths() {
        let json = |event: ConvertEvent| serde_json::to_value(event).unwrap();
        let finished = convert_job::JobEnd::Finished {
            output: PathBuf::from(r"C:\Music\ü 音.mp3"),
            larger: true,
            note: None,
        };
        assert_eq!(
            json(ConvertEvent::End((&finished).into())),
            serde_json::json!({"kind": "finished", "name": "ü 音.mp3", "larger": true})
        );
        let converted = convert_job::JobEnd::Finished {
            output: PathBuf::from(r"C:\Music\clip.mp3"),
            larger: false,
            note: Some("AC-3 audio was converted.".into()),
        };
        assert_eq!(
            json(ConvertEvent::End((&converted).into())),
            serde_json::json!({"kind": "finished", "name": "clip.mp3", "larger": false, "note": "AC-3 audio was converted."})
        );
        assert_eq!(
            json(ConvertEvent::End(ConvertEnd::Cancelled { cleaned: true })),
            serde_json::json!({"kind": "cancelled", "cleaned": true})
        );
        assert_eq!(
            json(ConvertEvent::Update(convert_job::JobUpdate::Validating)),
            serde_json::json!({"kind": "validating"})
        );
        let progress = media_convert::Progress {
            out_seconds: None,
            fraction: None,
            done: false,
        };
        assert_eq!(
            json(ConvertEvent::Update(convert_job::JobUpdate::Progress(
                progress
            ))),
            serde_json::json!({"kind": "progress", "outSeconds": null, "fraction": null, "done": false})
        );
    }

    #[test]
    fn explorer_gets_plain_drive_paths_only() {
        let target = |p: &str| explorer_target(std::path::Path::new(p));
        assert_eq!(
            target(r"C:\a b\song.mp3").as_deref(),
            Some(r"C:\a b\song.mp3")
        );
        assert_eq!(
            target(r"\\?\D:\x\ü 音.m4a").as_deref(),
            Some(r"D:\x\ü 音.m4a")
        );
        assert_eq!(target(r"\\server\share\a.mp3"), None);
        assert_eq!(target(r"\\?\UNC\server\share\a.mp3"), None);
        assert_eq!(target("relative.mp3"), None);
        assert_eq!(target(r#"C:\a"b\song.mp3"#), None);
        assert_eq!(target(r"C:\"), None);
        assert_eq!(target(r"C:\music\"), None);
    }

    fn in_convert() -> InputSelection {
        let selection = InputSelection::default();
        selection.set_convert_active(true).expect("set workspace");
        selection
    }

    fn paths(selection: &InputSelection) -> Vec<PathBuf> {
        selection.shared.lock().expect("lock").paths.clone()
    }

    fn offer(paths: &[&str]) -> Result<inputs::Accepted, &'static str> {
        Ok(inputs::Accepted {
            paths: paths.iter().map(PathBuf::from).collect(),
            skipped: inputs::Skipped::default(),
        })
    }

    #[test]
    fn drops_are_ignored_until_convert_is_reported_and_after_leaving_it() {
        let selection = InputSelection::default();
        assert!(matches!(
            admit_drop(&selection, 1),
            Err(DropUpdate::Ignored)
        ));

        selection.set_convert_active(true).expect("set workspace");
        let (busy, token) = admit_drop(&selection, 1).expect("admitted in Convert");
        drop(busy);
        assert!(matches!(
            drop_result(&selection, token, offer(&["a.mp4"]), false),
            DropUpdate::Accepted { .. }
        ));

        selection.set_convert_active(false).expect("set workspace");
        assert!(matches!(
            admit_drop(&selection, 1),
            Err(DropUpdate::Ignored)
        ));
        assert_eq!(paths(&selection), [PathBuf::from("a.mp4")]);
        assert!(
            selection.try_busy().is_some(),
            "an ignored drop does not hold the flag"
        );
    }

    #[test]
    fn oversized_and_empty_drops_are_rejected_before_any_work() {
        let selection = in_convert();
        for count in [0, inputs::MAX_OFFERED_ITEMS + 1] {
            assert!(matches!(
                admit_drop(&selection, count),
                Err(DropUpdate::Rejected { .. })
            ));
        }
        assert!(admit_drop(&selection, inputs::MAX_OFFERED_ITEMS).is_ok());
    }

    #[test]
    fn one_picker_or_drop_at_a_time() {
        let selection = in_convert();
        let picker = selection.try_busy().expect("dialog opens");
        assert!(
            matches!(admit_drop(&selection, 1), Err(DropUpdate::Rejected { message }) if message == BUSY)
        );
        drop(picker);
        let (_drop, _) = admit_drop(&selection, 1).expect("admitted");
        assert!(
            selection.try_busy().is_none(),
            "the dialog waits for the drop check"
        );
    }

    #[test]
    fn a_workspace_round_trip_makes_work_in_progress_stale() {
        let selection = in_convert();
        let (_busy, token) = admit_drop(&selection, 1).expect("admitted");
        selection.set_convert_active(false).expect("leave");
        selection.set_convert_active(true).expect("return");

        assert!(matches!(
            drop_result(&selection, token, offer(&["late.mp4"]), false),
            DropUpdate::Rejected { message } if message == LEFT_CONVERT
        ));
        assert!(paths(&selection).is_empty());
    }

    #[test]
    fn only_committed_selections_change_the_generation() {
        let selection = in_convert();
        let (_, start) = selection.snapshot().expect("snapshot");
        selection.set_convert_active(false).expect("leave");
        selection.set_convert_active(true).expect("return");
        assert_eq!(
            selection.generation(),
            Some(start),
            "workspace changes keep it"
        );
        let token = selection.begin().expect("begin").expect("in Convert");
        settle(&selection, token, offer(&["a.mp4"]), "chosen");
        let (paths, after) = selection.snapshot().expect("snapshot");
        assert_eq!(paths, [PathBuf::from("a.mp4")]);
        assert_ne!(after, start);
    }

    #[test]
    fn inspection_reads_only_the_selection_it_was_asked_for() {
        let selection = in_convert();
        let token = selection.begin().expect("begin").expect("in Convert");
        let Settled::Committed { generation: a, .. } =
            settle(&selection, token, offer(&["a.mp4"]), "chosen")
        else {
            panic!("not committed");
        };
        // B is committed before A's inspection takes its snapshot.
        let token = selection.begin().expect("begin").expect("in Convert");
        let Settled::Committed { generation: b, .. } =
            settle(&selection, token, offer(&["b.mp4"]), "chosen")
        else {
            panic!("not committed");
        };
        assert_eq!(selection.paths_of(a), Ok(None));
        assert_eq!(
            selection.paths_of(b),
            Ok(Some(vec![PathBuf::from("b.mp4")]))
        );
    }

    #[test]
    fn a_conversion_starts_only_from_the_selection_it_was_set_up_for() {
        let selection = in_convert();
        let token = selection.begin().expect("begin").expect("in Convert");
        settle(&selection, token, offer(&["a.mp4", "b.mp4"]), "chosen");
        let (_, inspected) = selection.snapshot().expect("snapshot");
        assert_eq!(selection.source(1, inspected), Ok(PathBuf::from("b.mp4")));
        assert_eq!(
            selection.source(2, inspected),
            Err("That file is no longer chosen.")
        );
        // A pick or drop replaces the files while Start is on its way.
        let token = selection.begin().expect("begin").expect("in Convert");
        settle(&selection, token, offer(&["c.mp4", "d.mp4"]), "chosen");
        let refused = selection.source(1, inspected).expect_err("older selection");
        assert!(refused.contains("chosen files changed"), "{refused}");
    }

    const MP3: job_store::JobPreset = job_store::JobPreset::Media(media_convert::Preset::Mp3);

    #[test]
    fn a_split_plans_one_cut_of_the_chosen_file_for_each_part() {
        let selection = in_convert();
        let token = selection.begin().expect("begin").expect("in Convert");
        settle(&selection, token, offer(&["a.mp4", "b.mp4"]), "chosen");
        let (_, generation) = selection.snapshot().expect("snapshot");
        let part = |start_ms, end_ms| media_split::Part { start_ms, end_ms };
        let fast = media_split::CutMode::Fast;
        let parts = [part(5_000, 9_000), part(0, 2_500)];
        let plans = split_plans(&selection, generation, 1, &parts, fast, Some(2)).unwrap();
        let cut = |part| job_store::JobPreset::Cut(job_store::CutPreset { part, cut: fast });
        let source = plans[0].0.clone();
        assert!(source.ends_with("b.mp4"), "{source:?}");
        assert_eq!(
            plans,
            [
                (source.clone(), cut(parts[0]), Some(2)),
                (source, cut(parts[1]), Some(2))
            ]
        );

        let refused = |parts: &[media_split::Part], cut, index, generation| {
            split_plans(&selection, generation, index, parts, cut, None).unwrap_err()
        };
        assert!(refused(&[], fast, 0, generation).contains("at least one part"));
        let twice = [part(0, 1_000), part(0, 1_000)];
        assert!(refused(&twice, fast, 0, generation).contains("listed twice"));
        assert!(refused(&[part(2_000, 1_000)], fast, 0, generation).contains("end after"));
        assert!(refused(&[part(0, 50)], fast, 0, generation).contains("shorter than 0.1"));
        let many: Vec<_> = (0..21).map(|n| part(n * 1_000, n * 1_000 + 500)).collect();
        assert!(refused(&many, fast, 0, generation).contains("at most 20"));
        let copy = media_split::CutMode::Accurate(media_convert::Preset::M4aCopy);
        assert!(refused(&parts, copy, 0, generation).contains("cannot cut accurately"));
        let original = media_split::CutMode::Accurate(media_convert::Preset::Original);
        assert!(refused(&parts, original, 0, generation).contains("cannot cut accurately"));
        assert!(refused(&parts, fast, 2, generation).contains("no longer chosen"));
        assert!(refused(&parts, fast, 0, generation + 1).contains("chosen files changed"));
    }

    #[test]
    fn a_batch_names_each_chosen_file_once_from_one_selection() {
        let selection = in_convert();
        let token = selection.begin().expect("begin").expect("in Convert");
        settle(
            &selection,
            token,
            offer(&["a.mp4", "b.mp4", "c.mp4"]),
            "chosen",
        );
        let (_, generation) = selection.snapshot().expect("snapshot");
        let items = |indices: &[usize]| -> Vec<BatchItem> {
            indices
                .iter()
                .map(|&index| BatchItem { index, track: None })
                .collect()
        };
        assert_eq!(
            batch_sources(&selection, generation, &items(&[2, 0]), MP3),
            Ok(vec![PathBuf::from("c.mp4"), PathBuf::from("a.mp4")])
        );
        let refused = |indices: &[usize], generation| {
            batch_sources(&selection, generation, &items(indices), MP3).unwrap_err()
        };
        assert!(refused(&[], generation).contains("at least one"));
        assert!(refused(&[1, 1], generation).contains("twice"));
        assert!(refused(&[0, 3], generation).contains("no longer chosen"));
        assert!(refused(&[0], generation + 1).contains("chosen files changed"));
        let oversized = vec![0; inputs::MAX_OFFERED_ITEMS + 1];
        assert!(refused(&oversized, generation).contains("at most 1,000"));
        let merge = job_store::JobPreset::Merge(job_store::MergePreset::Merge);
        assert!(
            batch_sources(&selection, generation, &items(&[0, 1]), merge)
                .unwrap_err()
                .contains("Merge page")
        );
        let cut = job_store::JobPreset::Cut(job_store::CutPreset {
            part: media_split::Part {
                start_ms: 0,
                end_ms: 1_000,
            },
            cut: media_split::CutMode::Fast,
        });
        assert!(
            batch_sources(&selection, generation, &items(&[0]), cut)
                .unwrap_err()
                .contains("Split page")
        );
        let pages = job_store::JobPreset::PdfPages(job_store::PdfPagesPreset {
            pdf_pages: pdf_split::PageRange {
                first: 1,
                last: None,
            },
        });
        assert!(
            batch_sources(&selection, generation, &items(&[0]), pages)
                .unwrap_err()
                .contains("Split page")
        );
        let rotate = job_store::JobPreset::PdfEdit(job_store::PdfEditPreset {
            pdf_edit: pdf_edit::PageEdit::Rotate(pdf_edit::Turn::Quarter),
        });
        assert!(
            batch_sources(&selection, generation, &items(&[0]), rotate)
                .unwrap_err()
                .contains("Pages page")
        );
        let protect = job_store::JobPreset::PdfProtect(job_store::PdfProtectPreset {
            pdf_protect: pdf_password::Permissions {
                print: true,
                copy: true,
                edit: true,
            },
        });
        assert!(
            batch_sources(&selection, generation, &items(&[0]), protect)
                .unwrap_err()
                .contains("one at a time")
        );
        let unlock = job_store::JobPreset::PdfUnlock(job_store::UnlockPreset::PdfUnlock);
        assert!(
            batch_sources(&selection, generation, &items(&[0]), unlock)
                .unwrap_err()
                .contains("one PDF at a time")
        );
        let subtitles = job_store::JobPreset::ExtractSubtitles(job_store::ExtractSubtitlesPreset {
            extract_subtitles: 2,
        });
        assert!(
            batch_sources(&selection, generation, &items(&[0]), subtitles)
                .unwrap_err()
                .contains("one video at a time")
        );
        let burn = job_store::JobPreset::Burn(job_store::BurnPreset {
            video: video_convert::Quality::Balanced,
            max_size: None,
            burn: job_store::BurnChoice::Track(2),
        });
        assert!(
            batch_sources(&selection, generation, &items(&[0]), burn)
                .unwrap_err()
                .contains("one video at a time")
        );
    }

    #[test]
    fn only_pdfs_are_optimized_as_a_batch() {
        let selection = in_convert();
        let token = selection.begin().expect("begin").expect("in Convert");
        settle(
            &selection,
            token,
            offer(&["a.pdf", "b.mp4", "c.PDF"]),
            "chosen",
        );
        let (_, generation) = selection.snapshot().expect("snapshot");
        let items = |indices: &[usize]| -> Vec<BatchItem> {
            indices
                .iter()
                .map(|&index| BatchItem { index, track: None })
                .collect()
        };
        let optimize = job_store::JobPreset::Optimize(job_store::OptimizePreset::PdfOptimize);
        let sources = batch_sources(&selection, generation, &items(&[2, 0]), optimize).unwrap();
        assert!(sources[0].ends_with("c.PDF") && sources[1].ends_with("a.pdf"));
        assert_eq!(
            batch_sources(&selection, generation, &items(&[0, 1]), optimize),
            Err("Only PDFs can be optimized.".to_string())
        );
    }

    #[test]
    fn metadata_is_removed_only_from_images_as_a_batch() {
        let selection = in_convert();
        let token = selection.begin().expect("begin").expect("in Convert");
        settle(
            &selection,
            token,
            offer(&["a.jpg", "b.pdf", "c.WEBP", "d.png"]),
            "chosen",
        );
        let (_, generation) = selection.snapshot().expect("snapshot");
        let items = |indices: &[usize]| -> Vec<BatchItem> {
            indices
                .iter()
                .map(|&index| BatchItem { index, track: None })
                .collect()
        };
        let metadata = job_store::JobPreset::Metadata(job_store::MetadataPreset {
            metadata: image_metadata::Mode::Location,
        });
        let sources = batch_sources(&selection, generation, &items(&[3, 0, 2]), metadata).unwrap();
        assert!(sources[0].ends_with("d.png") && sources[2].ends_with("c.WEBP"));
        assert_eq!(
            batch_sources(&selection, generation, &items(&[0, 1]), metadata),
            Err("Metadata can only be removed from JPEG, PNG and WebP images.".to_string())
        );
    }

    #[test]
    fn a_pdf_split_plans_one_copy_of_the_chosen_pdf_for_each_range() {
        let selection = in_convert();
        let token = selection.begin().expect("begin").expect("in Convert");
        settle(
            &selection,
            token,
            offer(&["a.mp4", "b.pdf", "c.PDF"]),
            "chosen",
        );
        let (_, generation) = selection.snapshot().expect("snapshot");
        let range = |first, last| pdf_split::PageRange { first, last };
        // Overlapping and repeated ranges are each their own file.
        let ranges = [range(3, None), range(1, Some(4)), range(1, Some(4))];
        let plans = pdf_split_plans(&selection, generation, 1, &ranges).unwrap();
        let pages =
            |pdf_pages| job_store::JobPreset::PdfPages(job_store::PdfPagesPreset { pdf_pages });
        let source = plans[0].0.clone();
        assert!(source.ends_with("b.pdf"), "{source:?}");
        assert_eq!(
            plans,
            [
                (source.clone(), pages(ranges[0]), None),
                (source.clone(), pages(ranges[1]), None),
                (source, pages(ranges[2]), None),
            ]
        );
        assert!(
            pdf_split_plans(&selection, generation, 2, &ranges).unwrap()[0]
                .0
                .ends_with("c.PDF")
        );

        let refused = |ranges: &[pdf_split::PageRange], index, generation| {
            pdf_split_plans(&selection, generation, index, ranges).unwrap_err()
        };
        assert!(refused(&[], 1, generation).contains("at least one range"));
        assert!(refused(&[range(0, None)], 1, generation).contains("counted from 1"));
        assert!(refused(&[range(5, Some(3))], 1, generation).contains("5-3 ends before"));
        let many: Vec<_> = (1..=1_001).map(|n| range(n, None)).collect();
        assert!(refused(&many, 1, generation).contains("at most 1000"));
        assert!(refused(&ranges, 0, generation).contains("Only a PDF"));
        assert!(refused(&ranges, 3, generation).contains("no longer chosen"));
        assert!(refused(&ranges, 1, generation + 1).contains("chosen files changed"));
    }

    #[test]
    fn merges_are_recorded_run_and_retried_with_every_file() {
        let Some(dir) = std::env::var_os(engine_locator::ENGINE_DIR_VAR) else {
            eprintln!("skipped: CONVERTIT_ENGINE_DIR is not set");
            return;
        };
        let candidates = engine_locator::candidate_dirs(|| None, Some(dir)).unwrap();
        let (version, pins) = engine_locator::pins().unwrap();
        let engine = engine_locator::locate_in(&candidates, &version, &pins).unwrap();
        // Reservation wants the canonical drive path, not an 8.3 alias.
        let base =
            std::env::temp_dir().join(format!("convertit-main-merge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir(&base).unwrap();
        let canonical = std::fs::canonicalize(&base).unwrap();
        let dir = canonical
            .to_str()
            .and_then(|s| s.strip_prefix(r"\\?\"))
            .map(PathBuf::from)
            .unwrap_or(canonical);
        let tone = |name: &str, rate: u32| {
            let path = dir.join(name);
            let status = std::process::Command::new(engine.ffmpeg())
                .args(["-v", "error", "-nostdin", "-f", "lavfi", "-i"])
                .arg(format!("sine=frequency=440:sample_rate={rate}:duration=1"))
                .args(["-c:a", "aac", "-f", "mp4"])
                .arg(&path)
                .status()
                .unwrap();
            assert!(status.success());
            path
        };
        let (a, b, other) = (
            tone("a.m4a", 44_100),
            tone("b.m4a", 44_100),
            tone("c.m4a", 48_000),
        );
        let history = job_history::JobHistory::new(Some(dir.join("jobs")));
        let merge = job_store::JobPreset::Merge(job_store::MergePreset::Merge);
        let run = |plan: Plan| {
            let (record, source, also, pages, preset, track) =
                record_start(&history, plan).unwrap();
            let end = run_preset(
                preset,
                &source,
                &also,
                &pages,
                track,
                None,
                &AtomicBool::new(false),
                &mut |_| Ok(()),
                &mut |_| {},
                &|| Ok(engine.clone()),
                &|| panic!("media jobs do not need the PDF engine"),
                &|| panic!("these jobs do not need the HEIC and AVIF reader"),
                &NoLedger,
            );
            let (state, details) = job_history::ending(&end);
            history
                .with(|store| store.transition(&record, state, details))
                .unwrap();
            (record, also, end)
        };

        let (_, also, end) = run(Plan::New {
            source: b.clone(),
            also: vec![a.clone()],
            pages: Vec::new(),
            preset: merge,
            track: None,
        });
        assert_eq!(also, std::slice::from_ref(&a));
        let convert_job::JobEnd::Finished { output, .. } = end else {
            panic!("the files were not merged: {end:?}");
        };
        assert_eq!(output, dir.join("b joined.m4a"));

        // A refused merge is recorded with its reason, and a retry runs every file again.
        let (failed, _, end) = run(Plan::New {
            source: a.clone(),
            also: vec![other.clone()],
            pages: Vec::new(),
            preset: merge,
            track: None,
        });
        assert!(matches!(
            end,
            convert_job::JobEnd::Failed { cleaned: true, .. }
        ));
        let (retried, also, _) = run(Plan::Retry(failed.clone()));
        assert_eq!((retried, also), (failed, vec![other]));
        let view = history.view().unwrap();
        assert!(
            view.jobs
                .iter()
                .all(|job| job.preset == merge && job.also == 1)
        );
        assert_eq!(view.jobs[1].output.as_deref(), Some("b joined.m4a"));
        drop(history);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_burn_in_is_retried_with_its_subtitle_file() {
        let dir = std::env::temp_dir().join(format!("convertit-main-burn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let (video, subtitles) = (dir.join("film.mkv"), dir.join("film.srt"));
        std::fs::write(&video, "video").unwrap();
        std::fs::write(&subtitles, "subtitles").unwrap();
        let history = job_history::JobHistory::new(Some(dir.join("jobs")));
        let preset = job_store::JobPreset::Burn(job_store::BurnPreset {
            video: video_convert::Quality::Balanced,
            max_size: None,
            burn: job_store::BurnChoice::File(job_store::BurnFile { code_page: 1256 }),
        });
        let (record, _, also, ..) = record_start(
            &history,
            Plan::New {
                source: video.clone(),
                also: vec![subtitles.clone()],
                pages: Vec::new(),
                preset,
                track: None,
            },
        )
        .unwrap();
        assert_eq!(also, std::slice::from_ref(&subtitles));
        let failed = job_history::ending(&convert_job::JobEnd::Failed {
            message: "stopped".into(),
            cleaned: true,
        });
        history
            .with(|store| store.transition(&record, failed.0, failed.1))
            .unwrap();
        let (retried, source, also, ..) =
            record_start(&history, Plan::Retry(record.clone())).unwrap();
        assert_eq!((retried, source, also), (record, video, vec![subtitles]));
        drop(history);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn show_in_folder_opens_only_the_named_jobs_file() {
        let last = LastOutput::default();
        assert_eq!(last.of(1), None);
        *last.0.lock().unwrap() = Some((1, PathBuf::from("a joined.m4a")));
        assert_eq!(last.of(1), Some(PathBuf::from("a joined.m4a")));
        // A later job's file replaces it, so the first job's button finds nothing.
        *last.0.lock().unwrap() = Some((2, PathBuf::from("b.mp3")));
        assert_eq!(last.of(1), None);
        assert_eq!(last.of(2), Some(PathBuf::from("b.mp3")));
    }

    #[test]
    fn photos_for_a_pdf_are_named_in_order_and_one_is_enough() {
        let selection = in_convert();
        let token = selection.begin().expect("begin").expect("in Convert");
        settle(&selection, token, offer(&["a.jpg", "b.png"]), "chosen");
        let (_, generation) = selection.snapshot().expect("snapshot");
        assert_eq!(
            photo_sources(&selection, generation, &[1, 0, 1]),
            Ok(vec![
                PathBuf::from("b.png"),
                PathBuf::from("a.jpg"),
                PathBuf::from("b.png")
            ])
        );
        assert_eq!(
            photo_sources(&selection, generation, &[0]),
            Ok(vec![PathBuf::from("a.jpg")])
        );
        let refused =
            |order: &[usize], generation| photo_sources(&selection, generation, order).unwrap_err();
        assert_eq!(refused(&[], generation), "Choose at least one photo.");
        assert!(refused(&[0, 2], generation).contains("no longer chosen"));
        assert!(refused(&[0], generation + 1).contains("chosen files changed"));
        let oversized = vec![0; media_join::MAX_JOIN_FILES + 1];
        assert_eq!(
            refused(&oversized, generation),
            "Up to 100 photos can go into one PDF."
        );

        // A plan with a size limit is for photos; one without is a merge as before. A limit
        // out of range is refused before a job is claimed or recorded.
        let photos = job_store::JobPreset::PhotosPdf(job_store::PhotosPdfPreset {
            photos_pdf: 1_000_000,
        });
        assert_eq!(
            merge_plan(&selection, generation, &[1], None, Some(1_000_000)),
            Ok((vec![PathBuf::from("b.png")], Vec::new(), photos))
        );
        for limit in [0, photo_pdf::MIN_LIMIT - 1, photo_pdf::MAX_LIMIT + 1] {
            assert_eq!(
                merge_plan(&selection, generation, &[0, 1], None, Some(limit)),
                Err("The size limit has to be from 50 KB to 200 MB.".into())
            );
        }
        let merge = job_store::JobPreset::Merge(job_store::MergePreset::Merge);
        assert_eq!(
            merge_plan(&selection, generation, &[1, 0], None, None),
            Ok((
                vec![PathBuf::from("b.png"), PathBuf::from("a.jpg")],
                Vec::new(),
                merge
            ))
        );
        assert_eq!(
            merge_plan(&selection, generation, &[1], None, None),
            Err("Choose at least two files to merge.".into())
        );

        // The job runs without the media or PDF engine, and names the photo it cannot read.
        let missing = std::env::temp_dir().join("convertit-no-such-photo.jpg");
        let end = run_preset(
            job_store::JobPreset::PhotosPdf(job_store::PhotosPdfPreset {
                photos_pdf: 1_000_000,
            }),
            &missing,
            &[],
            &[],
            None,
            None,
            &AtomicBool::new(false),
            &mut |_| Ok(()),
            &mut |_| {},
            &|| panic!("photos do not need the media engine"),
            &|| panic!("photos do not need the PDF engine"),
            &|| panic!("these photos do not need the HEIC and AVIF reader"),
            &NoLedger,
        );
        assert!(matches!(
            end,
            convert_job::JobEnd::Failed { ref message, cleaned: true }
                if message.starts_with("convertit-no-such-photo.jpg: ")
        ));
    }

    #[test]
    fn a_merge_names_at_least_two_chosen_files_in_order() {
        let selection = in_convert();
        let token = selection.begin().expect("begin").expect("in Convert");
        settle(&selection, token, offer(&["a.mp4", "b.mp4"]), "chosen");
        let (_, generation) = selection.snapshot().expect("snapshot");
        // The same file may be joined more than once.
        assert_eq!(
            merge_sources(&selection, generation, &[1, 0, 1]),
            Ok(vec![
                PathBuf::from("b.mp4"),
                PathBuf::from("a.mp4"),
                PathBuf::from("b.mp4")
            ])
        );
        let refused =
            |order: &[usize], generation| merge_sources(&selection, generation, order).unwrap_err();
        assert_eq!(
            refused(&[0], generation),
            "Choose at least two files to merge."
        );
        assert!(refused(&[0, 2], generation).contains("no longer chosen"));
        assert!(refused(&[0, 1], generation + 1).contains("chosen files changed"));
        let oversized = vec![0; media_join::MAX_JOIN_FILES + 1];
        assert!(refused(&oversized, generation).starts_with("Up to 100 files"));
    }

    #[test]
    fn batch_events_name_the_item_and_never_a_path() {
        let finished = convert_job::JobEnd::Finished {
            output: PathBuf::from(r"C:\Music\a.mp3"),
            larger: false,
            note: None,
        };
        let event = BatchEvent::Item {
            item: 4,
            event: ConvertEvent::End((&finished).into()),
        };
        assert_eq!(
            serde_json::to_value(event).unwrap(),
            serde_json::json!({"kind": "item", "item": 4, "event": {"kind": "finished", "name": "a.mp3", "larger": false}})
        );
        let done = BatchEvent::Done {
            succeeded: 2,
            failed: 1,
            cancelled: 0,
            skipped: 3,
        };
        assert_eq!(
            serde_json::to_value(done).unwrap(),
            serde_json::json!({"kind": "done", "succeeded": 2, "failed": 1, "cancelled": 0, "skipped": 3})
        );
        let sized = ConvertEnd::Finished {
            name: "a.pdf".into(),
            larger: false,
            sizes: Some(Sizes {
                before: 2_000,
                after: 1_500,
            }),
            note: None,
        };
        assert_eq!(
            serde_json::to_value(sized).unwrap(),
            serde_json::json!({"kind": "finished", "name": "a.pdf", "larger": false, "sizes": {"before": 2000, "after": 1500}})
        );
        let skipped = convert_job::JobEnd::Skipped {
            message: "No saving.".into(),
            cleaned: true,
        };
        assert_eq!(
            serde_json::to_value(ConvertEnd::from(&skipped)).unwrap(),
            serde_json::json!({"kind": "skipped", "message": "No saving.", "cleaned": true})
        );
    }

    #[test]
    fn joined_sizes_add_up_every_source_and_need_every_file() {
        let dir = pdf_info::test_pdf::TempDir::new("joined-sizes");
        let (one, two, output) = (
            dir.0.join("1.jpg"),
            dir.0.join("2.jpg"),
            dir.0.join("o.pdf"),
        );
        std::fs::write(&one, [0; 700]).unwrap();
        std::fs::write(&two, [0; 50]).unwrap();
        std::fs::write(&output, [0; 9]).unwrap();
        // A photo used twice is counted twice.
        let sources = [one.clone(), two, one];
        let sizes = Sizes {
            before: 1450,
            after: 9,
        };
        assert_eq!(joined_sizes(&sources, &output), Some(sizes));
        assert_eq!(joined_sizes(&sources, &dir.0.join("none.pdf")), None);
        assert_eq!(joined_sizes(&[dir.0.join("none.jpg")], &output), None);
    }

    #[test]
    fn a_newer_operation_supersedes_an_older_one() {
        let selection = in_convert();
        let older = selection.begin().expect("begin").expect("in Convert");
        let newer = selection.begin().expect("begin").expect("in Convert");
        assert!(matches!(
            settle(&selection, older, offer(&["old.mp4"]), "chosen"),
            Settled::Stale
        ));
        assert!(matches!(
            settle(&selection, newer, offer(&["new.mp4"]), "chosen"),
            Settled::Committed { .. }
        ));
        assert_eq!(paths(&selection), [PathBuf::from("new.mp4")]);
    }

    #[test]
    fn launched_files_open_like_a_drop_or_keep_waiting() {
        // Long after every launch below.
        let settled = std::time::Instant::now() + launch::SETTLE * 50;
        let waiting = |count: usize| {
            let launched = launch::LaunchFiles::default();
            let paths = (0..count)
                .map(|n| PathBuf::from(format!("{n}.mp4")))
                .collect();
            launched.add(paths, std::time::Instant::now());
            launched
        };
        let selection = in_convert();
        // Still arriving: nothing is taken yet.
        let launched = waiting(2);
        assert!(matches!(
            open_waiting(&selection, &launched, std::time::Instant::now()),
            Opening::NotYet
        ));
        // A picker run or check is under way: they keep waiting.
        let busy = selection.try_busy().unwrap();
        assert!(matches!(
            open_waiting(&selection, &launched, settled),
            Opening::Later
        ));
        assert_eq!(launched.settled_count(settled), 2);
        drop(busy);
        // Taken whole, under the busy flag, like a drop.
        let Opening::Check { busy, paths, .. } = open_waiting(&selection, &launched, settled)
        else {
            panic!("not checked");
        };
        assert_eq!(paths, [PathBuf::from("0.mp4"), PathBuf::from("1.mp4")]);
        assert!(selection.try_busy().is_none());
        drop(busy);
        assert!(matches!(
            open_waiting(&selection, &launched, settled),
            Opening::NotYet
        ));
        // Outside the input tools they keep waiting.
        let elsewhere = InputSelection::default();
        let launched = waiting(1);
        assert!(matches!(
            open_waiting(&elsewhere, &launched, settled),
            Opening::Later
        ));
        assert_eq!(launched.settled_count(settled), 1);
        // Too many are let go, with the reason.
        let launched = waiting(inputs::MAX_OFFERED_ITEMS + 1);
        assert!(matches!(
            open_waiting(&selection, &launched, settled),
            Opening::Refused(DropUpdate::Rejected { .. })
        ));
        assert_eq!(launched.settled_count(settled), 0);
    }

    #[test]
    fn launch_updates_reach_the_page_as_names_and_flags() {
        let json = |update: DropUpdate| serde_json::to_value(update).unwrap();
        assert_eq!(
            json(DropUpdate::FilesWaiting),
            serde_json::json!({"kind": "filesWaiting"})
        );
        // A drop's updates are unchanged; opened files say so.
        assert_eq!(
            json(DropUpdate::Checking {
                count: 2,
                opened: false
            }),
            serde_json::json!({"kind": "checking", "count": 2})
        );
        assert_eq!(
            json(DropUpdate::Checking {
                count: 2,
                opened: true
            }),
            serde_json::json!({"kind": "checking", "count": 2, "opened": true})
        );
        assert_eq!(
            json(DropUpdate::Accepted {
                names: vec!["ü 音.mp4".into()],
                skipped: None,
                generation: 3,
                opened: true
            }),
            serde_json::json!({"kind": "accepted", "names": ["ü 音.mp4"], "skipped": null, "generation": 3, "opened": true})
        );
    }

    #[test]
    fn rejected_offers_keep_the_selection_and_explain_why() {
        let selection = in_convert();
        let first = selection.begin().expect("begin").expect("in Convert");
        settle(&selection, first, offer(&["kept.wav"]), "dropped");

        let token = selection.begin().expect("begin").expect("in Convert");
        let unsupported = Ok(inputs::Accepted {
            paths: Vec::new(),
            skipped: inputs::Skipped {
                folders: 1,
                ..inputs::Skipped::default()
            },
        });
        assert!(matches!(
            drop_result(&selection, token, unsupported, false),
            DropUpdate::Rejected { message }
                if message == "No supported files were dropped. 1 item skipped: 1 folder."
        ));
        // Files opened from a launch are told apart.
        let folder = Ok(inputs::Accepted {
            paths: Vec::new(),
            skipped: inputs::Skipped {
                folders: 1,
                ..inputs::Skipped::default()
            },
        });
        assert!(matches!(
            drop_result(&selection, token, folder, true),
            DropUpdate::Rejected { message }
                if message == "No supported files were opened. 1 item skipped: 1 folder."
        ));
        assert!(matches!(
            drop_result(&selection, token, Err(inputs::TOO_MANY_ITEMS), false),
            DropUpdate::Rejected { message } if message == inputs::TOO_MANY_ITEMS
        ));
        assert_eq!(paths(&selection), [PathBuf::from("kept.wav")]);
    }
}
