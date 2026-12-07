//! The Checksums workspace's native side (#136): SHA-256 of chosen files.
//!
//! Chosen paths stay in Rust; the page gets names, progress and hex digests. Files are read
//! as a stream, so a large file never sits in memory, and a run can be stopped between
//! chunks. Links are never followed, and OneDrive files that are only online are skipped
//! before they are opened, so a checksum never downloads them.

use std::fs::{self, File, Metadata};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tauri::Manager;
use tauri::ipc::Channel;
use tauri_plugin_dialog::DialogExt;

use crate::inputs;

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
    /// The file's size or modification time changed while it was read.
    Changed,
    Unreadable,
}

impl HashError {
    fn message(&self) -> &'static str {
        match self {
            Self::Cancelled => "Stopped before this file was finished.",
            Self::OnlineOnly => {
                "This file is only in OneDrive online. It was skipped so it isn't downloaded."
            }
            Self::NotAFile => "This is no longer a plain file, so it was skipped.",
            Self::Changed => "The file changed while it was read. Try again once it has settled.",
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

/// Opens `path` itself, never a link's target, for reading.
fn open_plain(path: &Path) -> std::io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: a link opened here is the link, which is rejected below.
        options.custom_flags(0x0020_0000);
    }
    options.open(path)
}

fn same_version(before: &Metadata, after: &Metadata) -> bool {
    before.len() == after.len() && before.modified().ok() == after.modified().ok()
}

/// The SHA-256 of `path` as lowercase hex, read in chunks. `progress` gets the bytes read
/// so far after each chunk. Checks `cancel` before every chunk.
pub fn sha256_file(
    path: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<String, HashError> {
    let before = fs::symlink_metadata(path).map_err(|_| HashError::Unreadable)?;
    if !before.is_file() {
        return Err(HashError::NotAFile);
    }
    if online_only(&before) {
        return Err(HashError::OnlineOnly);
    }
    let mut file = open_plain(path).map_err(|_| HashError::Unreadable)?;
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
        if cancel.load(Ordering::Relaxed) {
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
    Ok(hex(&hasher.finalize()))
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
    running: AtomicBool,
    cancel: AtomicBool,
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

/// The file dialog's result.
#[derive(serde::Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ChecksumPick {
    Chosen {
        names: Vec<String>,
        skipped: Option<String>,
        /// Sent back to calculate exactly these files.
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
    if state.running.load(Ordering::Acquire) {
        return Err(RUNNING.into());
    }
    let names = inputs::display_names(&accepted.paths);
    let mut selection = state
        .selection
        .lock()
        .map_err(|_| "The selection could not be updated.")?;
    let version = selection.1.wrapping_add(1);
    *selection = (accepted.paths, version);
    Ok(ChecksumPick::Chosen {
        names,
        skipped,
        version,
    })
}

/// Calculates the SHA-256 of each file in selection `version`, one at a time, off the event
/// loop. Results go to `channel` as they arrive; [`cancel_checksums`] stops the run.
#[tauri::command]
pub async fn compute_checksums(
    window: tauri::WebviewWindow,
    version: u64,
    channel: Channel<ChecksumUpdate>,
) -> Result<(), String> {
    if window.label() != MAIN_WINDOW {
        return Err("Checksums are only available in the main window.".into());
    }
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<ChecksumState>();
        let _running = claim(&state.running).ok_or(RUNNING)?;
        state.cancel.store(false, Ordering::Release);
        let paths = {
            let selection = state
                .selection
                .lock()
                .map_err(|_| "The selection could not be read.")?;
            if selection.1 != version {
                return Err("The chosen files changed. Calculate again.");
            }
            selection.0.clone()
        };
        run(&paths, &state.cancel, &mut |update| {
            let _ = channel.send(update);
        });
        Ok(())
    })
    .await
    .map_err(|_| "The checksums could not be calculated.".to_string())?
    .map_err(str::to_string)
}

/// Hashes `paths` in order and reports each step to `send`.
fn run(paths: &[PathBuf], cancel: &AtomicBool, send: &mut dyn FnMut(ChecksumUpdate)) {
    let total_bytes = paths
        .iter()
        .filter_map(|path| fs::symlink_metadata(path).ok())
        .map(|meta| meta.len())
        .sum();
    send(ChecksumUpdate::Started {
        count: paths.len(),
        total_bytes,
    });
    let mut done = 0u64;
    let mut last = Instant::now();
    for (index, path) in paths.iter().enumerate() {
        let result = sha256_file(path, cancel, &mut |read| {
            if last.elapsed() >= PROGRESS_EVERY {
                last = Instant::now();
                send(ChecksumUpdate::Progress {
                    index,
                    done_bytes: done + read,
                });
            }
        });
        if result == Err(HashError::Cancelled) {
            send(ChecksumUpdate::Cancelled);
            return;
        }
        done += fs::symlink_metadata(path).map_or(0, |meta| meta.len());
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

/// Stops a running calculation after its current chunk.
#[tauri::command]
pub fn cancel_checksums(state: tauri::State<'_, ChecksumState>) {
    state.cancel.store(true, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// A temporary folder that this test run created exclusively, and so may remove.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "convertit-checksum-{name}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir(&dir).expect("create temp dir");
            Self(dir)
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
        sha256_file(path, &AtomicBool::new(false), &mut |_| {})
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
        let digest = sha256_file(&path, &AtomicBool::new(false), &mut |read| seen.push(read));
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
        let result = sha256_file(&path, &cancel, &mut |_| {
            chunks += 1;
            cancel.store(true, Ordering::Relaxed);
        });
        assert_eq!(result, Err(HashError::Cancelled));
        assert_eq!(chunks, 1);
    }

    #[test]
    fn a_file_that_grows_while_read_is_reported() {
        let tmp = TempDir::new("grow");
        let path = tmp.file("log.txt", &vec![1; CHUNK * 2]);
        let mut appended = false;
        let result = sha256_file(&path, &AtomicBool::new(false), &mut |_| {
            if !appended {
                appended = true;
                let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
                std::io::Write::write_all(&mut file, b"more").unwrap();
            }
        });
        assert_eq!(result, Err(HashError::Changed));
    }

    #[test]
    fn folders_missing_files_and_links_have_no_checksum() {
        let tmp = TempDir::new("kinds");
        assert_eq!(hash(&tmp.0), Err(HashError::NotAFile));
        assert_eq!(hash(&tmp.0.join("gone")), Err(HashError::Unreadable));
        let target = tmp.file("target.txt", b"abc");
        let link = tmp.0.join("link.txt");
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&target, &link);
        #[cfg(not(windows))]
        let linked = std::os::unix::fs::symlink(&target, &link);
        // Creating links may need Developer Mode on Windows; skip that part without it.
        if linked.is_ok() {
            assert_eq!(hash(&link), Err(HashError::NotAFile));
        }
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
        let mut updates = Vec::new();
        run(
            &[one.clone(), missing],
            &AtomicBool::new(false),
            &mut |update| updates.push(format!("{update:?}")),
        );
        assert_eq!(updates.len(), 4);
        assert!(updates[0].contains("count: 2, total_bytes: 3"));
        assert!(updates[1].contains("index: 0") && updates[1].contains("ba7816bf"));
        assert!(updates[2].contains("index: 1") && updates[2].contains("could not be read"));
        assert_eq!(updates[3], "Done");

        let mut updates = Vec::new();
        run(&[one], &AtomicBool::new(true), &mut |update| {
            updates.push(format!("{update:?}"))
        });
        assert_eq!(updates.last().map(String::as_str), Some("Cancelled"));
    }
}
