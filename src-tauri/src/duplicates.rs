//! Duplicate files (#136): files with the same content in chosen folders.
//!
//! Chosen folders stay in Rust; the page gets display names, sizes, dates and digests. A
//! scan first lists the folders without opening any file, then groups the files by size
//! and reads only those that share a size with another, as a stream with progress and
//! Stop (see [`checksum::hash_file`]). A file reached through several hard links counts
//! once, judged by the handle it is read through, so it is never reported as a duplicate
//! of itself. Links and junctions, system
//! folders and files, and OneDrive files or folders that are only online are never
//! followed, listed or read. Empty files are not compared. Nothing is changed.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, Metadata};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tauri::Manager;
use tauri::ipc::Channel;
use tauri_plugin_dialog::DialogExt;

use crate::checksum::{self, HashError, claim};
use crate::inputs;
use crate::recycle::{self, RecycleError};

const MAIN_WINDOW: &str = "main";
pub const MAX_FOLDERS: usize = 20;
/// The most files and folders one scan lists. Past it, listing stops and the files found
/// are compared. Folders count too, so a tree of many folders can't fill memory with
/// folders waiting to be listed.
const MAX_LISTED: usize = 200_000;
/// Shortest gap between two progress updates for the page.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);
const RUNNING: &str = "A duplicate scan is running. Stop it or wait until it finishes.";
/// FILE_ATTRIBUTE_SYSTEM.
const SYSTEM: u32 = 0x4;

/// What a scan left out, by reason. The page words these.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Skipped {
    /// Links and junctions, which are not followed.
    pub links: usize,
    /// System folders and files, and the Windows folder.
    pub system: usize,
    /// OneDrive files and folders that are only online, so reading them would download them.
    pub online_only: usize,
    /// Empty files, which are not compared.
    pub empty: usize,
    /// More paths to a file already counted through another of its hard links.
    pub hard_links: usize,
    /// Files whose size or date changed between listing and reading.
    pub changed: usize,
    /// Folders or files that could not be read.
    pub unreadable: usize,
    /// Over [`MAX_LISTED`] files and folders were found, so the rest were not listed.
    pub too_many: bool,
}

/// A listed file.
#[derive(Clone, Debug)]
struct Found {
    path: PathBuf,
    /// Which chosen folder it was found in.
    root: usize,
    size: u64,
    modified: Option<SystemTime>,
}

/// Files with the same content.
#[derive(Debug)]
struct Group {
    sha256: String,
    size: u64,
    files: Vec<Found>,
}

/// One file of a group, as the page shows it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileView {
    /// The chosen folder's name, then the path below it.
    name: String,
    /// How many characters its full path has, for keeping the copy with the shortest path:
    /// the name leaves out the folders above the chosen one.
    path_length: usize,
    /// Last modified, in milliseconds since 1970.
    modified: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupView {
    size: u64,
    sha256: String,
    files: Vec<FileView>,
}

/// Scan progress. Carries names, counts and digests, never full paths.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ScanUpdate {
    /// Files listed so far.
    Listing {
        files: usize,
    },
    /// Listing is done: `to_compare` of the `files` found share a size with another and
    /// will be read, `total_bytes` in all.
    Comparing {
        files: usize,
        to_compare: usize,
        total_bytes: u64,
    },
    /// Bytes read so far, of `total_bytes`.
    Progress {
        done_bytes: u64,
    },
    /// Largest waste first.
    Done {
        groups: Vec<GroupView>,
        skipped: Skipped,
    },
    Cancelled,
}

/// Folders chosen for Duplicates, separate from the other tools' selections.
#[derive(Default)]
pub struct DuplicateState {
    /// The folders and their version, bumped whenever they change.
    folders: Mutex<(Vec<PathBuf>, u64)>,
    picking: AtomicBool,
    /// Set, and read, only while `folders` is locked, so a new choice never overlaps a scan.
    running: AtomicBool,
    /// The page's ID of the scan to stop; a Stop sent before the scan starts still counts.
    cancel_run: AtomicU64,
    /// The groups the last finished scan found, for [`recycle_duplicates`].
    results: Mutex<Option<Results>>,
}

/// What a finished scan found, kept in Rust with full paths.
struct Results {
    /// The page's ID of the scan.
    run: u64,
    groups: Vec<Group>,
    /// Which files of each group were moved to the Recycle Bin since.
    gone: Vec<Vec<bool>>,
}

impl DuplicateState {
    fn replace(&self, folders: Vec<PathBuf>) -> Result<u64, String> {
        let mut chosen = self
            .folders
            .lock()
            .map_err(|_| "The folders could not be updated.")?;
        if self.running.load(Ordering::Acquire) {
            return Err(RUNNING.into());
        }
        let version = chosen.1.wrapping_add(1);
        *chosen = (folders, version);
        self.keep_results(None);
        Ok(version)
    }

    /// Replaces the results kept from the last scan.
    fn keep_results(&self, results: Option<Results>) {
        if let Ok(mut kept) = self.results.lock() {
            *kept = results;
        }
    }

    /// Whether the page asked to stop `run`. Zero is never a run.
    fn stopped(&self, run: u64) -> bool {
        run != 0 && self.cancel_run.load(Ordering::Acquire) == run
    }
}

#[cfg(windows)]
fn attributes(meta: &Metadata) -> u32 {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes()
}

#[cfg(not(windows))]
fn attributes(_meta: &Metadata) -> u32 {
    0
}

/// Whether `path` is inside `folder` or is it, comparing names without regard to case.
fn inside(path: &Path, folder: &Path) -> bool {
    let mut parts = path.components();
    folder.components().all(|part| {
        parts
            .next()
            .is_some_and(|other| part.as_os_str().eq_ignore_ascii_case(other.as_os_str()))
    })
}

/// The folders to scan: each one once, and none inside another.
fn outermost(folders: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut kept: Vec<PathBuf> = Vec::new();
    for folder in folders {
        if kept.iter().any(|other| inside(&folder, other)) {
            continue;
        }
        kept.retain(|other| !inside(other, &folder));
        kept.push(folder);
    }
    kept
}

/// Why a folder or file is left out, before anything in it is read.
#[derive(Debug, PartialEq, Eq)]
enum Skip {
    Link,
    System,
    OnlineOnly,
    Unreadable,
}

impl Skipped {
    fn add(&mut self, skip: Skip) {
        match skip {
            Skip::Link => self.links += 1,
            Skip::System => self.system += 1,
            Skip::OnlineOnly => self.online_only += 1,
            Skip::Unreadable => self.unreadable += 1,
        }
    }
}

/// Why `meta` keeps a folder from being listed, if it does.
fn folder_skip(meta: &Metadata) -> Option<Skip> {
    if meta.file_type().is_symlink() {
        Some(Skip::Link)
    } else if !meta.is_dir() {
        Some(Skip::Unreadable)
    } else {
        marked(meta)
    }
}

/// [`folder_skip`] for the folder at `dir`. A drive's root folder is marked as a system
/// folder; it may be scanned all the same, and the system folders in it are still left out.
fn folder_skip_at(dir: &Path, meta: &Metadata) -> Option<Skip> {
    match folder_skip(meta) {
        Some(Skip::System) if dir.parent().is_none() => {
            checksum::is_online_only(attributes(meta)).then_some(Skip::OnlineOnly)
        }
        skip => skip,
    }
}

/// Whether `meta` marks a file or folder as a system one, or as only online.
fn marked(meta: &Metadata) -> Option<Skip> {
    let attributes = attributes(meta);
    if attributes & SYSTEM != 0 {
        Some(Skip::System)
    } else if checksum::is_online_only(attributes) {
        Some(Skip::OnlineOnly)
    } else {
        None
    }
}

/// Whether `path`, or any folder above it, is now a system file or folder or only online,
/// as [`scannable`] judges a chosen folder, or is in the Windows folder. A drive's root
/// folder is marked as system; it doesn't count. Looked at from the drive down; callers
/// first make sure every folder above `path` is a plain local folder, so no link is
/// followed.
fn left_out(path: &Path) -> Option<Skip> {
    if in_windows_folder(path) {
        return Some(Skip::System);
    }
    let mut chain: Vec<&Path> = path
        .ancestors()
        .filter(|above| above.parent().is_some())
        .collect();
    chain.reverse();
    chain
        .into_iter()
        .find_map(|above| fs::symlink_metadata(above).ok().as_ref().and_then(marked))
}

/// Whether `path` is the Windows folder or inside it.
fn in_windows_folder(path: &Path) -> bool {
    std::env::var_os("SystemRoot").is_some_and(|windows| inside(path, Path::new(&windows)))
}

