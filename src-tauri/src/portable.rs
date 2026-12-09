//! Portable mode (#138): Convertit run from a folder or USB stick without installing it.
//!
//! A [`MARKER`] file beside `convertit.exe` turns it on. Convertit's data (Recent conversions,
//! the rename journal and WebView2's own folder) then lives in a [`DATA`] folder beside the
//! exe instead of the user's profile, so it moves with the folder and nothing is left on the
//! PC. The portable zip ships the marker; the installer never writes one.
//!
//! Two things still touch the PC. A merge's list file goes in the system's temporary folder
//! and is removed when the merge ends, so only a crash mid-merge leaves one behind. And a
//! portable copy shares the single-instance lock with an installed one: started while the
//! installed copy runs, it hands its files to that copy and closes.
//!
//! The engines are found as in an installed copy, in `engine` and `pdf-engine` beside the
//! exe, and checked the same way. A copy on a network share finds none, because Convertit
//! runs engines only from local drives.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// The file whose presence beside `convertit.exe` turns portable mode on.
pub const MARKER: &str = "portable.txt";
/// The folder beside `convertit.exe` that holds a portable copy's data.
pub const DATA: &str = "data";
/// WebView2's folder inside [`DATA`].
pub const WEBVIEW: &str = "webview";
/// The job history's folder inside the data folder, portable or installed.
pub const JOBS: &str = "jobs";
/// The rename journal's folder inside the data folder, portable or installed.
pub const RENAME_JOURNAL: &str = "rename-journal";
/// The folders Convertit writes inside a portable copy's data folder.
const FOLDERS: [&str; 3] = [WEBVIEW, JOBS, RENAME_JOURNAL];

/// How many names [`check_writable`] tries for its check file before it gives up.
const PROBE_TRIES: u32 = 100;

/// The data folder of a portable copy whose exe is in `exe_dir`, or `None` when the copy is
/// installed (no marker file).
pub fn data_dir(exe_dir: &Path) -> Option<PathBuf> {
    // Links are not followed, as elsewhere in Convertit: only a real file is the marker.
    fs::symlink_metadata(exe_dir.join(MARKER))
        .is_ok_and(|meta| meta.file_type().is_file())
        .then(|| exe_dir.join(DATA))
}

/// The folder of the running `convertit.exe`.
pub fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
}

/// Makes sure a portable copy can keep its data in `dir`, the data folder, and in each folder
/// it writes there, as [`check_writable`] does for one. The first that fails, and why: a
/// folder made read-only inside a writable data folder, or a file where a folder should be,
/// would otherwise stop WebView2 or the history only once Tauri is starting.
pub fn check_data(dir: &Path) -> Result<(), (PathBuf, io::Error)> {
    std::iter::once(dir.to_path_buf())
        .chain(FOLDERS.iter().map(|folder| dir.join(folder)))
        .try_for_each(|path| check_writable(&path).map_err(|error| (path, error)))
}

/// Makes sure Convertit can keep its data in `dir`: creates it if needed, then writes and
/// removes a small file there. Read-only media, such as a locked USB stick or a CD, fail.
pub fn check_writable(dir: &Path) -> io::Result<()> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    check_writable_from(dir, NEXT.fetch_add(PROBE_TRIES, Ordering::Relaxed))
}

/// [`check_writable`], trying check-file names numbered from `first`.
fn check_writable_from(dir: &Path, first: u32) -> io::Result<()> {
    // Links are not followed: a link, or a file, where the folder should be is not one.
    if fs::symlink_metadata(dir).is_ok_and(|meta| !meta.is_dir()) {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    fs::create_dir_all(dir)?;
    for n in first..first.saturating_add(PROBE_TRIES) {
        let probe = dir.join(probe_name(n));
        // A name already taken, such as one a crash left, is skipped and left alone.
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&probe) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let written = file.write_all(b"Convertit checks it can write here.\n");
        drop(file);
        // Only the file made above is removed. One that cannot be removed does no harm.
        let _ = fs::remove_file(&probe);
        return written;
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "every name Convertit tried for its check file is taken",
    ))
}

fn probe_name(n: u32) -> String {
    format!(".convertit-write-check-{}-{n}", std::process::id())
}

/// What Convertit says when a portable copy cannot write its data folder.
pub fn unwritable_message(dir: &Path, error: &io::Error) -> String {
    let reason = match error.kind() {
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => {
            "It is read-only or you are not allowed to write there.".to_string()
        }
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => {
            "The drive is full.".to_string()
        }
        io::ErrorKind::NotADirectory => {
            "Something that is not a folder, such as a file, has that name.".to_string()
        }
        _ => format!("The error was: {error}"),
    };
    format!(
        "Convertit is running as a portable copy, so it keeps its data in a folder beside \
         it, but it cannot write to\n{}\n\n{reason}\n\nCopy the Convertit folder to a drive \
         you can write to, such as your Documents folder or a USB stick that is not \
         write-protected, and start it from there.",
        dir.display()
    )
}

