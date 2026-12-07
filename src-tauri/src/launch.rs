//! Files Convertit is asked to open when it starts, or when it is started again while it
//! is already running (#134).
//!
//! The paths stay on the native side, like chosen and dropped files: the page is only told
//! that files are waiting, then asks for them while an input tool shows, and they are
//! checked and committed exactly like a drop. Another launch arriving soon after (File
//! Explorer starts one copy for each selected file) joins the same group, so they open
//! together.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

/// How long after the last launch its files wait for more, before the page is told.
pub const SETTLE: Duration = Duration::from_millis(400);

/// The file paths among a launch's arguments: `args` without the program itself, each
/// made absolute against `cwd`, the folder the launch was started from. Empty arguments
/// and options (anything starting with `-` or `/`, which no path File Explorer passes
/// does) are left out.
pub fn files_from_args(args: &[OsString], cwd: &Path) -> Vec<PathBuf> {
    args.iter()
        .skip(1)
        .filter(|arg| {
            let text = arg.to_string_lossy();
            !text.is_empty() && !text.starts_with('-') && !text.starts_with('/')
        })
        .map(|arg| {
            let path = PathBuf::from(arg);
            if path.is_absolute() {
                path
            } else {
                cwd.join(path)
            }
        })
        .collect()
}

/// Files from launches that the page has not taken yet.
#[derive(Default)]
pub struct LaunchFiles {
    state: Mutex<Waiting>,
}

#[derive(Default)]
struct Waiting {
    paths: Vec<PathBuf>,
    /// Bumped by every launch, so only the last one's wait tells the page.
    arrivals: u64,
}

impl LaunchFiles {
    /// Adds `paths` and returns this arrival's number, or `None` when there were none.
    pub fn add(&self, paths: Vec<PathBuf>) -> Option<u64> {
        if paths.is_empty() {
            return None;
        }
        let mut waiting = self.state.lock().ok()?;
        waiting.paths.extend(paths);
        waiting.arrivals = waiting.arrivals.wrapping_add(1);
        Some(waiting.arrivals)
    }

    /// Whether `arrival` is still the latest, so no other launch came after it.
    pub fn is_latest(&self, arrival: u64) -> bool {
        self.state
            .lock()
            .is_ok_and(|waiting| waiting.arrivals == arrival && !waiting.paths.is_empty())
    }

    /// Takes every waiting path.
    pub fn take(&self) -> Vec<PathBuf> {
        self.state
            .lock()
            .map(|mut waiting| std::mem::take(&mut waiting.paths))
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn launch_arguments_become_absolute_file_paths() {
        let cwd = Path::new(r"C:\Users\ü\Music");
        let long = format!(r"C:\{}\song.mp3", "a".repeat(300));
        let found = files_from_args(
            &args(&[
                r"C:\Program Files\Convertit\convertit.exe",
                r"C:\Media\two words ü 音.mp4",
                "clip.wav",
                r"..\up.m4a",
                "",
                "--flag",
                "/s",
                &long,
                r"\\server\share\x.mp4",
            ]),
            cwd,
        );
        assert_eq!(
            found,
            [
                PathBuf::from(r"C:\Media\two words ü 音.mp4"),
                cwd.join("clip.wav"),
                cwd.join(r"..\up.m4a"),
                PathBuf::from(&long),
                PathBuf::from(r"\\server\share\x.mp4"),
            ]
        );
        assert!(files_from_args(&args(&["convertit.exe"]), cwd).is_empty());
        assert!(files_from_args(&[], cwd).is_empty());
    }

    #[test]
    fn launches_group_until_taken() {
        let files = LaunchFiles::default();
        assert_eq!(files.add(Vec::new()), None);
        let first = files.add(vec![PathBuf::from(r"C:\a.mp4")]).unwrap();
        assert!(files.is_latest(first));
        let second = files.add(vec![PathBuf::from(r"C:\b.mp4")]).unwrap();
        assert!(!files.is_latest(first));
        assert!(files.is_latest(second));
        assert_eq!(
            files.take(),
            [PathBuf::from(r"C:\a.mp4"), PathBuf::from(r"C:\b.mp4")]
        );
        // Nothing waits once taken, so a late timer tells the page nothing.
        assert!(!files.is_latest(second));
        assert!(files.take().is_empty());
    }
}