/// Whether `folder` may be scanned: a plain folder on a local drive, reached through no
/// link, and neither it nor any folder above it a system folder or only online.
fn scannable(folder: &Path) -> Result<(), Skip> {
    let checked =
        inputs::classify_any_file(&[folder.to_path_buf()]).map_err(|_| Skip::Unreadable)?;
    if checked.skipped.folders != 1 {
        return Err(if checked.skipped.links + checked.skipped.not_local > 0 {
            Skip::Link
        } else {
            Skip::Unreadable
        });
    }
    let meta = fs::symlink_metadata(folder).map_err(|_| Skip::Unreadable)?;
    if let Some(skip) = folder_skip_at(folder, &meta).or_else(|| left_out(folder)) {
        return Err(skip);
    }
    Ok(())
}

/// Opens `dir` for listing and returns it if it is still a plain folder. Until the handle
/// closes, nobody can move, rename or delete the folder, or put a link in its place by
/// moving it: it is opened for reading and does not share deletion. A link at `dir` is
/// opened as the link, and refused.
fn open_folder(dir: &Path) -> Result<File, Skip> {
    // Looked at without opening it for reading first, so a folder that became a link, a
    // system folder or only online since it was listed is never opened.
    let before = fs::symlink_metadata(dir).map_err(|_| Skip::Unreadable)?;
    if let Some(skip) = folder_skip_at(dir, &before) {
        return Err(skip);
    }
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
    let held = options.open(dir).map_err(|_| Skip::Unreadable)?;
    match folder_skip_at(dir, &held.metadata().map_err(|_| Skip::Unreadable)?) {
        Some(skip) => Err(skip),
        None => Ok(held),
    }
}

/// One folder's listing.
#[derive(Default)]
struct Listing {
    files: Vec<Found>,
    subfolders: Vec<PathBuf>,
    skipped: Skipped,
    /// The limit was reached in this folder.
    full: bool,
}

/// Lists `dir`, which `held` holds open, from the listing alone: no file is opened and no
/// link is followed. `room` is how many more files and folders may be kept. `None` if
/// cancelled.
fn list_folder(
    dir: &Path,
    held: &File,
    root: usize,
    room: usize,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(usize),
) -> Option<Listing> {
    let mut listing = Listing::default();
    let Ok(entries) = fs::read_dir(dir) else {
        listing.skipped.unreadable += 1;
        return Some(listing);
    };
    for entry in entries {
        if cancelled() {
            return None;
        }
        progress(listing.files.len());
        // On Windows this comes from the listing itself and does not follow links.
        let Ok((path, meta)) = entry.and_then(|entry| Ok((entry.path(), entry.metadata()?))) else {
            listing.skipped.unreadable += 1;
            continue;
        };
        let kept = listing.files.len() + listing.subfolders.len();
        if meta.is_dir() || meta.file_type().is_symlink() {
            match folder_skip(&meta) {
                _ if in_windows_folder(&path) => listing.skipped.system += 1,
                Some(skip) => listing.skipped.add(skip),
                None if kept == room => {
                    listing.full = true;
                    break;
                }
                None => listing.subfolders.push(path),
            }
            continue;
        }
        let attributes = attributes(&meta);
        if attributes & SYSTEM != 0 {
            listing.skipped.system += 1;
        } else if checksum::is_online_only(attributes) {
            listing.skipped.online_only += 1;
        } else if !meta.is_file() {
            listing.skipped.unreadable += 1;
        } else if meta.len() == 0 {
            listing.skipped.empty += 1;
        } else if kept == room {
            listing.full = true;
            break;
        } else {
            listing.files.push(Found {
                path,
                root,
                size: meta.len(),
                modified: meta.modified().ok(),
            });
        }
    }
    // What was listed counts only if the folder is still the one that was opened.
    let still = held
        .metadata()
        .map_err(|_| Skip::Unreadable)
        .and_then(|meta| folder_skip_at(dir, &meta).map_or(Ok(()), Err));
    if let Err(skip) = still {
        let mut dropped = Listing::default();
        dropped.skipped.add(skip);
        return Some(dropped);
    }
    Some(listing)
}

/// Lists the plain files below `roots`, depth first. Every folder is opened before it is
/// listed and stays open until everything below it is done. An open folder can't be moved
/// or deleted, and nor can any folder above it, and a folder with anything in it can't
/// become a junction, so each path listed leads where the listing found it. `None` if
/// cancelled.
fn list(
    roots: &[PathBuf],
    cancelled: &dyn Fn() -> bool,
    listed: &mut dyn FnMut(usize),
    skipped: &mut Skipped,
) -> Option<Vec<Found>> {
    list_within(roots, MAX_LISTED, cancelled, listed, skipped)
}

/// [`list`], keeping at most `limit` files and folders.
fn list_within(
    roots: &[PathBuf],
    limit: usize,
    cancelled: &dyn Fn() -> bool,
    listed: &mut dyn FnMut(usize),
    skipped: &mut Skipped,
) -> Option<Vec<Found>> {
    let mut found: Vec<Found> = Vec::new();
    // Folders kept to be listed so far, waiting or done.
    let mut folders = 0;
    let mut last = Instant::now();
    let mut progress = |count: usize| {
        if last.elapsed() >= PROGRESS_EVERY {
            last = Instant::now();
            listed(count);
        }
    };
    for (root, folder) in roots.iter().enumerate() {
        if cancelled() {
            return None;
        }
        if let Err(skip) = scannable(folder) {
            skipped.add(skip);
            continue;
        }
        // Each frame is an open folder and its subfolders still to list.
        let mut frames: Vec<(File, Vec<PathBuf>)> = Vec::new();
        let mut next = Some(folder.clone());
        loop {
            let dir = match next.take() {
                Some(dir) => dir,
                None => match frames.last_mut() {
                    None => break,
                    Some((_, pending)) => match pending.pop() {
                        Some(dir) => dir,
                        None => {
                            frames.pop();
                            continue;
                        }
                    },
                },
            };
            if cancelled() {
                return None;
            }
            progress(found.len());
            let held = match open_folder(&dir) {
                Ok(held) => held,
                Err(skip) => {
                    skipped.add(skip);
                    continue;
                }
            };
            // The chosen folder is checked again now that it, and so every folder above it, is held.
            if frames.is_empty()
                && let Err(skip) = scannable(&dir)
            {
                skipped.add(skip);
                break;
            }
            let base = found.len();
            let mut listing = list_folder(
                &dir,
                &held,
                root,
                limit - base - folders,
                cancelled,
                &mut |count| progress(base + count),
            )?;
            skipped.links += listing.skipped.links;
            skipped.system += listing.skipped.system;
            skipped.online_only += listing.skipped.online_only;
            skipped.unreadable += listing.skipped.unreadable;
            skipped.empty += listing.skipped.empty;
            found.append(&mut listing.files);
            folders += listing.subfolders.len();
            if listing.full {
                skipped.too_many = true;
                return Some(found);
            }
            // Later subfolders are listed first, as a stack does; the order doesn't matter.
            frames.push((held, listing.subfolders));
        }
    }
    Some(found)
}

/// Whether `file` still has the size and date it was listed with.
fn unchanged(file: &Found) -> bool {
    fs::symlink_metadata(&file.path)
        .is_ok_and(|meta| meta.len() == file.size && meta.modified().ok() == file.modified)
}

