//! The Checksums workspace's native side (#136): SHA-256 of chosen files.
//!
//! Chosen paths stay in Rust; the page gets names, progress and hex digests. Files are read
//! as a stream, so a large file never sits in memory, and a run can be stopped between
//! chunks. Links are never followed, and OneDrive files that are only online are skipped
//! before they are opened, so a checksum never downloads them. While a file is read, other
//! programs may read it but not write, rename or delete it, so a checksum is never taken of
//! a mix of two versions.

use std::fs::{self, File, Metadata};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tauri::Manager;
use tauri::ipc::Channel;
use tauri_plugin_dialog::DialogExt;

use crate::job_history::{JobHistory, Ledger};
use crate::job_store::Partial;
use crate::output_file::{PublishError, ReservedOutput};
use crate::output_path::OutputPlanner;
use crate::{checksum_list, inputs};

const MAIN_WINDOW: &str = "main";
/// Bytes read at a time. Cancellation is checked between chunks.
const CHUNK: usize = 1 << 20;
/// Shortest gap between two progress updates for the page.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);
const RUNNING: &str = "Checksums are being calculated. Stop them or wait until they finish.";

/// Why one file has no checksum.
#[derive(Debug, PartialEq, Eq)]
pub enum HashError {
    Cancelled,
    /// A OneDrive file that is only online. Reading it would download it.
    OnlineOnly,
    /// A link, folder or anything else that is not a plain file.
    NotAFile,
    /// Now reached through a linked folder, or no longer on a local drive.
    Linked,
    /// Another program has the file open for writing.
    InUse,
    /// Nothing is at the path, as when a checksum file lists a file that is not there.
    Missing,
    /// The file's size or modification time changed while it was read.
    Changed,
    Unreadable,
}

impl HashError {
    pub(crate) fn message(&self) -> &'static str {
        match self {
            Self::Cancelled => "Stopped before this file was finished.",
            Self::OnlineOnly => {
                "This file is only in OneDrive online. It was skipped so it isn't downloaded."
            }
            Self::NotAFile => "This is no longer a plain file, so it was skipped.",
            Self::Linked => {
                "This file is reached through a link or is not on a local drive, so it was skipped."
            }
            Self::InUse => "Another program is changing this file. Close it and try again.",
            Self::Changed => "The file changed while it was read. Try again once it has settled.",
            Self::Missing => "This file was not found.",
            Self::Unreadable => "The file could not be read.",
        }
    }
}

/// Whether Windows file attributes mark a cloud file whose data is not on this computer.
/// Opening or reading such a file makes OneDrive download it.
pub fn is_online_only(attributes: u32) -> bool {
    // FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.
    const ONLINE_ONLY: u32 = 0x1000 | 0x4_0000 | 0x40_0000;
    attributes & ONLINE_ONLY != 0
}

#[cfg(windows)]
fn online_only(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    is_online_only(meta.file_attributes())
}

#[cfg(not(windows))]
fn online_only(_meta: &Metadata) -> bool {
    false
}

/// Opens `path` itself, never a link's target, for reading. Others may keep reading it,
/// but nobody can write, rename or delete it until the handle closes; a file another program
/// already has open for writing fails with [`HashError::InUse`].
fn open_plain(path: &Path) -> Result<File, HashError> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        };
        // A link opened here is the link itself, which is rejected below.
        options
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    // ERROR_SHARING_VIOLATION
    options
        .open(path)
        .map_err(|error| match error.raw_os_error() {
            Some(32) => HashError::InUse,
            _ => HashError::Unreadable,
        })
}

/// Checks the path again as the picker did: on a local drive, below no linked folder. A
/// folder may have been swapped for a junction since the files were chosen.
pub(crate) fn still_local(path: &Path) -> Result<(), HashError> {
    let checked =
        inputs::classify_any_file(&[path.to_path_buf()]).map_err(|_| HashError::Unreadable)?;
    let skipped = &checked.skipped;
    if !checked.paths.is_empty() {
        Ok(())
    } else if skipped.links > 0 || skipped.not_local > 0 {
        Err(HashError::Linked)
    } else if skipped.folders > 0 {
        Err(HashError::NotAFile)
    } else if fs::symlink_metadata(path).is_err_and(|error| error.kind() == ErrorKind::NotFound) {
        Err(HashError::Missing)
    } else {
        Err(HashError::Unreadable)
    }
}

fn same_version(before: &Metadata, after: &Metadata) -> bool {
    before.len() == after.len() && before.modified().ok() == after.modified().ok()
}

/// The SHA-256 of `path` as lowercase hex, read in chunks. `progress` gets the bytes read
/// so far after each chunk. Asks `cancelled` before every chunk.
pub fn sha256_file(
    path: &Path,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64),
) -> Result<String, HashError> {
    hash_file(path, cancelled, progress).map(|hashed| hashed.sha256)
}

/// A file's SHA-256, with what its handle showed while it was read.
pub(crate) struct Hashed {
    pub(crate) sha256: String,
    /// Volume serial number and file ID, shared by every hard link of the file.
    pub(crate) id: Option<(u64, [u8; 16])>,
    /// Windows file attributes.
    pub(crate) attributes: u32,
}

/// [`sha256_file`], also reporting the identity and attributes of the file that was read,
/// taken from the handle it was read through.
pub(crate) fn hash_file(
    path: &Path,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64),
) -> Result<Hashed, HashError> {
    hash_held(path, cancelled, progress).map(|(hashed, _)| hashed)
}

