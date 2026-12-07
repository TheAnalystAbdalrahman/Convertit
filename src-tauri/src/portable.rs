//! Portable mode (#138): Convertit run from a folder or USB stick without installing it.
//!
//! A [`MARKER`] file beside `convertit.exe` turns it on. Convertit's data (Recent conversions,
//! the rename journal and WebView2's own folder) then lives in a [`DATA`] folder beside the
//! exe instead of the user's profile, so it moves with the folder and nothing is left on the
//! PC. The portable zip ships the marker; the installer never writes one.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// The file whose presence beside `convertit.exe` turns portable mode on.
pub const MARKER: &str = "portable.txt";
/// The folder beside `convertit.exe` that holds a portable copy's data.
pub const DATA: &str = "data";
/// WebView2's folder inside [`DATA`].
pub const WEBVIEW: &str = "webview";

/// The data folder of a portable copy whose exe is in `exe_dir`, or `None` when the copy is
/// installed (no marker file).
pub fn data_dir(exe_dir: &Path) -> Option<PathBuf> {
    exe_dir.join(MARKER).is_file().then(|| exe_dir.join(DATA))
}

/// The folder of the running `convertit.exe`.
pub fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
}

/// Makes sure Convertit can keep its data in `dir`: creates it if needed, then writes and
/// removes a small file there. Read-only media, such as a locked USB stick or a CD, fail.
pub fn check_writable(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let probe = dir.join(format!(".convertit-write-check-{}", std::process::id()));
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .and_then(|mut file| file.write_all(b"Convertit checks it can write here.\n"));
    // Removed whether or not the write worked; one that stays does no harm.
    let _ = fs::remove_file(&probe);
    written
}

/// What Convertit says when a portable copy cannot write its data folder.
pub fn unwritable_message(dir: &Path, error: &io::Error) -> String {
    let reason = if error.kind() == io::ErrorKind::PermissionDenied {
        "It is read-only or you are not allowed to write there.".to_string()
    } else {
        format!("Windows said: {error}")
    };
    format!(
        "Convertit is running as a portable copy, so it keeps its data in a folder beside \
         it, but it cannot write to\n{}\n\n{reason}\n\nCopy the Convertit folder to a drive \
         you can write to, such as your Documents folder or a USB stick that is not \
         write-protected, and start it from there.",
        dir.display()
    )
}

/// Shows `message` in a plain Windows message box, before any window exists, and waits for
/// it to be closed.
#[cfg(windows)]
pub fn show_error(message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (text, caption) = (wide(message), wide("Convertit"));
    // SAFETY: both strings are NUL-terminated UTF-16 that outlive the call; no owner window.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OK | MB_ICONERROR,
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
}