/// Groups `found` by size, then by SHA-256, reading only files that share a size with
/// another. `None` if cancelled.
fn compare(
    found: Vec<Found>,
    cancelled: &dyn Fn() -> bool,
    send: &mut dyn FnMut(ScanUpdate),
    skipped: &mut Skipped,
) -> Option<Vec<Group>> {
    let files = found.len();
    let mut by_size: HashMap<u64, Vec<Found>> = HashMap::new();
    for file in found {
        by_size.entry(file.size).or_default().push(file);
    }
    let mut sets: Vec<Vec<Found>> = by_size.into_values().filter(|set| set.len() > 1).collect();
    let mut last = Instant::now();
    // Largest first, so the most space is found early.
    sets.sort_by_key(|set| std::cmp::Reverse(set[0].size));
    send(ScanUpdate::Comparing {
        files,
        to_compare: sets.iter().map(Vec::len).sum(),
        total_bytes: sets.iter().flatten().map(|file| file.size).sum(),
    });
    let mut groups = Vec::new();
    let mut done = 0u64;
    for set in sets {
        let size = set[0].size;
        let mut by_hash: HashMap<String, Vec<Found>> = HashMap::new();
        // A file counts once however many of its hard links were listed, judged by the
        // handle each path is read through: the first link that can be read stands for it.
        let mut read = HashSet::new();
        for file in set {
            if cancelled() {
                return None;
            }
            if last.elapsed() >= PROGRESS_EVERY {
                last = Instant::now();
                send(ScanUpdate::Progress { done_bytes: done });
            }
            // Every folder above the file is checked for links from the drive down before
            // anything at or below one of them is looked at.
            let checked = checksum::still_local(&file.path);
            // Marked as system or only online since it was listed, or a folder above it:
            // left alone, unread.
            if let Some(skip) = checked.as_ref().ok().and_then(|()| left_out(&file.path)) {
                skipped.add(skip);
                done += size;
                continue;
            }
            let result = checked.and_then(|()| {
                checksum::hash_file(&file.path, cancelled, &mut |read| {
                    if last.elapsed() >= PROGRESS_EVERY {
                        last = Instant::now();
                        send(ScanUpdate::Progress {
                            done_bytes: done + read.min(size),
                        });
                    }
                })
            });
            done += size;
            match result {
                Ok(hashed) if hashed.attributes & SYSTEM != 0 => skipped.system += 1,
                // A file that changed since it was listed may not have this size any more.
                Ok(_) if !unchanged(&file) => skipped.changed += 1,
                Ok(hashed) if hashed.id.is_some_and(|id| !read.insert(id)) => {
                    skipped.hard_links += 1;
                }
                Ok(hashed) => by_hash.entry(hashed.sha256).or_default().push(file),
                Err(HashError::Changed | HashError::NotAFile | HashError::Missing) => {
                    skipped.changed += 1;
                }
                Err(HashError::Cancelled) => return None,
                Err(HashError::OnlineOnly) => skipped.online_only += 1,
                Err(HashError::Linked) => skipped.links += 1,
                Err(HashError::InUse | HashError::Unreadable) => skipped.unreadable += 1,
            }
        }
        for (sha256, mut files) in by_hash {
            if files.len() > 1 {
                files.sort_by(|a, b| a.path.cmp(&b.path));
                groups.push(Group {
                    sha256,
                    size,
                    files,
                });
            }
        }
    }
    let wasted = |group: &Group| group.size * (group.files.len() as u64 - 1);
    groups.sort_by(|a, b| {
        wasted(b)
            .cmp(&wasted(a))
            .then_with(|| a.files[0].path.cmp(&b.files[0].path))
    });
    Some(groups)
}

/// How the page names a chosen folder: its own name, or "C drive" for a drive's root
/// folder, which has none. Never a full path.
fn label(folder: &Path) -> String {
    use std::path::{Component, Prefix};
    if let Some(name) = folder.file_name() {
        return name.to_string_lossy().into_owned();
    }
    match folder.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                format!("{} drive", char::from(letter.to_ascii_uppercase()))
            }
            _ => "Folder".into(),
        },
        _ => "Folder".into(),
    }
}

/// How the page names a file: its chosen folder's [`label`], then the path below it.
fn shown(roots: &[PathBuf], file: &Found) -> String {
    let root = &roots[file.root];
    // Every file is found below its chosen folder; the file name alone is the fallback.
    let below = file
        .path
        .strip_prefix(root)
        .unwrap_or_else(|_| Path::new(file.path.file_name().unwrap_or_default()));
    Path::new(&label(root))
        .join(below)
        .to_string_lossy()
        .into_owned()
}

fn view(roots: &[PathBuf], group: &Group) -> GroupView {
    GroupView {
        size: group.size,
        sha256: group.sha256.clone(),
        files: group
            .files
            .iter()
            .map(|file| FileView {
                name: shown(roots, file),
                path_length: file.path.to_string_lossy().chars().count(),
                modified: file
                    .modified
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .and_then(|since| u64::try_from(since.as_millis()).ok()),
            })
            .collect(),
    }
}

/// Lists and compares `roots`, reporting to `send`, and ends with Done or Cancelled. Returns
/// the groups sent with Done.
fn scan(
    roots: &[PathBuf],
    cancelled: &dyn Fn() -> bool,
    send: &mut dyn FnMut(ScanUpdate),
) -> Option<Vec<Group>> {
    let mut skipped = Skipped::default();
    let found = list(
        roots,
        cancelled,
        &mut |files| send(ScanUpdate::Listing { files }),
        &mut skipped,
    );
    let groups = found.and_then(|found| compare(found, cancelled, send, &mut skipped));
    send(match &groups {
        Some(groups) => ScanUpdate::Done {
            groups: groups.iter().map(|group| view(roots, group)).collect(),
            skipped,
        },
        None => ScanUpdate::Cancelled,
    });
    groups
}

/// The folder dialog's result.
#[derive(serde::Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum FolderPick {
    Chosen {
        names: Vec<String>,
        /// Folders left out: not on a local drive, reached through a link, or system folders.
        skipped: usize,
        /// Sent back to scan exactly these folders.
        version: u64,
    },
    Cancelled,
}

/// Opens the folder dialog and replaces the Duplicates folders with the local ones chosen.
#[tauri::command]
pub async fn choose_duplicate_folders(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, DuplicateState>,
) -> Result<FolderPick, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Duplicates are only available in the main window.".into());
    }
    if state.running.load(Ordering::Acquire) {
        return Err(RUNNING.into());
    }
    let _picking = claim(&state.picking).ok_or("The folder dialog is already open.")?;
    let parent = window.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        let picked = parent
            .dialog()
            .file()
            .set_parent(&parent)
            .set_title("Choose folders to scan for duplicates")
            .blocking_pick_folders()
            .filter(|folders| !folders.is_empty())?;
        if picked.len() > MAX_FOLDERS {
            return Some(Err(format!(
                "You can scan up to {MAX_FOLDERS} folders at a time."
            )));
        }
        let offered = picked.len();
        let local: Vec<PathBuf> = picked
            .into_iter()
            .filter_map(|folder| folder.into_path().ok())
            .filter(|folder| scannable(folder).is_ok())
            .collect();
        Some(Ok((offered - local.len(), outermost(local))))
    })
    .await
    .map_err(|_| "The folder dialog could not be opened.".to_string())?;
    let (skipped, folders) = match picked {
        None => return Ok(FolderPick::Cancelled),
        Some(result) => result?,
    };
    if folders.is_empty() {
        return Err("None of these folders can be scanned: each must be on a local drive, not reached through a link, and not a system folder.".into());
    }
    let names = folders.iter().map(|folder| label(folder)).collect();
    let version = state.replace(folders)?;
    Ok(FolderPick::Chosen {
        names,
        skipped,
        version,
    })
}

/// Scans the folders of version `version` off the event loop. Updates go to `channel`;
/// [`cancel_duplicates`] with the same nonzero `run` stops it.
#[tauri::command]
pub async fn scan_duplicates(
    window: tauri::WebviewWindow,
    version: u64,
    run: u64,
    channel: Channel<ScanUpdate>,
) -> Result<(), String> {
    if window.label() != MAIN_WINDOW {
        return Err("Duplicates are only available in the main window.".into());
    }
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<DuplicateState>();
        let (folders, _running) = {
            let chosen = state
                .folders
                .lock()
                .map_err(|_| "The folders could not be read.")?;
            if chosen.1 != version {
                return Err("The chosen folders changed. Scan again.");
            }
            let running = claim(&state.running).ok_or(RUNNING)?;
            (chosen.0.clone(), running)
        };
        state.keep_results(None);
        let groups = scan(&folders, &|| state.stopped(run), &mut |update| {
            let _ = channel.send(update);
        });
        state.keep_results(groups.map(|groups| {
            Results {
                run,
                gone: groups
                    .iter()
                    .map(|group| vec![false; group.files.len()])
                    .collect(),
                groups,
            }
        }));
        Ok(())
    })
    .await
    .map_err(|_| "The scan could not be run.".to_string())?
    .map_err(str::to_string)
}

/// Stops scan `run` soon, or as soon as it starts.
#[tauri::command]
pub fn cancel_duplicates(run: u64, state: tauri::State<'_, DuplicateState>) {
    state.cancel_run.store(run, Ordering::Release);
}

/// A file of the last scan's results, by its place in them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Deserialize)]
pub struct Chosen {
    group: usize,
    file: usize,
}

/// Where chosen files go: the Recycle Bin, or a stand-in in tests.
struct Bin<'a> {
    /// Moves a file away; says where it went, when known.
    move_away: &'a mut dyn FnMut(&Path) -> Result<Option<PathBuf>, RecycleError>,
    /// Puts a file moved away back where it was, if nothing has taken its place.
    put_back: &'a mut dyn FnMut(&Path, &Path) -> bool,
}