/// [`hash_file`], also handing back the handle the file was read through. While it is open,
/// nobody can write, rename or delete the file, so it stays as it was read.
pub(crate) fn hash_held(
    path: &Path,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64),
) -> Result<(Hashed, File), HashError> {
    still_local(path)?;
    let before = fs::symlink_metadata(path).map_err(|_| HashError::Unreadable)?;
    if !before.is_file() {
        return Err(HashError::NotAFile);
    }
    if online_only(&before) {
        return Err(HashError::OnlineOnly);
    }
    let mut file = open_plain(path)?;
    // The handle's own view, in case the path was replaced after the first look.
    let opened = file.metadata().map_err(|_| HashError::Unreadable)?;
    if !opened.is_file() {
        return Err(HashError::NotAFile);
    }
    if online_only(&opened) {
        return Err(HashError::OnlineOnly);
    }
    if !same_version(&before, &opened) {
        return Err(HashError::Changed);
    }
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; CHUNK];
    let mut read = 0u64;
    loop {
        if cancelled() {
            return Err(HashError::Cancelled);
        }
        let count = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return Err(HashError::Unreadable),
        };
        hasher.update(&buffer[..count]);
        read += count as u64;
        progress(read);
    }
    let after = file.metadata().map_err(|_| HashError::Unreadable)?;
    if read != opened.len() || !same_version(&opened, &after) {
        return Err(HashError::Changed);
    }
    #[cfg(windows)]
    let (id, attributes) = {
        use std::os::windows::fs::MetadataExt;
        (
            crate::output_file::file_identity(&file).ok(),
            after.file_attributes(),
        )
    };
    #[cfg(not(windows))]
    let (id, attributes) = (None, 0);
    let hashed = Hashed {
        sha256: hex(&hasher.finalize()),
        id,
        attributes,
    };
    Ok((hashed, file))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Files chosen for Checksums. Separate from the other tools' selections.
#[derive(Default)]
pub struct ChecksumState {
    /// The paths and their version, bumped whenever they change.
    selection: Mutex<(Vec<PathBuf>, u64)>,
    picking: AtomicBool,
    /// Set, and read, only while `selection` is locked, so a new choice of files never
    /// overlaps a calculation of the old one.
    running: AtomicBool,
    /// The page's ID of the run to stop. The page sends it with the calculation, so a Stop
    /// that arrives before the calculation has started still stops it.
    cancel_run: AtomicU64,
    /// The selection version of the latest calculation and the checksums it found so far,
    /// for Save checksum list.
    results: Mutex<(u64, Vec<Option<String>>)>,
}

impl ChecksumState {
    /// Replaces the selection and returns its new version, unless a calculation is running.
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

    /// Whether the page asked to stop `run`. Zero is never a run.
    fn stopped(&self, run: u64) -> bool {
        run != 0 && self.cancel_run.load(Ordering::Acquire) == run
    }
}

/// Clears a flag however the command ends.
pub(crate) struct Flag<'a>(&'a AtomicBool);

impl Drop for Flag<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(crate) fn claim(flag: &AtomicBool) -> Option<Flag<'_>> {
    flag.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .ok()
        .map(|_| Flag(flag))
}

/// The file dialog's result.
#[derive(serde::Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ChecksumPick {
    Chosen {
        names: Vec<String>,
        skipped: Option<String>,
        /// Sent back to calculate exactly these files.
        version: u64,
    },
    /// The files a checksum file lists, each with the SHA-256 it should have.
    Listed {
        names: Vec<String>,
        expected: Vec<String>,
        /// Lines of the checksum file that are not SHA-256 entries.
        unreadable_lines: usize,
        version: u64,
    },
    Cancelled,
}

/// Calculation progress. Carries indexes, byte counts and digests, never paths.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ChecksumUpdate {
    Started {
        count: usize,
        total_bytes: u64,
    },
    /// Bytes read so far: of the file at `index`, and of the whole run.
    Progress {
        index: usize,
        done_bytes: u64,
    },
    /// One file: `sha256` in lowercase hex, or `error`.
    File {
        index: usize,
        sha256: Option<String>,
        error: Option<String>,
    },
    Done,
    Cancelled,
}

/// Opens the file dialog and replaces the Checksums selection with any local plain files.
#[tauri::command]
pub async fn choose_checksum_files(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, ChecksumState>,
) -> Result<ChecksumPick, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Checksums are only available in the main window.".into());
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
            .set_title("Choose files to check")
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
            accepted
        }))
    })
    .await
    .map_err(|_| "The file dialog could not be opened.".to_string())?;
    let accepted = match picked {
        None => return Ok(ChecksumPick::Cancelled),
        Some(result) => result?,
    };
    let skipped = accepted.skipped.summary();
    if accepted.paths.is_empty() {
        return Err(skipped.map_or_else(
            || "No files were chosen.".to_string(),
            |summary| format!("No files could be checked. {summary}."),
        ));
    }
    let names = inputs::display_names(&accepted.paths);
    let version = state.replace(accepted.paths)?;
    Ok(ChecksumPick::Chosen {
        names,
        skipped,
        version,
    })
}

/// Opens a checksum file and replaces the Checksums selection with the files it lists, so
/// Calculate checks each against its listed SHA-256.
#[tauri::command]
pub async fn open_checksum_list(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, ChecksumState>,
) -> Result<ChecksumPick, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Checksums are only available in the main window.".into());
    }
    if state.running.load(Ordering::Acquire) {
        return Err(RUNNING.into());
    }
    let _picking = claim(&state.picking).ok_or("The file dialog is already open.")?;
    let parent = window.clone();
    let listed = tauri::async_runtime::spawn_blocking(move || {
        let picked = parent
            .dialog()
            .file()
            .set_parent(&parent)
            .set_title("Open a checksum file")
            .add_filter(
                "Checksum files (SHA256, TXT)",
                &["sha256", "sha256sum", "txt"],
            )
            .add_filter("All files", &["*"])
            .blocking_pick_file()?;
        Some(
            picked
                .into_path()
                .map_err(|_| NOT_LOCAL_LIST.to_string())
                .and_then(|path| list_from(&path)),
        )
    })
    .await
    .map_err(|_| "The file dialog could not be opened.".to_string())?;
    let Some(listed) = listed else {
        return Ok(ChecksumPick::Cancelled);
    };
    let (paths, names, expected, unreadable_lines) = listed?;
    let version = state.replace(paths)?;
    Ok(ChecksumPick::Listed {
        names,
        expected,
        unreadable_lines,
        version,
    })
}

