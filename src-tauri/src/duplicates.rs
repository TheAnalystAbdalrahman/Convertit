//! Duplicate files (#136): files with the same content in chosen folders.
//!
//! Chosen folders stay in Rust; the page gets display names, sizes, dates and digests. A
//! scan first lists the folders without opening any file, then groups the files by size
//! and reads only those that share a size with another, as a stream with progress and
//! Stop (see [`checksum::sha256_file`]). A file reached through several hard links counts
//! once, so it is never reported as a duplicate of itself. Links and junctions, system
//! folders and files, and OneDrive files or folders that are only online are never
//! followed, listed or read. Empty files are not compared. Nothing is changed.

use std::collections::{HashMap, HashSet};
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tauri::Manager;
use tauri::ipc::Channel;
use tauri_plugin_dialog::DialogExt;

use crate::checksum::{self, HashError, claim};
use crate::inputs;

const MAIN_WINDOW: &str = "main";
pub const MAX_FOLDERS: usize = 20;
/// The most files one scan lists. Past it, listing stops and the files found are compared.
const MAX_FILES: usize = 200_000;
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
    /// Over [`MAX_FILES`] files were found, so the rest were not listed.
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
        Ok(version)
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

/// Whether `folder` is still a plain folder on a local drive, reached through no link.
fn plain_local_folder(folder: &Path) -> bool {
    inputs::classify_any_file(&[folder.to_path_buf()])
        .is_ok_and(|checked| checked.skipped.folders == 1)
        && fs::symlink_metadata(folder)
            .is_ok_and(|meta| !checksum::is_online_only(attributes(&meta)))
}

/// Lists the plain files below `roots` from the folder listings alone: no file is opened
/// and no link is followed. `None` if cancelled.
fn list(
    roots: &[PathBuf],
    cancelled: &dyn Fn() -> bool,
    listed: &mut dyn FnMut(usize),
    skipped: &mut Skipped,
) -> Option<Vec<Found>> {
    let windows = std::env::var_os("SystemRoot").map(PathBuf::from);
    let mut found = Vec::new();
    let mut last = Instant::now();
    let is_windows = |path: &Path| {
        windows
            .as_deref()
            .is_some_and(|windows| inside(path, windows))
    };
    for (root, folder) in roots.iter().enumerate() {
        if is_windows(folder) {
            skipped.system += 1;
            continue;
        }
        if !plain_local_folder(folder) {
            skipped.unreadable += 1;
            continue;
        }
        let mut folders = vec![folder.clone()];
        while let Some(dir) = folders.pop() {
            if cancelled() {
                return None;
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                skipped.unreadable += 1;
                continue;
            };
            for entry in entries {
                // On Windows this comes from the listing itself and does not follow links.
                let Ok(meta) = entry.and_then(|entry| Ok((entry.path(), entry.metadata()?))) else {
                    skipped.unreadable += 1;
                    continue;
                };
                let (path, meta) = meta;
                let attributes = attributes(&meta);
                if meta.file_type().is_symlink() {
                    skipped.links += 1;
                } else if attributes & SYSTEM != 0 || is_windows(&path) {
                    skipped.system += 1;
                } else if checksum::is_online_only(attributes) {
                    skipped.online_only += 1;
                } else if meta.is_dir() {
                    folders.push(path);
                } else if !meta.is_file() {
                    skipped.unreadable += 1;
                } else if meta.len() == 0 {
                    skipped.empty += 1;
                } else if found.len() == MAX_FILES {
                    skipped.too_many = true;
                    return Some(found);
                } else {
                    found.push(Found {
                        path,
                        root,
                        size: meta.len(),
                        modified: meta.modified().ok(),
                    });
                }
            }
            if last.elapsed() >= PROGRESS_EVERY {
                last = Instant::now();
                listed(found.len());
            }
        }
    }
    Some(found)
}

/// The volume and file ID of the file at `path`, read without opening its data, so an
/// online-only file is not downloaded. Hard links of one file share it.
#[cfg(windows)]
fn file_id(path: &Path) -> Option<(u64, [u8; 16])> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE,
    };
    let file = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    crate::output_file::file_identity(&file).ok()
}

#[cfg(not(windows))]
fn file_id(_path: &Path) -> Option<(u64, [u8; 16])> {
    None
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
    let mut sets = Vec::new();
    for mut set in by_size.into_values().filter(|set| set.len() > 1) {
        if cancelled() {
            return None;
        }
        let mut ids = HashSet::new();
        set.retain(|file| {
            let first = file_id(&file.path).is_none_or(|id| ids.insert(id));
            skipped.hard_links += usize::from(!first);
            first
        });
        if set.len() > 1 {
            sets.push(set);
        }
    }
    // Largest first, so the most space is found early.
    sets.sort_by_key(|set| std::cmp::Reverse(set[0].size));
    send(ScanUpdate::Comparing {
        files,
        to_compare: sets.iter().map(Vec::len).sum(),
        total_bytes: sets.iter().flatten().map(|file| file.size).sum(),
    });
    let mut groups = Vec::new();
    let mut done = 0u64;
    let mut last = Instant::now();
    for set in sets {
        let size = set[0].size;
        let mut by_hash: HashMap<String, Vec<Found>> = HashMap::new();
        for file in set {
            let result = checksum::sha256_file(&file.path, cancelled, &mut |read| {
                if last.elapsed() >= PROGRESS_EVERY {
                    last = Instant::now();
                    send(ScanUpdate::Progress {
                        done_bytes: done + read.min(size),
                    });
                }
            });
            done += size;
            match result {
                // A file that changed since it was listed may not have this size any more.
                Ok(sha256) if unchanged(&file) => by_hash.entry(sha256).or_default().push(file),
                Ok(_) | Err(HashError::Changed | HashError::NotAFile | HashError::Missing) => {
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

/// How the page names a file: its chosen folder's name, then the path below it.
fn shown(roots: &[PathBuf], file: &Found) -> String {
    let root = &roots[file.root];
    let below = file.path.strip_prefix(root).unwrap_or(&file.path);
    match root.file_name() {
        Some(name) => Path::new(name).join(below),
        // A drive's root folder has no name of its own.
        None => root.join(below),
    }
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
                modified: file
                    .modified
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .and_then(|since| u64::try_from(since.as_millis()).ok()),
            })
            .collect(),
    }
}

/// Lists and compares `roots`, reporting to `send`, and ends with Done or Cancelled.
fn scan(roots: &[PathBuf], cancelled: &dyn Fn() -> bool, send: &mut dyn FnMut(ScanUpdate)) {
    let mut skipped = Skipped::default();
    let found = list(
        roots,
        cancelled,
        &mut |files| send(ScanUpdate::Listing { files }),
        &mut skipped,
    );
    let groups = found.and_then(|found| compare(found, cancelled, send, &mut skipped));
    send(match groups {
        Some(groups) => ScanUpdate::Done {
            groups: groups.iter().map(|group| view(roots, group)).collect(),
            skipped,
        },
        None => ScanUpdate::Cancelled,
    });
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
        /// Folders left out because they are not on a local drive or are reached through a link.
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
            .filter(|folder| plain_local_folder(folder))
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
        return Err("None of these folders can be scanned: each must be on a local drive and not reached through a link.".into());
    }
    let names = folders
        .iter()
        .map(|folder| {
            folder.file_name().map_or_else(
                || folder.to_string_lossy().into_owned(),
                |name| name.to_string_lossy().into_owned(),
            )
        })
        .collect();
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
        scan(&folders, &|| state.stopped(run), &mut |update| {
            let _ = channel.send(update);
        });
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
}