/// What Convertit says when it cannot finish starting, such as when WebView2 cannot use its
/// folder. `data` is a portable copy's data folder.
pub fn startup_failed_message(data: Option<&Path>, error: &dyn std::fmt::Display) -> String {
    let portable = match data {
        Some(dir) => format!(
            "\n\nConvertit is running as a portable copy and keeps its data in\n{}\n\nIf \
             that folder, or anything in it, is read-only or in use, copy the Convertit \
             folder to a drive you can write to and start it from there.",
            dir.display()
        ),
        None => String::new(),
    };
    format!("Convertit could not start.\n\nThe error was: {error}{portable}")
}

/// What Convertit says when the WebView2 Runtime, which draws its window, is missing.
/// Windows 11 includes it, and the installer adds it where it is missing; a portable copy
/// cannot.
pub fn missing_webview_message(portable: bool) -> String {
    let fix = if portable {
        "Install the WebView2 Runtime from Microsoft, or install Convertit with its \
         installer, which adds it for you. Then start Convertit again."
    } else {
        "Install the WebView2 Runtime from Microsoft, or run Convertit's installer again, \
         which adds it for you. Then start Convertit again."
    };
    format!(
        "Convertit needs Microsoft's WebView2 Runtime to show its window, and it was not \
         found on this PC for your account.\n\n{fix}\n\nThe runtime is at \
         https://developer.microsoft.com/microsoft-edge/webview2/"
    )
}

/// Shows `message` in a plain Windows message box, before any window exists, and waits for
/// it to be closed.
#[cfg(windows)]
pub fn show_error(message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MessageBoxW,
    };
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (text, caption) = (wide(message), wide("Convertit"));
    // SAFETY: both strings are NUL-terminated UTF-16 that outlive the call; no owner window.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        );
    }
}