const NOT_LOCAL_LIST: &str = "Open a checksum file on a local drive.";

/// A listed file's path, the name the page shows, and its expected SHA-256.
type Listed = (Vec<PathBuf>, Vec<String>, Vec<String>, usize);

/// Reads the checksum file at `list`, under the same rules as chosen files: local, not
/// through a link, and not only online in OneDrive.
fn list_from(list: &Path) -> Result<Listed, String> {
    match still_local(list) {
        Ok(()) => {}
        Err(HashError::Linked) => return Err(NOT_LOCAL_LIST.into()),
        Err(error) => return Err(error.message().into()),
    }
    let online = "This checksum file is only in OneDrive online. Make it available offline, then open it again.";
    let before = fs::symlink_metadata(list).map_err(|_| HashError::Unreadable.message())?;
    if online_only(&before) {
        return Err(online.into());
    }
    // Opened like a file being hashed: never through a link, and nobody writes it meanwhile.
    let file = open_plain(list).map_err(|error| error.message())?;
    let opened = file
        .metadata()
        .map_err(|_| HashError::Unreadable.message())?;
    if !opened.is_file() {
        return Err(NOT_LOCAL_LIST.into());
    }
    if online_only(&opened) {
        return Err(online.into());
    }
    let parsed = checksum_list::read(file)?;
    if parsed.entries.is_empty() {
        return Err("No SHA-256 checksums were found in this file.".into());
    }
    if parsed.entries.len() > inputs::MAX_OFFERED_ITEMS {
        return Err("This checksum file lists more than 1,000 files.".into());
    }
    let folder = list.parent().unwrap_or(list);
    let mut listed = (Vec::new(), Vec::new(), Vec::new(), parsed.unreadable);
    for entry in parsed.entries {
        listed.0.push(checksum_list::resolve(folder, &entry.name));
        listed.1.push(checksum_list::display_name(&entry.name));
        listed.2.push(entry.sha256);
    }
    Ok(listed)
}

/// Calculates the SHA-256 of each file in selection `version`, one at a time, off the event
/// loop. Results go to `channel` as they arrive; [`cancel_checksums`] with the same nonzero
/// `run` stops it.
#[tauri::command]
pub async fn compute_checksums(
    window: tauri::WebviewWindow,
    version: u64,
    run: u64,
    channel: Channel<ChecksumUpdate>,
) -> Result<(), String> {
    if window.label() != MAIN_WINDOW {
        return Err("Checksums are only available in the main window.".into());
    }
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<ChecksumState>();
        let (paths, _running) = {
            let selection = state
                .selection
                .lock()
                .map_err(|_| "The selection could not be read.")?;
            if selection.1 != version {
                return Err("The chosen files changed. Calculate again.");
            }
            let running = claim(&state.running).ok_or(RUNNING)?;
            (selection.0.clone(), running)
        };
        if let Ok(mut results) = state.results.lock() {
            *results = (version, vec![None; paths.len()]);
        }
        let cancelled = || state.stopped(run);
        hash_all(&paths, &cancelled, &mut |update| {
            if let ChecksumUpdate::File {
                index,
                sha256: Some(sha256),
                ..
            } = &update
                && let Ok(mut results) = state.results.lock()
                && let Some(slot) = results.1.get_mut(*index)
            {
                *slot = Some(sha256.clone());
            }
            let _ = channel.send(update);
        });
        Ok(())
    })
    .await
    .map_err(|_| "The checksums could not be calculated.".to_string())?
    .map_err(str::to_string)
}

/// What Save checksum list did.
#[derive(serde::Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ExportOutcome {
    /// `count` checksums were saved in the file called `name`.
    Saved {
        count: usize,
        name: String,
    },
    Cancelled,
}

/// Saves the checksums the latest calculation of selection `version` found, as a checksum
/// file in the `sha256sum` form, where the user chooses.
#[tauri::command]
pub async fn export_checksums(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, ChecksumState>,
    version: u64,
) -> Result<ExportOutcome, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Checksums are only available in the main window.".into());
    }
    let (paths, hashes) = {
        if state.running.load(Ordering::Acquire) {
            return Err(RUNNING.into());
        }
        let selection = state
            .selection
            .lock()
            .map_err(|_| "The selection could not be read.")?;
        let results = state
            .results
            .lock()
            .map_err(|_| "The checksums could not be read.")?;
        if selection.1 != version || results.0 != version {
            return Err("The chosen files changed. Calculate again, then save.".into());
        }
        (selection.0.clone(), results.1.clone())
    };
    if hashes.iter().all(Option::is_none) {
        return Err("There are no checksums to save yet.".into());
    }
    let _picking = claim(&state.picking).ok_or("The file dialog is already open.")?;
    let parent = window.clone();
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(picked) = parent
            .dialog()
            .file()
            .set_parent(&parent)
            .set_title("Save checksum list")
            .set_file_name("SHA256SUMS.txt")
            .add_filter("Checksum list (TXT, SHA256)", &["txt", "sha256"])
            .blocking_save_file()
        else {
            return Ok(ExportOutcome::Cancelled);
        };
        let target = picked
            .into_path()
            .map_err(|_| NOT_LOCAL_EXPORT.to_string())?;
        let history = app.state::<JobHistory>();
        let (count, saved) = export_held(&target, &paths, &hashes, history.inner(), &mut || {})?;
        let name = inputs::display_names(std::slice::from_ref(&saved)).remove(0);
        Ok(ExportOutcome::Saved { count, name })
    })
    .await
    .map_err(|_| "The file dialog could not be opened.".to_string())?
}

const NOT_LOCAL_EXPORT: &str = "Save the checksum list in a folder on a local drive.";