/// What happened to one chosen file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Moved {
    /// Moved to the Recycle Bin.
    Recycled,
    /// Left in place: it changed, moved or was marked as a system file or only online
    /// since the scan, so it may no longer be a copy.
    Changed,
    /// Left in place: none of the copies kept is as it was at the scan any more.
    NoCopyLeft,
    /// Left in place: Windows would have deleted it permanently.
    NoRecycleBin,
    /// Left in place: it could not be moved.
    Failed,
    /// Moved to the Recycle Bin, but Windows didn't say where, so it could not be checked
    /// there. It can be restored from the Recycle Bin.
    Unchecked,
    /// In the Recycle Bin, but not a copy: another file took its place just before the move,
    /// and it could not be put back. It needs restoring from the Recycle Bin.
    PutBackFailed,
}

/// Whether `file` still looks as the scan found it: on a local drive below no link, neither
/// a system file nor only online, nor in such a folder, and with the size and date it had.
fn as_scanned(file: &Found) -> bool {
    checksum::still_local(&file.path).is_ok() && left_out(&file.path).is_none() && unchanged(file)
}

/// Reads `file` again: if it looks as the scan found it and still has the content `sha256`,
/// the handle it was read through, which keeps it so until it closes.
fn same_content(file: &Found, sha256: &str) -> Option<std::fs::File> {
    if !as_scanned(file) {
        return None;
    }
    let (hashed, held) = checksum::hash_held(&file.path, &|| false, &mut |_| {}).ok()?;
    (hashed.sha256 == sha256 && hashed.attributes & SYSTEM == 0 && unchanged(file)).then_some(held)
}

/// Whether the file at `path` has the content `sha256`.
fn has_content(path: &Path, sha256: &str) -> bool {
    checksum::sha256_file(path, &|| false, &mut |_| {}).is_ok_and(|found| found == sha256)
}

/// Moves the `chosen` files of `results` to `bin`, keeping at least one copy of each group:
/// a request that would leave a group with none is refused whole, before anything moves.
///
/// Before a group's first chosen file moves, one of its kept copies is read again and must
/// still have the group's content; it is then held open, so nobody can change, rename or
/// delete it until the request is done. Each chosen file is read again and must have that
/// content too. What lands in the Recycle Bin is read once more: if it isn't a copy (the
/// file was swapped at the last moment), it is put back, or reported as needing restoring
/// when it can't be; if Windows doesn't say where it landed, it is reported as unchecked
/// rather than recycled. Answers in the order of `chosen`.
fn recycle_chosen(
    results: &mut Results,
    chosen: &[Chosen],
    bin: Bin,
) -> Result<Vec<Moved>, &'static str> {
    let mut seen = HashSet::new();
    for pick in chosen {
        let gone = results
            .gone
            .get(pick.group)
            .and_then(|group| group.get(pick.file))
            .ok_or("These results are out of date. Scan again.")?;
        if *gone || !seen.insert(*pick) {
            return Err("These results are out of date. Scan again.");
        }
    }
    // The copies of each group concerned that stay where they are.
    let mut kept: HashMap<usize, Vec<usize>> = HashMap::new();
    for pick in chosen {
        kept.entry(pick.group).or_insert_with(|| {
            (0..results.groups[pick.group].files.len())
                .filter(|&file| {
                    !results.gone[pick.group][file]
                        && !seen.contains(&Chosen {
                            group: pick.group,
                            file,
                        })
                })
                .collect()
        });
    }
    if kept.values().any(Vec::is_empty) {
        return Err("Keep at least one copy in each group.");
    }
    // A kept copy of each group, read again and held until every move is done.
    let mut held: HashMap<usize, Option<std::fs::File>> = HashMap::new();
    let mut moved = Vec::with_capacity(chosen.len());
    for pick in chosen {
        let group = &results.groups[pick.group];
        let intact = held
            .entry(pick.group)
            .or_insert_with(|| {
                kept[&pick.group]
                    .iter()
                    .find_map(|&file| same_content(&group.files[file], &group.sha256))
            })
            .is_some();
        let file = &group.files[pick.file];
        moved.push(if !intact {
            Moved::NoCopyLeft
        } else if same_content(file, &group.sha256).is_none() {
            Moved::Changed
        } else {
            match (bin.move_away)(&file.path) {
                Ok(Some(recycled)) if !has_content(&recycled, &group.sha256) => {
                    // Not a copy: put back where it was. If that fails, as when something
                    // has taken its place, it stays in the Recycle Bin and is reported so.
                    if (bin.put_back)(&recycled, &file.path) {
                        Moved::Changed
                    } else {
                        results.gone[pick.group][pick.file] = true;
                        Moved::PutBackFailed
                    }
                }
                Ok(Some(_)) => {
                    results.gone[pick.group][pick.file] = true;
                    Moved::Recycled
                }
                Ok(None) => {
                    results.gone[pick.group][pick.file] = true;
                    Moved::Unchecked
                }
                Err(RecycleError::NoRecycleBin) => Moved::NoRecycleBin,
                Err(RecycleError::Failed) => Moved::Failed,
            }
        });
    }
    Ok(moved)
}