#[cfg(not(windows))]
pub fn show_error(message: &str) {
    eprintln!("{message}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf_info::test_pdf::TempDir;

    #[test]
    fn the_marker_beside_the_exe_turns_portable_mode_on() {
        let dir = TempDir::new("portable");
        assert_eq!(data_dir(&dir.0), None);
        // A folder of that name is not the marker.
        fs::create_dir(dir.0.join(MARKER)).unwrap();
        assert_eq!(data_dir(&dir.0), None);
        fs::remove_dir(dir.0.join(MARKER)).unwrap();
        fs::write(dir.0.join(MARKER), b"").unwrap();
        assert_eq!(data_dir(&dir.0), Some(dir.0.join(DATA)));
    }

    #[cfg(windows)]
    #[test]
    fn a_linked_marker_does_not_count() {
        let dir = TempDir::new("portable-link");
        let target = dir.0.join("elsewhere.txt");
        fs::write(&target, b"").unwrap();
        // Making a link may need Developer Mode; without it there is nothing to check.
        if std::os::windows::fs::symlink_file(&target, dir.0.join(MARKER)).is_ok() {
            assert_eq!(data_dir(&dir.0), None);
        }
    }

    #[test]
    fn a_writable_data_folder_is_made_and_left_clean() {
        let dir = TempDir::new("portable-write");
        let data = dir.0.join("deep").join(DATA);
        check_writable(&data).unwrap();
        assert_eq!(fs::read_dir(&data).unwrap().count(), 0);
        // Again, when it exists.
        check_writable(&data).unwrap();
    }

    #[test]
    fn a_left_check_file_neither_blocks_nor_is_removed() {
        let dir = TempDir::new("portable-left");
        let data = dir.0.join(DATA);
        fs::create_dir(&data).unwrap();
        // Files a crash could have left, under the first names the check tries.
        for n in 0..3 {
            fs::write(data.join(probe_name(n)), b"left").unwrap();
        }
        check_writable_from(&data, 0).unwrap();
        for n in 0..3 {
            assert_eq!(fs::read(data.join(probe_name(n))).unwrap(), b"left");
        }
        assert_eq!(fs::read_dir(&data).unwrap().count(), 3);
        // Every name taken is reported, and still nothing is removed.
        for n in 3..PROBE_TRIES {
            fs::write(data.join(probe_name(n)), b"left").unwrap();
        }
        let error = check_writable_from(&data, 0).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_dir(&data).unwrap().count(), PROBE_TRIES as usize);
    }

    #[test]
    fn a_data_folder_that_cannot_be_made_is_reported() {
        let dir = TempDir::new("portable-blocked");
        // A file where the folder should be.
        let blocked = dir.0.join(DATA);
        fs::write(&blocked, b"").unwrap();
        let error = check_writable(&blocked).unwrap_err();
        let message = unwritable_message(&blocked, &error);
        assert!(
            message.contains(&blocked.display().to_string()),
            "{message}"
        );
        assert!(message.contains("Copy the Convertit folder"), "{message}");
        let denied = io::Error::from(io::ErrorKind::PermissionDenied);
        assert!(unwritable_message(&blocked, &denied).contains("read-only"));
    }

    #[test]
    fn every_folder_in_the_data_folder_is_checked() {
        // Named here rather than taken from FOLDERS, so a folder dropped from that list fails.
        let folders = ["webview", "jobs", "rename-journal"];
        let dir = TempDir::new("portable-folders");
        let data = dir.0.join(DATA);
        check_data(&data).unwrap();
        for folder in folders {
            assert_eq!(
                fs::read_dir(data.join(folder)).unwrap().count(),
                0,
                "{folder}"
            );
        }
        // A file where any one of them should be is named, and so is what is wrong with it.
        for folder in folders {
            let data = dir.0.join(format!("data-{folder}"));
            fs::create_dir(&data).unwrap();
            fs::write(data.join(folder), b"").unwrap();
            let (path, error) = check_data(&data).unwrap_err();
            assert_eq!(path, data.join(folder));
            assert_eq!(error.kind(), io::ErrorKind::NotADirectory, "{folder}");
            let message = unwritable_message(&path, &error);
            assert!(message.contains(&path.display().to_string()), "{message}");
            assert!(message.contains("not a folder"), "{message}");
        }
        // The data folder itself comes first.
        let other = dir.0.join("other");
        fs::write(&other, b"").unwrap();
        assert_eq!(check_data(&other).unwrap_err().0, other);
    }

    #[test]
    fn a_failed_start_says_what_went_wrong() {
        let installed = startup_failed_message(None, &"WebView2 could not start");
        assert!(
            installed.contains("WebView2 could not start"),
            "{installed}"
        );
        assert!(!installed.contains("portable"), "{installed}");
        let data = Path::new(r"E:\Ü 音\Convertit\data");
        let portable = startup_failed_message(Some(data), &"access denied");
        assert!(portable.contains(&data.display().to_string()), "{portable}");
        assert!(portable.contains("copy the Convertit folder"), "{portable}");
    }

    #[test]
    fn a_missing_webview_says_how_to_get_it() {
        let portable = missing_webview_message(true);
        assert!(portable.contains("WebView2 Runtime"), "{portable}");
        assert!(portable.contains("install Convertit with its installer"));
        let installed = missing_webview_message(false);
        assert!(
            installed.contains("run Convertit's installer again"),
            "{installed}"
        );
        for message in [portable, installed] {
            assert!(message.contains("https://developer.microsoft.com/microsoft-edge/webview2/"));
        }
    }

    #[test]
    fn a_portable_folder_finds_its_engines_beside_the_exe() {
        use crate::{engine_locator, heif_engine, pdf_engine};
        // On a USB stick, with a space and non-Latin characters in the path.
        let exe_dir = PathBuf::from(r"E:\Tools\Ü 音 Convertit");
        let media = engine_locator::candidate_dirs(|| Some(exe_dir.clone()), None).unwrap();
        assert_eq!(media[0].dir, exe_dir.join("engine"));
        let pdf = pdf_engine::candidate_dirs(|| Some(exe_dir.clone()), None).unwrap();
        assert_eq!(pdf[0].dir, exe_dir.join("pdf-engine"));
        let heif = heif_engine::candidate_dirs(|| Some(exe_dir.clone()), None).unwrap();
        assert_eq!(heif[0].dir, exe_dir.join("heif-engine"));
        // A network share is not a local drive.
        let share = PathBuf::from(r"\\server\share\Convertit");
        assert!(engine_locator::candidate_dirs(|| Some(share.clone()), None).is_err());
        assert!(pdf_engine::candidate_dirs(|| Some(share.clone()), None).is_err());
        assert!(heif_engine::candidate_dirs(|| Some(share), None).is_err());
    }

    #[test]
    fn read_only_and_full_drives_are_explained() {
        let dir = Path::new("E:/Convertit/data");
        // Windows' ERROR_WRITE_PROTECT, from a locked USB stick or a CD.
        #[cfg(windows)]
        assert_eq!(
            io::Error::from_raw_os_error(19).kind(),
            io::ErrorKind::ReadOnlyFilesystem
        );
        let read_only = io::Error::from(io::ErrorKind::ReadOnlyFilesystem);
        assert!(unwritable_message(dir, &read_only).contains("read-only"));
        for kind in [io::ErrorKind::StorageFull, io::ErrorKind::QuotaExceeded] {
            let message = unwritable_message(dir, &io::Error::from(kind));
            assert!(message.contains("The drive is full."), "{message}");
        }
        let other = io::Error::other("the drive went away");
        assert!(unwritable_message(dir, &other).contains("the drive went away"));
    }
}