/// Opens `folder` so that, until the handle closes, nobody can rename or delete it, or put
/// a link in its place by moving it: it is opened for listing and does not share deletion.
/// Windows also refuses to rename a folder above one that is open. A link at `folder`
/// itself is opened as the link, and refused.
fn hold_folder(folder: &Path) -> Result<File, String> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
            FILE_SHARE_WRITE,
        };
        options
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let held = options
        .open(folder)
        .map_err(|error| match error.raw_os_error() {
            // ERROR_SHARING_VIOLATION: something is about to delete or move the folder.
            Some(32) => "The folder is in use. Try again, or choose another folder.",
            _ => NOT_LOCAL_EXPORT,
        })?;
    let meta = held.metadata().map_err(|_| NOT_LOCAL_EXPORT)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(NOT_LOCAL_EXPORT.into());
        }
    }
    if !meta.is_dir() {
        return Err(NOT_LOCAL_EXPORT.into());
    }
    Ok(held)
}

/// Writes `bytes` into the reserved file, through a handle that is checked to be that file
/// before anything is written.
fn write_reserved(reserved: &ReservedOutput, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut file = options.open(reserved.temp_path())?;
    #[cfg(windows)]
    if crate::output_file::file_identity(&file)? != reserved.identity() {
        return Err(ErrorKind::Other.into());
    }
    std::io::Write::write_all(&mut file, bytes)?;
    file.sync_all()
}

/// Saves the checksums of `paths` that have one as a checksum file named like `target`, and
/// returns how many it lists and where it went, calling `written` just before the list takes
/// its name. Like every Convertit output, the list never replaces a file: it is written to a
/// temporary file of its own, recorded in `ledger` while it is there, and then takes the
/// first free name, `target` or `name (1).ext` and so on, in the same folder.
fn export_held(
    target: &Path,
    paths: &[PathBuf],
    hashes: &[Option<String>],
    ledger: &dyn Ledger,
    written: &mut dyn FnMut(),
) -> Result<(usize, PathBuf), String> {
    let folder = target.parent().ok_or(NOT_LOCAL_EXPORT)?;
    let name = target.file_name().ok_or(NOT_LOCAL_EXPORT)?;
    // Held until the list is in place, so the check below stays true of the folder.
    let _held = hold_folder(folder)?;
    // The folder must be a plain folder on a local drive, reached through no link.
    let classified =
        inputs::classify_any_file(&[folder.to_path_buf()]).map_err(|_| NOT_LOCAL_EXPORT)?;
    if classified.skipped.folders != 1 {
        return Err(NOT_LOCAL_EXPORT.into());
    }
    let files: Vec<(&Path, &str)> = paths
        .iter()
        .zip(hashes)
        .filter_map(|(path, hash)| Some((path.as_path(), hash.as_deref()?)))
        .collect();
    let text = checksum_list::list_text(folder, files.iter().copied()).ok_or(
        "A file name holds characters a checksum list can't record exactly, so no list was saved.",
    )?;
    // Every list saved here must open again with Open checksum file.
    if text.len() as u64 > checksum_list::MAX_LIST_BYTES {
        return Err(
            "This list would be too large to open again. Save it in the folder that \
                    holds the files, so it can name them more briefly."
                .into(),
        );
    }
    let (reserved, partial) = reserve_list(folder, ledger)?;
    // Forgotten only once the file is known to be gone.
    let unsaved = |reserved: ReservedOutput| {
        if reserved.discard().is_ok() {
            ledger.forget(&partial);
        }
        "The checksum list could not be saved.".to_string()
    };
    if write_reserved(&reserved, text.as_bytes()).is_err() {
        return Err(unsaved(reserved));
    }
    written();
    // Planned from the bare name, so the name itself is the first candidate.
    let wanted = Path::new(name);
    let extension = wanted
        .extension()
        .map(|extension| extension.to_string_lossy())
        .filter(|extension| {
            (1..=16).contains(&extension.len())
                && extension.bytes().all(|b| b.is_ascii_alphanumeric())
        })
        .map_or_else(|| "txt".to_string(), |extension| extension.into_owned());
    let existing: Vec<_> = fs::read_dir(folder)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name())
                .collect()
        })
        .unwrap_or_default();
    let mut planner = OutputPlanner::new(folder, existing);
    let candidates = std::iter::from_fn(|| planner.plan(wanted, &extension).ok());
    // A list that could not take a name stays recorded, whether or not it removed itself as
    // it was dropped: the next launch removes it, or finds it gone and forgets it. Its folder
    // may be on a drive that was just removed, so its absence cannot be confirmed here.
    let saved = reserved
        .publish_first_free(candidates)
        .map_err(saving_failed)?;
    ledger.forget(&partial);
    Ok((files.len(), saved))
}

fn saving_failed(error: PublishError) -> String {
    format!("The checksum list could not be saved. {error}")
}

/// Reserves the list's temporary file in `folder` and records it in `ledger` before keeping
/// it. The file deletes itself if the process ends before it is recorded, and is removed at
/// the next launch if the process ends after.
fn reserve_list(folder: &Path, ledger: &dyn Ledger) -> Result<(ReservedOutput, Partial), String> {
    let mut reserved = ReservedOutput::create(folder).map_err(saving_failed)?;
    let partial = Partial::reserved(&reserved);
    // Not recorded: dropping it removes it.
    ledger
        .record(&partial)
        .map_err(|error| format!("The checksum list could not be saved. {error}"))?;
    if let Err(error) = reserved.keep() {
        if reserved.discard().is_ok() {
            ledger.forget(&partial);
        }
        return Err(saving_failed(error));
    }
    Ok((reserved, partial))
}