/// Moves the `files` chosen from the results of scan `run` to the Recycle Bin, never
/// deleting any permanently, and keeping at least one copy of each group. Answers for each
/// file, in order.
#[tauri::command]
pub async fn recycle_duplicates(
    window: tauri::WebviewWindow,
    run: u64,
    files: Vec<Chosen>,
) -> Result<Vec<Moved>, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Duplicates are only available in the main window.".into());
    }
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<DuplicateState>();
        // Claimed as a scan is, so no scan or new choice of folders overlaps the moves.
        let _running = {
            let _chosen = state
                .folders
                .lock()
                .map_err(|_| "The folders could not be read.")?;
            claim(&state.running).ok_or(RUNNING)?
        };
        let mut kept = state
            .results
            .lock()
            .map_err(|_| "The results could not be read.")?;
        let results = kept
            .as_mut()
            .filter(|results| results.run == run)
            .ok_or("These results are out of date. Scan again.")?;
        recycle_chosen(
            results,
            &files,
            Bin {
                move_away: &mut |path| recycle::to_recycle_bin(path),
                put_back: &mut |recycled, original| recycle::put_back(recycled, original),
            },
        )
    })
    .await
    .map_err(|_| "The copies could not be moved.".to_string())?
    .map_err(str::to_string)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    const HELLO: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    /// A temporary folder that this test run created exclusively, and so may remove.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos());
            for _ in 0..64 {
                let dir = std::env::temp_dir().join(format!(
                    "convertit-duplicates-{name}-{}-{nanos}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                // create_dir fails if the folder exists, so an existing folder is never adopted.
                match fs::create_dir(&dir) {
                    Ok(()) => return Self(dir),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("create temp dir: {error}"),
                }
            }
            panic!("no unused temp dir name");
        }

        /// Writes `content` at `name`, making its folders.
        fn file(&self, name: &str, content: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            path
        }

        /// The name the page shows for `name`.
        fn shown(&self, name: &str) -> String {
            Path::new(self.0.file_name().unwrap())
                .join(name)
                .to_string_lossy()
                .into_owned()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn set_attributes(path: &Path, add: u32) {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::SetFileAttributesW;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let now = attributes(&fs::symlink_metadata(path).unwrap());
        // SAFETY: `wide` is a NUL-terminated path that outlives the call.
        assert_ne!(unsafe { SetFileAttributesW(wide.as_ptr(), now | add) }, 0);
    }

    fn junction(link: &Path, target: &Path) {
        // Junctions need no special rights, unlike symbolic links.
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(made.status.success(), "mklink /J failed");
    }

    /// Scans `roots` and returns the groups and what was skipped.
    fn scanned(roots: &[PathBuf]) -> (Vec<GroupView>, Skipped) {
        let mut done = None;
        scan(roots, &|| false, &mut |update| {
            if let ScanUpdate::Done { groups, skipped } = update {
                done = Some((groups, skipped));
            }
        });
        done.expect("the scan finished")
    }

    fn names(group: &GroupView) -> Vec<&str> {
        group.files.iter().map(|file| file.name.as_str()).collect()
    }

    /// The page keeps the copy with the shortest full path, which its names can't tell: they
    /// leave out the folders above the chosen ones.
    #[test]
    fn each_copy_says_how_long_its_full_path_is() {
        let tmp = TempDir::new("path-length");
        let deep = tmp.file(r"a very long folder name\x\a.txt", "same");
        let shallow = tmp.file(r"Archive\a.txt", "same");
        let roots = [
            tmp.0.join(r"a very long folder name\x"),
            tmp.0.join("Archive"),
        ];
        let (groups, _) = scanned(&roots);
        let mut lengths: Vec<(&str, usize)> = groups[0]
            .files
            .iter()
            .map(|file| (file.name.as_str(), file.path_length))
            .collect();
        lengths.sort();
        let length = |path: &Path| path.to_string_lossy().chars().count();
        assert_eq!(
            lengths,
            [
                (r"Archive\a.txt", length(&shallow)),
                (r"x\a.txt", length(&deep))
            ]
        );
        // The shorter name has the longer path.
        assert!(lengths[1].1 > lengths[0].1);
    }

    #[test]
    fn files_with_the_same_content_are_grouped_whatever_their_names() {
        let tmp = TempDir::new("content");
        tmp.file(r"a\x.txt", "hello");
        tmp.file(r"b\c\y.bin", "hello");
        // Same size, other content; and a size of its own.
        tmp.file("near.txt", "hellp");
        tmp.file("other.txt", "something longer");
        tmp.file("empty1.txt", "");
        tmp.file(r"a\empty2.txt", "");
        let big = "0123456789".repeat(100_000);
        tmp.file("big.dat", &big);
        tmp.file(r"b\big copy.dat", &big);
        tmp.file(r"b\big copy 2.dat", &big);

        let (groups, skipped) = scanned(std::slice::from_ref(&tmp.0));
        assert_eq!(groups.len(), 2);
        // The most space first: two extra copies of 1 MB.
        assert_eq!(groups[0].size, 1_000_000);
        assert_eq!(
            names(&groups[0]),
            [
                tmp.shown(r"b\big copy 2.dat"),
                tmp.shown(r"b\big copy.dat"),
                tmp.shown("big.dat")
            ]
        );
        assert_eq!(groups[1].sha256, HELLO);
        assert_eq!(
            names(&groups[1]),
            [tmp.shown(r"a\x.txt"), tmp.shown(r"b\c\y.bin")]
        );
        assert!(groups[1].files.iter().all(|file| file.modified.is_some()));
        assert_eq!(
            skipped,
            Skipped {
                empty: 2,
                ..Skipped::default()
            }
        );
    }

    #[test]
    fn a_file_reached_through_two_hard_links_is_not_its_own_duplicate() {
        let tmp = TempDir::new("hardlink");
        let original = tmp.file("original.txt", "hello");
        fs::hard_link(&original, tmp.0.join("linked.txt")).unwrap();
        let (groups, skipped) = scanned(std::slice::from_ref(&tmp.0));
        assert!(groups.is_empty());
        assert_eq!(skipped.hard_links, 1);

        tmp.file("copy.txt", "hello");
        let (groups, skipped) = scanned(std::slice::from_ref(&tmp.0));
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].files.len(), 2);
        assert!(names(&groups[0]).contains(&tmp.shown("copy.txt").as_str()));
        assert_eq!(skipped.hard_links, 1);
    }

    #[test]
    fn links_system_folders_and_online_only_files_are_left_alone() {
        let tmp = TempDir::new("skipped");
        let elsewhere = TempDir::new("elsewhere");
        tmp.file("kept.txt", "hello");
        elsewhere.file("copy.txt", "hello");
        junction(&tmp.0.join("linked"), &elsewhere.0);
        let system = tmp.0.join("system");
        tmp.file(r"system\copy.txt", "hello");
        set_attributes(&system, SYSTEM);
        // FILE_ATTRIBUTE_OFFLINE, as OneDrive marks a file that is only online.
        set_attributes(&tmp.file("online.txt", "hello"), 0x1000);

        let (groups, skipped) = scanned(std::slice::from_ref(&tmp.0));
        assert!(groups.is_empty(), "{groups:?}");
        assert_eq!(
            skipped,
            Skipped {
                links: 1,
                system: 1,
                online_only: 1,
                ..Skipped::default()
            }
        );
    }

    #[test]
    fn a_folder_inside_another_chosen_one_is_scanned_once() {
        let tmp = TempDir::new("overlap");
        tmp.file(r"a\x.txt", "hello");
        tmp.file(r"a\y.txt", "hello");
        let inner = PathBuf::from(tmp.0.to_string_lossy().to_uppercase()).join("a");
        let roots = outermost(vec![inner, tmp.0.clone(), tmp.0.clone()]);
        assert_eq!(roots, std::slice::from_ref(&tmp.0));
        let (groups, skipped) = scanned(&roots);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].files.len(), 2);
        assert_eq!(skipped, Skipped::default());
    }

    #[test]
    fn a_file_that_changes_after_it_was_listed_is_left_out() {
        let tmp = TempDir::new("changed");
        tmp.file("x.txt", "hello");
        let changing = tmp.file("y.txt", "hello");
        let mut skipped = Skipped::default();
        let found = list(
            std::slice::from_ref(&tmp.0),
            &|| false,
            &mut |_| {},
            &mut skipped,
        )
        .unwrap();
        assert_eq!(found.len(), 2);
        // Longer now, so its listed size no longer holds.
        fs::write(&changing, "hello again").unwrap();
        let groups = compare(found, &|| false, &mut |_| {}, &mut skipped).unwrap();
        assert!(groups.is_empty());
        assert_eq!(skipped.changed, 1);
    }

    #[test]
    fn a_stopped_scan_reports_nothing_found() {
        let tmp = TempDir::new("stopped");
        tmp.file("x.txt", "hello");
        tmp.file("y.txt", "hello");
        let mut updates = Vec::new();
        scan(std::slice::from_ref(&tmp.0), &|| true, &mut |update| {
            updates.push(update)
        });
        assert!(matches!(updates.as_slice(), [ScanUpdate::Cancelled]));
    }

    #[test]
    fn a_chosen_system_folder_or_one_inside_it_is_not_scanned() {
        let tmp = TempDir::new("system-root");
        tmp.file(r"system\x.txt", "hello");
        tmp.file(r"system\inner\y.txt", "hello");
        tmp.file(r"system\inner\z.txt", "hello");
        set_attributes(&tmp.0.join("system"), SYSTEM);
        for chosen in [tmp.0.join("system"), tmp.0.join(r"system\inner")] {
            assert_eq!(scannable(&chosen), Err(Skip::System));
            let (groups, skipped) = scanned(std::slice::from_ref(&chosen));
            assert!(groups.is_empty());
            assert_eq!(
                skipped,
                Skipped {
                    system: 1,
                    ..Skipped::default()
                }
            );
        }
        assert_eq!(scannable(&tmp.0), Ok(()));
    }

    #[test]
    fn a_folder_is_held_while_it_is_listed_and_a_link_is_never_opened_as_one() {
        let tmp = TempDir::new("held");
        let elsewhere = TempDir::new("held-elsewhere");
        let folder = tmp.0.join("folder");
        fs::create_dir(&folder).unwrap();
        junction(&tmp.0.join("linked"), &elsewhere.0);
        assert_eq!(open_folder(&tmp.0.join("linked")).err(), Some(Skip::Link));
        let held = open_folder(&folder).unwrap();
        // Moving it away, to put a junction in its place, is refused while it is held.
        assert!(fs::rename(&folder, tmp.0.join("moved")).is_err());
        drop(held);
        fs::rename(&folder, tmp.0.join("moved")).unwrap();
    }

    #[test]
    fn stop_is_noticed_between_files_of_one_large_folder() {
        let tmp = TempDir::new("flat");
        for n in 0..50 {
            tmp.file(&format!("{n}.txt"), "hello");
        }
        let asked = std::cell::Cell::new(0);
        let cancelled = || {
            asked.set(asked.get() + 1);
            asked.get() > 3
        };
        let mut skipped = Skipped::default();
        let listed = list(
            std::slice::from_ref(&tmp.0),
            &cancelled,
            &mut |_| {},
            &mut skipped,
        );
        assert!(listed.is_none());
        assert_eq!(asked.get(), 4);

        // And between the files compared, long before all 50 are read.
        let found = list(
            std::slice::from_ref(&tmp.0),
            &|| false,
            &mut |_| {},
            &mut skipped,
        )
        .unwrap();
        asked.set(0);
        let mut updates = Vec::new();
        let compared = compare(
            found,
            &cancelled,
            &mut |update| updates.push(update),
            &mut skipped,
        );
        assert!(compared.is_none());
        assert!(asked.get() < 10, "{}", asked.get());
        assert!(
            updates
                .iter()
                .all(|update| !matches!(update, ScanUpdate::Done { .. }))
        );
    }

    #[test]
    fn a_drive_root_is_named_without_a_full_path() {
        let roots = [PathBuf::from(r"C:\"), PathBuf::from(r"\\?\d:\")];
        assert_eq!(label(&roots[0]), "C drive");
        assert_eq!(label(&roots[1]), "D drive");
        assert_eq!(label(Path::new(r"C:\Users\me\Photos")), "Photos");
        let file = |root, path: &str| Found {
            path: PathBuf::from(path),
            root,
            size: 1,
            modified: None,
        };
        assert_eq!(
            shown(&roots, &file(0, r"C:\Users\me\a.txt")),
            r"C drive\Users\me\a.txt"
        );
        assert_eq!(shown(&roots, &file(1, r"\\?\d:\b.txt")), r"D drive\b.txt");
    }

    /// Once a folder is open, neither it nor a folder above it can be moved and replaced by
    /// a junction while what is below it is listed.
    #[test]
    fn a_folder_above_one_being_listed_cannot_be_swapped_for_a_junction() {
        let tmp = TempDir::new("ancestor");
        let elsewhere = TempDir::new("ancestor-elsewhere");
        tmp.file(r"a\b\good.txt", "hello");
        elsewhere.file(r"b\evil.txt", "hello");
        let asked = std::cell::Cell::new(0);
        let moved = std::cell::Cell::new(false);
        // Asked before each folder and each entry: the fifth time, "a" is open and listed.
        let cancelled = || {
            asked.set(asked.get() + 1);
            if asked.get() >= 5 && fs::rename(tmp.0.join("a"), tmp.0.join("moved")).is_ok() {
                junction(&tmp.0.join("a"), &elsewhere.0);
                moved.set(true);
            }
            false
        };
        let mut skipped = Skipped::default();
        let found = list(
            std::slice::from_ref(&tmp.0),
            &cancelled,
            &mut |_| {},
            &mut skipped,
        )
        .unwrap();
        assert!(asked.get() > 5);
        assert!(!moved.get(), "a folder above the one listed was moved");
        let names: Vec<_> = found
            .iter()
            .map(|file| file.path.file_name().unwrap())
            .collect();
        assert_eq!(names, ["good.txt"]);
    }

    /// Two copies with the same size and date, one made a hard link of the other after the
    /// hard-link check: they are still one file.
    #[test]
    fn a_file_made_a_hard_link_after_the_check_is_still_one_file() {
        let tmp = TempDir::new("late-link");
        let x = tmp.file("x.txt", "hello");
        let y = tmp.file("y.txt", "hello");
        let when = fs::metadata(&x).unwrap().modified().unwrap();
        fs::File::options()
            .write(true)
            .open(&y)
            .unwrap()
            .set_modified(when)
            .unwrap();
        let mut skipped = Skipped::default();
        let found = list(
            std::slice::from_ref(&tmp.0),
            &|| false,
            &mut |_| {},
            &mut skipped,
        )
        .unwrap();
        let groups = compare(
            found,
            &|| false,
            &mut |update| {
                if let ScanUpdate::Comparing { .. } = update {
                    fs::remove_file(&y).unwrap();
                    fs::hard_link(&x, &y).unwrap();
                }
            },
            &mut skipped,
        )
        .unwrap();
        assert!(groups.is_empty(), "{groups:?}");
        assert_eq!(skipped.hard_links, 1);
    }

    /// A file, or its folder, marked as system after it was listed is not read.
    #[test]
    fn a_file_marked_as_system_after_listing_is_left_alone() {
        for marked in ["y.txt", "sub"] {
            let tmp = TempDir::new("late-system");
            tmp.file("x.txt", "hello");
            tmp.file(r"sub\y.txt", "hello");
            let mut skipped = Skipped::default();
            let found = list(
                std::slice::from_ref(&tmp.0),
                &|| false,
                &mut |_| {},
                &mut skipped,
            )
            .unwrap();
            let target = if marked == "sub" {
                tmp.0.join("sub")
            } else {
                tmp.0.join(r"sub\y.txt")
            };
            let groups = compare(
                found,
                &|| false,
                &mut |update| {
                    if let ScanUpdate::Comparing { .. } = update {
                        set_attributes(&target, SYSTEM);
                    }
                },
                &mut skipped,
            )
            .unwrap();
            assert!(groups.is_empty(), "{marked}: {groups:?}");
            assert_eq!(skipped.system, 1, "{marked}");
        }
    }

    /// Stop is noticed between folders, even empty ones, and before an empty chosen folder.
    #[test]
    fn stop_is_noticed_between_empty_folders() {
        let tmp = TempDir::new("empty-folders");
        for n in 0..50 {
            fs::create_dir(tmp.0.join(n.to_string())).unwrap();
        }
        let asked = std::cell::Cell::new(0);
        let cancelled = || {
            asked.set(asked.get() + 1);
            asked.get() > 60
        };
        let mut skipped = Skipped::default();
        assert!(
            list(
                std::slice::from_ref(&tmp.0),
                &cancelled,
                &mut |_| {},
                &mut skipped
            )
            .is_none()
        );
        assert_eq!(asked.get(), 61);

        let empty = TempDir::new("empty-root");
        let mut updates = Vec::new();
        scan(std::slice::from_ref(&empty.0), &|| true, &mut |update| {
            updates.push(update)
        });
        assert!(matches!(updates.as_slice(), [ScanUpdate::Cancelled]));
    }

    /// A folder above the chosen one marked as system after listing: nothing below it is read.
    #[test]
    fn a_folder_above_the_chosen_one_marked_as_system_after_listing_is_respected() {
        let tmp = TempDir::new("system-above");
        let chosen = tmp.0.join("chosen");
        tmp.file(r"chosen\x.txt", "hello");
        tmp.file(r"chosen\y.txt", "hello");
        let mut skipped = Skipped::default();
        let found = list(
            std::slice::from_ref(&chosen),
            &|| false,
            &mut |_| {},
            &mut skipped,
        )
        .unwrap();
        let groups = compare(
            found,
            &|| false,
            &mut |update| {
                if let ScanUpdate::Comparing { .. } = update {
                    set_attributes(&tmp.0, SYSTEM);
                }
            },
            &mut skipped,
        )
        .unwrap();
        assert!(groups.is_empty(), "{groups:?}");
        assert_eq!(skipped.system, 2);
    }

    /// Stop is noticed before each file is compared, even files left out unread.
    #[test]
    fn stop_is_noticed_between_files_left_out_unread() {
        for leave_out in ["system", "delete"] {
            let tmp = TempDir::new("stop-unread");
            let files: Vec<_> = (0..20)
                .map(|n| tmp.file(&format!(r"sub\{n}.txt"), "hello"))
                .collect();
            let mut skipped = Skipped::default();
            let found = list(
                std::slice::from_ref(&tmp.0),
                &|| false,
                &mut |_| {},
                &mut skipped,
            )
            .unwrap();
            let stop = std::cell::Cell::new(false);
            let compared = compare(
                found,
                &|| stop.get(),
                &mut |update| {
                    if let ScanUpdate::Comparing { .. } = update {
                        if leave_out == "system" {
                            set_attributes(&tmp.0.join("sub"), SYSTEM);
                        } else {
                            files.iter().for_each(|file| fs::remove_file(file).unwrap());
                        }
                        stop.set(true);
                    }
                },
                &mut skipped,
            );
            assert!(compared.is_none(), "{leave_out}");
        }
    }

    /// A folder above listed files swapped for a junction after listing: nothing is opened
    /// or looked at through it, as the link is found before anything below it. The files
    /// it leads to are marked as system, which would be counted if they were looked at.
    #[test]
    fn a_folder_above_listed_files_swapped_for_a_junction_is_not_followed() {
        let tmp = TempDir::new("swap-before-read");
        let elsewhere = TempDir::new("swap-before-read-target");
        tmp.file(r"sub\a.txt", "hello");
        tmp.file(r"sub\b.txt", "hello");
        for name in ["a.txt", "b.txt"] {
            set_attributes(&elsewhere.file(name, "hello"), SYSTEM);
        }
        let mut skipped = Skipped::default();
        let found = list(
            std::slice::from_ref(&tmp.0),
            &|| false,
            &mut |_| {},
            &mut skipped,
        )
        .unwrap();
        let groups = compare(
            found,
            &|| false,
            &mut |update| {
                if let ScanUpdate::Comparing { .. } = update {
                    fs::rename(tmp.0.join("sub"), tmp.0.join("old")).unwrap();
                    junction(&tmp.0.join("sub"), &elsewhere.0);
                }
            },
            &mut skipped,
        )
        .unwrap();
        assert!(groups.is_empty(), "{groups:?}");
        assert_eq!(skipped.links, 2);
        assert_eq!(skipped.system, 0);
    }

    /// Of two hard links to one file, the one that can be read stands for it: the first
    /// moved away before it is read, the other still pairs with a copy.
    #[test]
    fn a_hard_link_moved_before_reading_leaves_the_other_to_stand_for_the_file() {
        let tmp = TempDir::new("link-gone");
        let first = tmp.file("a.txt", "hello");
        fs::hard_link(&first, tmp.0.join("b.txt")).unwrap();
        tmp.file("c.txt", "hello");
        let mut skipped = Skipped::default();
        let mut found = list(
            std::slice::from_ref(&tmp.0),
            &|| false,
            &mut |_| {},
            &mut skipped,
        )
        .unwrap();
        found.sort_by(|a, b| a.path.cmp(&b.path));
        let groups = compare(
            found,
            &|| false,
            &mut |update| {
                if let ScanUpdate::Comparing { .. } = update {
                    fs::rename(&first, tmp.0.join("moved")).unwrap();
                }
            },
            &mut skipped,
        )
        .unwrap();
        assert_eq!(groups.len(), 1, "{groups:?}");
        let files: Vec<_> = groups[0]
            .files
            .iter()
            .map(|file| file.path.clone())
            .collect();
        assert_eq!(files, [tmp.0.join("b.txt"), tmp.0.join("c.txt")]);
        assert_eq!(skipped.changed, 1);
        assert_eq!(skipped.hard_links, 0);
    }

    /// A folder above the chosen one that is only online: not scanned, and counted as
    /// online only.
    #[test]
    fn a_folder_inside_one_that_is_only_online_is_not_scanned() {
        let tmp = TempDir::new("online-above");
        let chosen = tmp.0.join(r"cloud\chosen");
        tmp.file(r"cloud\chosen\x.txt", "hello");
        tmp.file(r"cloud\chosen\y.txt", "hello");
        // FILE_ATTRIBUTE_OFFLINE, as OneDrive marks what is only online.
        set_attributes(&tmp.0.join("cloud"), 0x1000);
        assert_eq!(scannable(&chosen), Err(Skip::OnlineOnly));
        let (groups, skipped) = scanned(std::slice::from_ref(&chosen));
        assert!(groups.is_empty());
        assert_eq!(
            skipped,
            Skipped {
                online_only: 1,
                ..Skipped::default()
            }
        );
    }

    /// A folder holding listed files marked as only online after listing: nothing below it
    /// is read, and the files are counted as online only.
    #[test]
    fn a_folder_marked_as_only_online_after_listing_is_respected() {
        let tmp = TempDir::new("online-later");
        tmp.file(r"sub\x.txt", "hello");
        tmp.file(r"sub\y.txt", "hello");
        let mut skipped = Skipped::default();
        let found = list(
            std::slice::from_ref(&tmp.0),
            &|| false,
            &mut |_| {},
            &mut skipped,
        )
        .unwrap();
        let groups = compare(
            found,
            &|| false,
            &mut |update| {
                if let ScanUpdate::Comparing { .. } = update {
                    set_attributes(&tmp.0.join("sub"), 0x1000);
                }
            },
            &mut skipped,
        )
        .unwrap();
        assert!(groups.is_empty(), "{groups:?}");
        assert_eq!(skipped.online_only, 2);
    }

    /// A folder that becomes only online after the folder holding it was listed is left out
    /// without being opened: here it is held by another program that lets nobody read it,
    /// so opening it would fail and count it as unreadable instead.
    #[test]
    fn a_folder_marked_as_only_online_after_it_was_listed_is_never_opened() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
        let tmp = TempDir::new("online-queued");
        tmp.file(r"a\x.txt", "hello");
        tmp.file(r"a\y.txt", "hello");
        let queued = tmp.0.join("a");
        let other = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&queued)
            .unwrap();
        let asked = std::cell::Cell::new(0);
        // Asked before the chosen folder, before listing it, then once for its one entry:
        // by then the entry was read, and `a` is still waiting to be listed.
        let cancelled = || {
            asked.set(asked.get() + 1);
            if asked.get() == 3 {
                set_attributes(&queued, 0x1000);
            }
            false
        };
        let mut skipped = Skipped::default();
        let found = list(
            std::slice::from_ref(&tmp.0),
            &cancelled,
            &mut |_| {},
            &mut skipped,
        )
        .unwrap();
        drop(other);
        assert!(found.is_empty());
        assert_eq!(
            skipped,
            Skipped {
                online_only: 1,
                ..Skipped::default()
            }
        );
    }

    /// Folders count towards the limit as files do, so a tree of many empty folders stops
    /// at it too.
    #[test]
    fn folders_count_towards_the_listing_limit() {
        let tmp = TempDir::new("many-folders");
        for n in 0..10 {
            fs::create_dir_all(tmp.0.join(format!(r"{n}\inner"))).unwrap();
        }
        let mut skipped = Skipped::default();
        let found = list_within(
            std::slice::from_ref(&tmp.0),
            5,
            &|| false,
            &mut |_| {},
            &mut skipped,
        )
        .unwrap();
        assert!(found.is_empty());
        assert!(skipped.too_many);
        // Under the limit, nothing is cut short.
        let mut skipped = Skipped::default();
        list_within(
            std::slice::from_ref(&tmp.0),
            25,
            &|| false,
            &mut |_| {},
            &mut skipped,
        )
        .unwrap();
        assert!(!skipped.too_many);
    }

    /// A drive's root folder, marked as a system folder, may be chosen and is listed.
    #[test]
    fn a_drive_root_may_be_scanned() {
        let drive = PathBuf::from(format!(r"{}\", std::env::var("SystemDrive").unwrap()));
        assert_eq!(scannable(&drive), Ok(()));
        assert!(open_folder(&drive).is_ok());
        // Listing starts, and is stopped here rather than read through.
        let asked = std::cell::Cell::new(0);
        let cancelled = || {
            asked.set(asked.get() + 1);
            asked.get() > 3
        };
        let mut skipped = Skipped::default();
        assert!(
            list(
                std::slice::from_ref(&drive),
                &cancelled,
                &mut |_| {},
                &mut skipped
            )
            .is_none()
        );
        assert_eq!(skipped.system, 0);
    }

    /// The results of scanning `root`, as a finished scan keeps them.
    fn results_of(root: &Path) -> Results {
        let groups = scan(
            std::slice::from_ref(&root.to_path_buf()),
            &|| false,
            &mut |_| {},
        )
        .unwrap();
        Results {
            run: 1,
            gone: groups
                .iter()
                .map(|group| vec![false; group.files.len()])
                .collect(),
            groups,
        }
    }

    /// Stands in for the Recycle Bin: moves each file into `bin`, so tests leave the real
    /// one alone.
    fn into(bin: &Path) -> impl FnMut(&Path) -> Result<Option<PathBuf>, RecycleError> + '_ {
        fs::create_dir_all(bin).unwrap();
        move |path| {
            let to = bin.join(path.file_name().unwrap());
            fs::rename(path, &to).map_err(|_| RecycleError::Failed)?;
            Ok(Some(to))
        }
    }

    /// Puts a file back as [`recycle::put_back`] does, never over another.
    fn back(recycled: &Path, original: &Path) -> bool {
        !original.exists() && fs::rename(recycled, original).is_ok()
    }

    /// [`recycle_chosen`] with files moved into `bin` by [`into`].
    fn move_into(
        results: &mut Results,
        chosen: &[Chosen],
        bin: &Path,
    ) -> Result<Vec<Moved>, &'static str> {
        recycle_chosen(
            results,
            chosen,
            Bin {
                move_away: &mut into(bin),
                put_back: &mut back,
            },
        )
    }

    fn pick(group: usize, file: usize) -> Chosen {
        Chosen { group, file }
    }

    #[test]
    fn chosen_copies_are_moved_and_one_is_always_kept() {
        let tmp = TempDir::new("recycle");
        let bin = TempDir::new("recycle-bin");
        let a = tmp.file("a.txt", "hello");
        let b = tmp.file("b.txt", "hello");
        let c = tmp.file("c.txt", "hello");
        let mut results = results_of(&tmp.0);
        // Every copy of a group: refused whole, nothing moved.
        assert_eq!(
            move_into(&mut results, &[pick(0, 0), pick(0, 1), pick(0, 2)], &bin.0),
            Err("Keep at least one copy in each group.")
        );
        assert!(a.exists() && b.exists() && c.exists());
        assert_eq!(
            move_into(&mut results, &[pick(0, 1), pick(0, 2)], &bin.0),
            Ok(vec![Moved::Recycled, Moved::Recycled])
        );
        assert!(a.exists() && !b.exists() && !c.exists());
        assert_eq!(fs::read_to_string(bin.0.join("b.txt")).unwrap(), "hello");
        // The one left is kept, and a file already moved can't be asked for again.
        assert_eq!(
            move_into(&mut results, &[pick(0, 0)], &bin.0),
            Err("Keep at least one copy in each group.")
        );
        assert_eq!(
            move_into(&mut results, &[pick(0, 1)], &bin.0),
            Err("These results are out of date. Scan again.")
        );
        assert!(a.exists());
    }

    #[test]
    fn a_request_out_of_range_or_twice_for_one_file_is_refused() {
        let tmp = TempDir::new("recycle-range");
        let bin = TempDir::new("recycle-range-bin");
        tmp.file("a.txt", "hello");
        tmp.file("b.txt", "hello");
        tmp.file("c.txt", "hello");
        let mut results = results_of(&tmp.0);
        for chosen in [
            vec![pick(1, 0)],
            vec![pick(0, 3)],
            vec![pick(0, 1), pick(0, 1)],
        ] {
            assert_eq!(
                move_into(&mut results, &chosen, &bin.0),
                Err("These results are out of date. Scan again.")
            );
        }
        assert_eq!(fs::read_dir(&bin.0).unwrap().count(), 0);
    }

    #[test]
    fn a_copy_changed_since_the_scan_is_left_in_place() {
        let tmp = TempDir::new("recycle-changed");
        let bin = TempDir::new("recycle-changed-bin");
        tmp.file("a.txt", "hello");
        let b = tmp.file("b.txt", "hello");
        let mut results = results_of(&tmp.0);
        fs::write(&b, "hello, changed").unwrap();
        assert_eq!(
            move_into(&mut results, &[pick(0, 1)], &bin.0),
            Ok(vec![Moved::Changed])
        );
        assert!(b.exists());
        // Marked as a system file since: left in place too.
        fs::write(&b, "hello").unwrap();
        let mut results = results_of(&tmp.0);
        set_attributes(&b, SYSTEM);
        assert_eq!(
            move_into(&mut results, &[pick(0, 1)], &bin.0),
            Ok(vec![Moved::Changed])
        );
        assert!(b.exists());
    }

    #[test]
    fn nothing_is_moved_when_no_kept_copy_is_as_it_was() {
        let tmp = TempDir::new("recycle-keeper");
        let bin = TempDir::new("recycle-keeper-bin");
        let a = tmp.file("a.txt", "hello");
        let b = tmp.file("b.txt", "hello");
        let mut results = results_of(&tmp.0);
        fs::write(&a, "hello, changed").unwrap();
        assert_eq!(
            move_into(&mut results, &[pick(0, 1)], &bin.0),
            Ok(vec![Moved::NoCopyLeft])
        );
        assert!(b.exists());
    }

    #[test]
    fn a_copy_that_cannot_go_to_the_recycle_bin_stays_and_may_be_asked_for_again() {
        let tmp = TempDir::new("recycle-refused");
        let a = tmp.file("a.txt", "hello");
        let b = tmp.file("b.txt", "hello");
        let mut results = results_of(&tmp.0);
        for refusal in [RecycleError::NoRecycleBin, RecycleError::Failed] {
            let moved = recycle_chosen(
                &mut results,
                &[pick(0, 1)],
                Bin {
                    move_away: &mut |_| Err(refusal),
                    put_back: &mut back,
                },
            );
            let expected = match refusal {
                RecycleError::NoRecycleBin => Moved::NoRecycleBin,
                RecycleError::Failed => Moved::Failed,
            };
            assert_eq!(moved, Ok(vec![expected]));
        }
        assert!(a.exists() && b.exists());
        assert_eq!(results.gone, [[false, false]]);
    }

    /// Sets the file at `path` back to `when`, as a program that keeps dates might.
    fn set_modified(path: &Path, when: std::time::SystemTime) {
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(when)
            .unwrap();
    }

    #[test]
    fn a_copy_changed_with_its_size_and_date_kept_is_left_in_place() {
        let tmp = TempDir::new("recycle-same-date");
        let bin = TempDir::new("recycle-same-date-bin");
        tmp.file("a.txt", "hello");
        let b = tmp.file("b.txt", "hello");
        let when = fs::metadata(&b).unwrap().modified().unwrap();
        let mut results = results_of(&tmp.0);
        fs::write(&b, "jelly").unwrap();
        set_modified(&b, when);
        assert_eq!(
            move_into(&mut results, &[pick(0, 1)], &bin.0),
            Ok(vec![Moved::Changed])
        );
        assert_eq!(fs::read_to_string(&b).unwrap(), "jelly");
        // Nor does a kept copy changed so stand for the file.
        let a = tmp.0.join("a.txt");
        fs::write(&b, "hello").unwrap();
        let mut results = results_of(&tmp.0);
        let when = fs::metadata(&a).unwrap().modified().unwrap();
        fs::write(&a, "jelly").unwrap();
        set_modified(&a, when);
        assert_eq!(
            move_into(&mut results, &[pick(0, 1)], &bin.0),
            Ok(vec![Moved::NoCopyLeft])
        );
        assert!(b.exists());
    }

    #[test]
    fn the_kept_copy_is_held_while_copies_move() {
        let tmp = TempDir::new("recycle-held");
        let bin = TempDir::new("recycle-held-bin");
        let a = tmp.file("a.txt", "hello");
        tmp.file("b.txt", "hello");
        tmp.file("c.txt", "hello");
        let mut results = results_of(&tmp.0);
        let mut move_away = into(&bin.0);
        let mut tried = Vec::new();
        let moved = recycle_chosen(
            &mut results,
            &[pick(0, 1), pick(0, 2)],
            Bin {
                move_away: &mut |path| {
                    // Changing, renaming or deleting the kept copy fails while it is held.
                    tried.push(fs::write(&a, "jelly").is_err());
                    tried.push(fs::rename(&a, a.with_extension("moved")).is_err());
                    tried.push(fs::remove_file(&a).is_err());
                    move_away(path)
                },
                put_back: &mut back,
            },
        );
        assert_eq!(moved, Ok(vec![Moved::Recycled, Moved::Recycled]));
        assert!(tried.iter().all(|&refused| refused), "{tried:?}");
        assert_eq!(fs::read_to_string(&a).unwrap(), "hello");
    }

    #[test]
    fn a_file_swapped_in_at_the_last_moment_is_put_back() {
        let tmp = TempDir::new("recycle-swap");
        let bin = TempDir::new("recycle-swap-bin");
        tmp.file("a.txt", "hello");
        let b = tmp.file("b.txt", "hello");
        let mut results = results_of(&tmp.0);
        let mut move_away = into(&bin.0);
        let moved = recycle_chosen(
            &mut results,
            &[pick(0, 1)],
            Bin {
                move_away: &mut |path| {
                    // Between the check and the move, another file takes the copy's place.
                    fs::rename(path, tmp.0.join("b.old")).unwrap();
                    fs::write(path, "jelly").unwrap();
                    move_away(path)
                },
                put_back: &mut back,
            },
        );
        assert_eq!(moved, Ok(vec![Moved::Changed]));
        assert_eq!(fs::read_to_string(&b).unwrap(), "jelly");
        assert_eq!(fs::read_dir(&bin.0).unwrap().count(), 0);
        assert_eq!(results.gone, [[false, false]]);
    }

    #[test]
    fn a_move_that_lands_somewhere_unknown_is_not_reported_as_checked() {
        let tmp = TempDir::new("recycle-unknown");
        let bin = TempDir::new("recycle-unknown-bin");
        tmp.file("a.txt", "hello");
        let b = tmp.file("b.txt", "hello");
        let mut results = results_of(&tmp.0);
        let mut move_away = into(&bin.0);
        let moved = recycle_chosen(
            &mut results,
            &[pick(0, 1)],
            Bin {
                move_away: &mut |path| {
                    fs::rename(path, tmp.0.join("b.old")).unwrap();
                    fs::write(path, "jelly").unwrap();
                    move_away(path).map(|_| None)
                },
                put_back: &mut back,
            },
        );
        assert_eq!(moved, Ok(vec![Moved::Unchecked]));
        assert!(!b.exists());
        assert_eq!(results.gone, [[false, true]]);
    }

    #[test]
    fn a_file_that_is_not_a_copy_and_cannot_be_put_back_is_reported() {
        let tmp = TempDir::new("recycle-stuck");
        let bin = TempDir::new("recycle-stuck-bin");
        tmp.file("a.txt", "hello");
        let b = tmp.file("b.txt", "hello");
        let mut results = results_of(&tmp.0);
        let mut move_away = into(&bin.0);
        let moved = recycle_chosen(
            &mut results,
            &[pick(0, 1)],
            Bin {
                move_away: &mut |path| {
                    fs::rename(path, tmp.0.join("b.old")).unwrap();
                    fs::write(path, "jelly").unwrap();
                    move_away(path)
                },
                put_back: &mut |_, _| false,
            },
        );
        assert_eq!(moved, Ok(vec![Moved::PutBackFailed]));
        assert!(!b.exists());
        assert_eq!(fs::read_to_string(bin.0.join("b.txt")).unwrap(), "jelly");
        assert_eq!(results.gone, [[false, true]]);
    }
}