/// Hashes `paths` in order and reports each step to `send`. Progress counts each file at
/// the size it had when the run started, so it never moves back or passes the total.
fn hash_all(paths: &[PathBuf], cancelled: &dyn Fn() -> bool, send: &mut dyn FnMut(ChecksumUpdate)) {
    let sizes: Vec<u64> = paths
        .iter()
        // Checked first, so a network path a checksum file lists is never touched.
        .map(|path| {
            still_local(path)
                .ok()
                .and_then(|()| fs::symlink_metadata(path).ok())
                .map_or(0, |meta| meta.len())
        })
        .collect();
    let total_bytes = sizes.iter().sum();
    send(ChecksumUpdate::Started {
        count: paths.len(),
        total_bytes,
    });
    let mut done = 0u64;
    let mut last = Instant::now();
    for (index, path) in paths.iter().enumerate() {
        let result = sha256_file(path, cancelled, &mut |read| {
            if last.elapsed() >= PROGRESS_EVERY {
                last = Instant::now();
                send(ChecksumUpdate::Progress {
                    index,
                    done_bytes: done + read.min(sizes[index]),
                });
            }
        });
        if result == Err(HashError::Cancelled) {
            send(ChecksumUpdate::Cancelled);
            return;
        }
        done += sizes[index];
        let (sha256, error) = match result {
            Ok(digest) => (Some(digest), None),
            Err(error) => (None, Some(error.message().to_string())),
        };
        send(ChecksumUpdate::File {
            index,
            sha256,
            error,
        });
    }
    send(ChecksumUpdate::Done);
}

/// Stops calculation `run` after its current chunk, or as soon as it starts.
#[tauri::command]
pub fn cancel_checksums(run: u64, state: tauri::State<'_, ChecksumState>) {
    state.cancel_run.store(run, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::sync::atomic::AtomicUsize;

    /// A ledger in memory: what is recorded now, and whether recording is refused.
    #[derive(Default)]
    struct Book {
        kept: RefCell<Vec<Partial>>,
        refuse: bool,
    }

    impl Ledger for Book {
        fn record(&self, partial: &Partial) -> Result<(), String> {
            if self.refuse {
                return Err("The job history could not be saved.".into());
            }
            // The file is still deleting itself: it is recorded before it is kept.
            assert!(partial.path.exists());
            self.kept.borrow_mut().push(partial.clone());
            Ok(())
        }

        fn forget(&self, partial: &Partial) {
            assert!(!partial.path.exists(), "forgotten while still there");
            self.kept.borrow_mut().retain(|kept| kept != partial);
        }
    }

    /// [`export_held`] with a fresh ledger, checking it holds nothing afterwards.
    fn export_to(
        target: &Path,
        paths: &[PathBuf],
        hashes: &[Option<String>],
    ) -> Result<(usize, PathBuf), String> {
        let book = Book::default();
        let saved = export_held(target, paths, hashes, &book, &mut || {});
        assert!(book.kept.borrow().is_empty(), "{saved:?} left a record");
        saved
    }

    /// A temporary folder that this test run created exclusively, and so may remove.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos());
            for _ in 0..64 {
                let dir = std::env::temp_dir().join(format!(
                    "convertit-checksum-{name}-{}-{nanos}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                // create_dir fails if the folder exists, so an existing folder is never adopted.
                match fs::create_dir(&dir) {
                    Ok(()) => return Self(dir),
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("create temp dir: {error}"),
                }
            }
            panic!("no unused temp dir name");
        }

        fn file(&self, name: &str, content: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, content).expect("write temp file");
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn hash(path: &Path) -> Result<String, HashError> {
        sha256_file(path, &|| false, &mut |_| {})
    }

    #[test]
    fn known_answers() {
        let tmp = TempDir::new("known");
        assert_eq!(
            hash(&tmp.file("empty", b"")).unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hash(&tmp.file("abc ü.txt", b"abc")).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn large_files_are_streamed_with_progress() {
        let tmp = TempDir::new("large");
        let content: Vec<u8> = (0..CHUNK * 3 + 17).map(|n| (n % 251) as u8).collect();
        let path = tmp.file("big.bin", &content);
        let mut seen = Vec::new();
        let digest = sha256_file(&path, &|| false, &mut |read| seen.push(read));
        assert_eq!(digest.unwrap(), hex(&Sha256::digest(&content)));
        assert_eq!(seen.len(), 4);
        assert!(seen.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(seen.last(), Some(&(content.len() as u64)));
    }

    #[test]
    fn cancelling_stops_between_chunks() {
        let tmp = TempDir::new("cancel");
        let path = tmp.file("big.bin", &vec![7; CHUNK * 3]);
        let cancel = AtomicBool::new(false);
        let mut chunks = 0;
        let result = sha256_file(&path, &|| cancel.load(Ordering::Relaxed), &mut |_| {
            chunks += 1;
            cancel.store(true, Ordering::Relaxed);
        });
        assert_eq!(result, Err(HashError::Cancelled));
        assert_eq!(chunks, 1);
    }

    #[cfg(windows)]
    #[test]
    fn nobody_can_write_while_a_file_is_read_and_open_writers_are_reported() {
        let tmp = TempDir::new("share");
        let path = tmp.file("log.txt", &vec![1; CHUNK * 2]);
        let mut tried = false;
        let digest = sha256_file(&path, &|| false, &mut |_| {
            if !tried {
                tried = true;
                let writer = fs::OpenOptions::new().append(true).open(&path);
                assert!(writer.is_err(), "a writer opened during the read");
                assert!(fs::rename(&path, tmp.0.join("moved.txt")).is_err());
            }
        });
        assert_eq!(digest.unwrap(), hex(&Sha256::digest(vec![1; CHUNK * 2])));

        let _writer = fs::OpenOptions::new().append(true).open(&path).unwrap();
        assert_eq!(hash(&path), Err(HashError::InUse));
    }

    #[test]
    fn folders_missing_files_and_links_have_no_checksum() {
        let tmp = TempDir::new("kinds");
        assert_eq!(hash(&tmp.0), Err(HashError::NotAFile));
        assert_eq!(hash(&tmp.0.join("gone")), Err(HashError::Missing));
        let target = tmp.file("target.txt", b"abc");
        let link = tmp.0.join("link.txt");
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&target, &link);
        #[cfg(not(windows))]
        let linked = std::os::unix::fs::symlink(&target, &link);
        // Creating links may need Developer Mode on Windows; skip that part without it.
        if linked.is_ok() {
            assert_eq!(hash(&link), Err(HashError::Linked));
        }
    }

    /// A folder swapped for a junction after the files were chosen is not followed.
    #[cfg(windows)]
    #[test]
    fn a_folder_replaced_by_a_junction_is_not_followed() {
        let tmp = TempDir::new("junction");
        let elsewhere = tmp.0.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join("file.bin"), b"abc").unwrap();
        let chosen = tmp.0.join("chosen").join("file.bin");
        // Junctions need no special rights, unlike symbolic links.
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(tmp.0.join("chosen"))
            .arg(&elsewhere)
            .output()
            .unwrap();
        assert!(made.status.success(), "mklink /J failed");
        assert_eq!(hash(&chosen), Err(HashError::Linked));
    }

    #[test]
    fn online_only_attributes_are_recognised() {
        assert!(is_online_only(0x40_0000 | 0x20));
        assert!(is_online_only(0x4_0000));
        assert!(is_online_only(0x1000));
        // Pinned or locally available OneDrive files, and ordinary files, are read.
        assert!(!is_online_only(0x8_0000 | 0x20));
        assert!(!is_online_only(0x20));
    }

    #[test]
    fn a_run_reports_every_file_in_order_and_stops_when_cancelled() {
        let tmp = TempDir::new("run");
        let one = tmp.file("one.txt", b"abc");
        let missing = tmp.0.join("missing.txt");
        // Progress is sent at most every PROGRESS_EVERY, so whether a run sends any depends on
        // timing; every other update is sent exactly once, in order.
        let mut updates = Vec::new();
        hash_all(&[one.clone(), missing], &|| false, &mut |update| {
            if !matches!(update, ChecksumUpdate::Progress { .. }) {
                updates.push(format!("{update:?}"))
            }
        });
        assert_eq!(updates.len(), 4, "{updates:?}");
        assert!(updates[0].contains("count: 2, total_bytes: 3"));
        assert!(updates[1].contains("index: 0") && updates[1].contains("ba7816bf"));
        assert!(updates[2].contains("index: 1") && updates[2].contains("was not found"));
        assert_eq!(updates[3], "Done");

        let mut updates = Vec::new();
        hash_all(&[one], &|| true, &mut |update| {
            updates.push(format!("{update:?}"))
        });
        assert_eq!(updates.last().map(String::as_str), Some("Cancelled"));
    }

    #[test]
    fn a_checksum_file_lists_files_next_to_it_and_missing_ones_are_reported() {
        let tmp = TempDir::new("list");
        tmp.file("abc.txt", b"abc");
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let list = tmp.file(
            "SHA256SUMS",
            format!(
                "{}  abc.txt
{abc} *sub/gone.txt
not a line
",
                abc.to_uppercase()
            )
            .as_bytes(),
        );
        let (paths, names, expected, unreadable) = list_from(&list).unwrap();
        assert_eq!(
            paths,
            [tmp.0.join("abc.txt"), tmp.0.join("sub").join("gone.txt")]
        );
        assert_eq!(names, ["abc.txt", "sub/gone.txt"]);
        assert_eq!(expected, [abc, abc]);
        assert_eq!(unreadable, 1);
        assert_eq!(hash(&paths[0]).unwrap(), abc);
        assert_eq!(hash(&paths[1]), Err(HashError::Missing));
    }

    #[cfg(windows)]
    #[test]
    fn a_listed_network_path_is_skipped_without_being_read() {
        let mut updates = Vec::new();
        hash_all(
            &[PathBuf::from(r"\\convertit-test-no-such-host\share\a.iso")],
            &|| false,
            &mut |update| updates.push(format!("{update:?}")),
        );
        assert!(updates[0].contains("total_bytes: 0"), "{updates:?}");
        assert!(
            updates
                .iter()
                .any(|update| update.contains("not on a local drive"))
        );
    }

    #[test]
    fn a_saved_list_holds_every_checksum_and_opens_again() {
        let tmp = TempDir::new("export");
        let abc = tmp.file("abc.txt", b"abc");
        fs::create_dir(tmp.0.join("sub")).unwrap();
        let empty = tmp.0.join("sub").join("empty.bin");
        fs::write(&empty, b"").unwrap();
        let gone = tmp.0.join("gone.txt");
        let paths = [abc.clone(), gone, empty.clone()];
        let hashes = [Some(hash(&abc).unwrap()), None, Some(hash(&empty).unwrap())];
        let target = tmp.0.join("SHA256SUMS.txt");

        assert_eq!(export_to(&target, &paths, &hashes), Ok((2, target.clone())));
        let (listed, names, expected, unreadable) = list_from(&target).unwrap();
        assert_eq!(listed, [abc, empty]);
        assert_eq!(names, ["abc.txt", "sub/empty.bin"]);
        assert_eq!(
            expected,
            [hashes[0].clone().unwrap(), hashes[2].clone().unwrap()]
        );
        assert_eq!(unreadable, 0);
        // An earlier list keeps its name and contents; the new one takes the next name.
        assert_eq!(
            export_to(&target, &paths, &hashes),
            Ok((2, tmp.0.join("SHA256SUMS (1).txt")))
        );
        assert_eq!(
            fs::read(&target).unwrap(),
            fs::read(tmp.0.join("SHA256SUMS (1).txt")).unwrap()
        );
        // Only the lists are left behind, no temporary file.
        let mut entries: Vec<_> = fs::read_dir(&tmp.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        entries.sort();
        assert_eq!(
            entries,
            ["SHA256SUMS (1).txt", "SHA256SUMS.txt", "abc.txt", "sub"]
        );
    }

    #[test]
    fn a_list_never_replaces_a_file_or_a_folder() {
        let tmp = TempDir::new("export-refused");
        let abc = tmp.file("abc.txt", b"abc");
        let paths = [abc.clone()];
        let hashes = [Some(hash(&abc).unwrap())];
        assert_eq!(
            export_to(&tmp.0.join("ABC.TXT"), &paths, &hashes),
            Ok((1, tmp.0.join("ABC (1).txt")))
        );
        assert_eq!(fs::read(&abc).unwrap(), b"abc");

        fs::create_dir(tmp.0.join("folder")).unwrap();
        let (_, saved) = export_to(&tmp.0.join("folder"), &paths, &hashes).unwrap();
        assert_eq!(saved, tmp.0.join("folder.txt"));
        assert!(tmp.0.join("folder").is_dir());

        assert!(export_to(&tmp.0.join("gone").join("list.txt"), &paths, &hashes).is_err());
    }

    /// A Windows name that is not valid Unicode can't be written exactly in a UTF-8 list,
    /// so no list is saved rather than one naming another file.
    #[cfg(windows)]
    #[test]
    fn a_name_a_list_cannot_hold_exactly_is_not_saved() {
        use std::os::windows::ffi::OsStringExt;
        let tmp = TempDir::new("export-surrogate");
        let odd = tmp.0.join(std::ffi::OsString::from_wide(&[
            u16::from(b'a'),
            0xD800,
            u16::from(b'.'),
            u16::from(b'b'),
            u16::from(b'i'),
            u16::from(b'n'),
        ]));
        fs::write(&odd, b"odd").unwrap();
        let hashes = [Some(hash(&odd).unwrap())];
        let refused = export_to(&tmp.0.join("list.txt"), std::slice::from_ref(&odd), &hashes);
        assert!(refused.unwrap_err().contains("can't record exactly"));
        assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 1);
    }

    /// A list too large for Open checksum file is not saved: long full names add up.
    #[test]
    fn a_list_too_large_to_open_again_is_not_saved() {
        let tmp = TempDir::new("export-large");
        fs::create_dir(tmp.0.join("out")).unwrap();
        // About 4,300 characters, in folders of 215.
        let long: PathBuf = (0..20)
            .map(|n| format!("{n:02}{}", "d".repeat(213)))
            .collect();
        fs::create_dir_all(tmp.0.join(&long)).unwrap();
        let paths: Vec<PathBuf> = (0..1000)
            .map(|n| tmp.0.join(&long).join(format!("{n}.bin")))
            .collect();
        let hashes = vec![Some("ab".repeat(32)); paths.len()];
        let refused = export_to(&tmp.0.join("out").join("list.txt"), &paths, &hashes);
        assert!(refused.unwrap_err().contains("too large to open again"));
        assert_eq!(fs::read_dir(tmp.0.join("out")).unwrap().count(), 0);
        // Named from their own folder, the same files fit.
        let (count, list) = export_to(&tmp.0.join(&long).join("list.txt"), &paths, &hashes)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(count, 1000);
        assert_eq!(list_from(&list).unwrap().2.len(), 1000);
    }

    /// A chosen file moved to the list's name at the last moment keeps it, and its contents.
    #[test]
    fn a_file_that_takes_the_name_first_is_kept() {
        let tmp = TempDir::new("export-late");
        let source = tmp.file("source.txt", b"keep");
        let target = tmp.0.join("list.txt");
        let hashes = [Some(hash(&source).unwrap())];
        let book = Book::default();
        let saved = export_held(
            &target,
            std::slice::from_ref(&source),
            &hashes,
            &book,
            &mut || {
                fs::rename(&source, &target).unwrap();
            },
        );
        assert_eq!(saved, Ok((1, tmp.0.join("list (1).txt"))));
        assert_eq!(fs::read(&target).unwrap(), b"keep");
        assert!(book.kept.borrow().is_empty());
    }

    /// The list's temporary file is recorded from before it is kept until it takes its name,
    /// and a list that cannot be recorded is not saved.
    #[test]
    fn the_list_is_recorded_while_it_is_written() {
        let tmp = TempDir::new("export-ledger");
        let source = tmp.file("source.txt", b"abc");
        let hashes = [Some(hash(&source).unwrap())];
        let book = Book::default();
        let mut while_written = Vec::new();
        let saved = export_held(
            &tmp.0.join("list.txt"),
            std::slice::from_ref(&source),
            &hashes,
            &book,
            &mut || {
                while_written = book.kept.borrow().clone();
            },
        );
        assert_eq!(saved, Ok((1, tmp.0.join("list.txt"))));
        // The temporary file, which is gone now that the list has its name.
        assert_eq!(while_written.len(), 1);
        assert!(!while_written[0].path.exists());
        assert!(book.kept.borrow().is_empty());

        let refusing = Book {
            refuse: true,
            ..Book::default()
        };
        let refused = export_held(
            &tmp.0.join("other.txt"),
            std::slice::from_ref(&source),
            &hashes,
            &refusing,
            &mut || panic!("an unrecorded list was written"),
        );
        assert_eq!(
            refused,
            Err("The checksum list could not be saved. The job history could not be saved.".into())
        );
        let mut entries: Vec<_> = fs::read_dir(&tmp.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        entries.sort();
        assert_eq!(entries, ["list.txt", "source.txt"]);
    }

    /// A list that cannot take its name stays recorded, even when its file is gone: only the
    /// next launch decides, since a folder on a removed drive cannot show whether it is.
    #[test]
    fn a_list_that_cannot_take_its_name_stays_recorded() {
        let tmp = TempDir::new("export-unpublished");
        let source = tmp.file("source.txt", b"abc");
        let hashes = [Some(hash(&source).unwrap())];
        let book = Book::default();
        let moved = tmp.0.join("moved.part");
        let saved = export_held(
            &tmp.0.join("list.txt"),
            std::slice::from_ref(&source),
            &hashes,
            &book,
            &mut || {
                // Another file now stands where the list was written.
                let temp = book.kept.borrow()[0].path.clone();
                fs::rename(&temp, &moved).unwrap();
            },
        );
        assert!(saved.is_err(), "{saved:?}");
        assert_eq!(book.kept.borrow().len(), 1);
        assert!(!tmp.0.join("list.txt").exists());
    }

    /// The process ends after the list's file is kept and before it takes its name: the next
    /// launch removes it.
    #[test]
    fn a_list_a_crash_leaves_is_removed_at_the_next_launch() {
        let tmp = TempDir::new("export-crash");
        let jobs = tmp.0.join("jobs");
        let history = JobHistory::new(Some(jobs.clone()));
        let (reserved, _) = reserve_list(&tmp.0, &history).unwrap();
        let temp = reserved.temp_path().to_path_buf();
        write_reserved(&reserved, b"half a list").unwrap();
        reserved.abandon();
        drop(history);
        assert!(temp.exists());
        JobHistory::new(Some(jobs)).with(|_| Ok(())).unwrap();
        assert!(!temp.exists());
    }

    /// Before the list takes its name, neither the folder nor one above it can be moved and
    /// replaced by a junction to the chosen file's folder.
    #[cfg(windows)]
    #[test]
    fn a_held_folder_cannot_be_swapped_for_a_link_while_the_list_is_saved() {
        let tmp = TempDir::new("export-swap");
        fs::create_dir(tmp.0.join("sources")).unwrap();
        let source = tmp.file(r"sources\important.txt", b"keep");
        let above = tmp.0.join("above");
        let output = above.join("output");
        fs::create_dir_all(&output).unwrap();
        let hashes = [Some(hash(&source).unwrap())];
        for moved in [output.clone(), above.clone()] {
            let mut tried = None;
            let saved = export_held(
                &output.join("important.txt"),
                std::slice::from_ref(&source),
                &hashes,
                &Book::default(),
                &mut || {
                    let renamed = fs::rename(&moved, tmp.0.join("moved"));
                    if renamed.is_ok() {
                        std::process::Command::new("cmd")
                            .args(["/C", "mklink", "/J"])
                            .arg(&moved)
                            .arg(tmp.0.join("sources"))
                            .output()
                            .unwrap();
                    }
                    tried = Some(renamed);
                },
            );
            let renamed = tried.expect("the list was written");
            assert!(renamed.is_err(), "{moved:?} was moved while held");
            assert_eq!(saved, Ok((1, output.join("important.txt"))));
            assert_eq!(fs::read(&source).unwrap(), b"keep");
            fs::remove_file(output.join("important.txt")).unwrap();
        }
    }

    /// The short 8.3 name of `path`, if the drive keeps those.
    #[cfg(windows)]
    fn short_name(path: &Path) -> Option<PathBuf> {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut buffer = vec![0u16; 1024];
        // SAFETY: `wide` ends in a NUL and `buffer` holds the length passed.
        let len = unsafe { GetShortPathNameW(wide.as_ptr(), buffer.as_mut_ptr(), 1024) };
        let short = PathBuf::from(std::ffi::OsString::from_wide(&buffer[..len as usize]));
        (len > 0 && len < 1024 && short != path).then_some(short)
    }

    /// Every other spelling of a chosen file still names that file, which is never replaced.
    #[cfg(windows)]
    #[test]
    fn a_list_never_replaces_a_chosen_file_under_another_name() {
        let tmp = TempDir::new("export-alias");
        let source = tmp.file("source file.txt", b"keep");
        let verbatim = PathBuf::from(format!(r"\\?\{}", source.display()));
        let accented = tmp.file("Ünïcode.txt", b"keep");
        let linked = tmp.0.join("hard link.txt");
        fs::hard_link(&source, &linked).unwrap();
        let mut aliases = vec![
            (verbatim.clone(), source.clone()),
            (source.clone(), verbatim),
            (accented.clone(), tmp.0.join("üNÏCODE.TXT")),
            (source.clone(), linked),
        ];
        match short_name(&source) {
            Some(short) => aliases.push((source.clone(), short)),
            None => eprintln!("This drive keeps no 8.3 names; that case was not checked."),
        }
        for (chosen, target) in aliases {
            let hashes = [Some(hash(&chosen).unwrap())];
            let saved = export_to(&target, std::slice::from_ref(&chosen), &hashes);
            let (count, list) = saved.unwrap_or_else(|error| panic!("{target:?}: {error}"));
            assert_eq!(count, 1);
            assert_ne!(list.file_name(), target.file_name());
            assert_eq!(list_from(&list).unwrap().2, hashes.map(Option::unwrap));
            assert_eq!(fs::read(&chosen).unwrap(), b"keep");
        }
    }

    #[test]
    fn files_that_are_not_checksum_files_are_refused() {
        let tmp = TempDir::new("notlist");
        let text = tmp.file(
            "notes.txt",
            b"just some notes
",
        );
        assert_eq!(
            list_from(&text).unwrap_err(),
            "No SHA-256 checksums were found in this file."
        );
        let binary = tmp.file("photo.jpg", &[0xff, 0xd8, 0xff, 0xe0, 0x80]);
        assert!(
            list_from(&binary)
                .unwrap_err()
                .contains("not plain UTF-8 text")
        );
        assert_eq!(
            list_from(&tmp.0).unwrap_err(),
            HashError::NotAFile.message()
        );
        assert_eq!(
            list_from(&tmp.0.join("gone.sha256")).unwrap_err(),
            HashError::Missing.message()
        );
    }

    #[test]
    fn a_stop_for_another_run_is_ignored_and_a_stop_before_the_start_counts() {
        let state = ChecksumState::default();
        state.cancel_run.store(7, Ordering::Release);
        assert!(state.stopped(7));
        assert!(!state.stopped(8));
        assert!(!state.stopped(0));
    }
}
