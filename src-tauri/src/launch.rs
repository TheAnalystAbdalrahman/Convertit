//! Files Convertit is asked to open when it starts, or when it is started again while it
//! is already running (#134).
//!
//! The paths stay on the native side, like chosen and dropped files. One thread tells the
//! page that files are waiting, once no other launch has come for [`SETTLE`] (File Explorer
//! starts one copy for each selected file, so they arrive one by one) and the page can take
//! them. The page then asks for them while an input tool shows, and they are checked and
//! committed exactly like a drop. Until the page has taken them, they keep waiting and the
//! page is told again, so none are lost to a race.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// How long after the last launch its files wait for more, before the page is told.
pub const SETTLE: Duration = Duration::from_millis(400);

/// The file paths among a launch's arguments: `args` without the program itself, each made
/// absolute against `cwd`, the folder the launch was started from, with `.` and `..`
/// resolved by name (links are not followed; the checks every chosen file gets come
/// later). Empty arguments, options (anything starting with `-` or `/`, which no path File
/// Explorer passes does) and paths that stay relative, such as `C:clip.wav`, are left out.
pub fn files_from_args(args: &[OsString], cwd: &Path) -> Vec<PathBuf> {
    args.iter()
        .skip(1)
        .filter(|arg| {
            let text = arg.to_string_lossy();
            !text.trim().is_empty() && !text.starts_with('-') && !text.starts_with('/')
        })
        .filter_map(|arg| {
            let path = normalized(&cwd.join(arg));
            path.is_absolute().then_some(path)
        })
        .collect()
}

/// `path` with `.` dropped and each `..` removing the name before it, by name only.
fn normalized(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// What the thread that tells the page should do next.
#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    /// Nothing waits, or the page was told: wait for a change from `version`.
    Idle { version: u64 },
    /// Files wait, but another launch may still come: wait this long.
    Settle { left: Duration, version: u64 },
    /// Tell the page; `version` goes back to [`LaunchFiles::told`].
    Tell { version: u64 },
}

/// Files from launches that the page has not taken yet.
#[derive(Default)]
pub struct LaunchFiles {
    state: Mutex<Waiting>,
    changed: Condvar,
}

#[derive(Default)]
struct Waiting {
    paths: Vec<PathBuf>,
    /// When the last launch with files came.
    last: Option<Instant>,
    /// The page was told about the files as they are now.
    told: bool,
    /// Bumped by every change, so a telling that raced with one does not count.
    version: u64,
}

impl Waiting {
    fn settled(&self, now: Instant) -> bool {
        self.last
            .is_none_or(|last| now.saturating_duration_since(last) >= SETTLE)
    }

    fn change(&mut self) {
        self.told = false;
        self.version = self.version.wrapping_add(1);
    }
}

impl LaunchFiles {
    /// Adds the files of a launch that came at `now`.
    pub fn add(&self, paths: Vec<PathBuf>, now: Instant) {
        if paths.is_empty() {
            return;
        }
        if let Ok(mut waiting) = self.state.lock() {
            waiting.paths.extend(paths);
            waiting.last = Some(now);
            waiting.change();
            self.changed.notify_all();
        }
    }

    /// The page could not take the files now: tell it again.
    pub fn retell(&self) {
        if let Ok(mut waiting) = self.state.lock() {
            waiting.change();
            self.changed.notify_all();
        }
    }

    /// How many files have settled, ready to be taken at `now`.
    pub fn settled_count(&self, now: Instant) -> usize {
        self.state
            .lock()
            .map(|waiting| {
                if waiting.settled(now) {
                    waiting.paths.len()
                } else {
                    0
                }
            })
            .unwrap_or(0)
    }

    /// Takes every waiting file if they have settled at `now`; otherwise none.
    pub fn take_settled(&self, now: Instant) -> Vec<PathBuf> {
        let Ok(mut waiting) = self.state.lock() else {
            return Vec::new();
        };
        if !waiting.settled(now) {
            return Vec::new();
        }
        let paths = std::mem::take(&mut waiting.paths);
        waiting.change();
        paths
    }

    /// What to do at `now`.
    pub fn next(&self, now: Instant) -> Next {
        let Ok(waiting) = self.state.lock() else {
            return Next::Idle { version: 0 };
        };
        let version = waiting.version;
        if waiting.paths.is_empty() || waiting.told {
            return Next::Idle { version };
        }
        match waiting.last {
            Some(last) if now.saturating_duration_since(last) < SETTLE => Next::Settle {
                left: SETTLE - now.saturating_duration_since(last),
                version,
            },
            _ => Next::Tell { version },
        }
    }

    /// The page was told about the files of `version`. A change since then is told again.
    pub fn told(&self, version: u64) {
        if let Ok(mut waiting) = self.state.lock()
            && waiting.version == version
        {
            waiting.told = true;
        }
    }

    /// Waits for a change from `version`, or at most `limit`. A change made before the
    /// wait begins ends it at once, so none is missed.
    pub fn wait(&self, version: u64, limit: Option<Duration>) {
        let Ok(waiting) = self.state.lock() else {
            return;
        };
        let unchanged = |waiting: &mut Waiting| waiting.version == version;
        // The guard comes back only to be released.
        match limit {
            Some(limit) => drop(self.changed.wait_timeout_while(waiting, limit, unchanged)),
            None => drop(self.changed.wait_while(waiting, unchanged)),
        }
    }

    /// Tells the page about waiting files for as long as Convertit runs, with `tell`, which
    /// returns whether the page could be told. Until it can, it tries again every [`SETTLE`].
    pub fn run_teller(&self, mut tell: impl FnMut() -> bool) -> ! {
        loop {
            match self.next(Instant::now()) {
                Next::Idle { version } => self.wait(version, None),
                Next::Settle { left, version } => self.wait(version, Some(left)),
                Next::Tell { version } => {
                    if tell() {
                        self.told(version);
                    } else {
                        self.wait(version, Some(SETTLE));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[cfg(windows)]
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
                r".\here.mp4",
                "sub/inner.mp4",
                "C:/Media/forward.mp4",
                r"C:\Media\.\x\..\y.mp4",
                r"..\..\..\..\top.mp4",
                "C:drive-relative.wav",
                "",
                "  ",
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
                PathBuf::from(r"C:\Users\ü\Music\clip.wav"),
                PathBuf::from(r"C:\Users\ü\up.m4a"),
                PathBuf::from(r"C:\Users\ü\Music\here.mp4"),
                PathBuf::from(r"C:\Users\ü\Music\sub\inner.mp4"),
                PathBuf::from(r"C:\Media\forward.mp4"),
                PathBuf::from(r"C:\Media\y.mp4"),
                PathBuf::from(r"C:\top.mp4"),
                PathBuf::from(&long),
                PathBuf::from(r"\\server\share\x.mp4"),
            ]
        );
        assert!(files_from_args(&args(&["convertit.exe"]), cwd).is_empty());
        assert!(files_from_args(&[], cwd).is_empty());
    }

    #[test]
    fn files_are_told_once_settled_and_taken_whole() {
        let files = LaunchFiles::default();
        let start = Instant::now();
        assert!(matches!(files.next(start), Next::Idle { .. }));
        files.add(Vec::new(), start);
        assert!(matches!(files.next(start), Next::Idle { .. }));

        files.add(vec![PathBuf::from("a.mp4")], start);
        // Another launch may still come: nothing is told or taken yet.
        let soon = start + Duration::from_millis(100);
        assert!(matches!(
            files.next(soon),
            Next::Settle { left, .. } if left == Duration::from_millis(300)
        ));
        assert_eq!(files.settled_count(soon), 0);
        assert!(files.take_settled(soon).is_empty());
        files.add(vec![PathBuf::from("b.mp4")], soon);
        let settled = soon + SETTLE;
        let Next::Tell { version } = files.next(settled) else {
            panic!("{:?}", files.next(settled));
        };
        files.told(version);
        assert!(matches!(files.next(settled), Next::Idle { .. }));
        assert_eq!(files.settled_count(settled), 2);

        // The page could not take them, so it is told again.
        files.retell();
        assert!(matches!(files.next(settled), Next::Tell { .. }));
        assert_eq!(
            files.take_settled(settled),
            [PathBuf::from("a.mp4"), PathBuf::from("b.mp4")]
        );
        assert!(matches!(files.next(settled), Next::Idle { .. }));
        assert!(files.take_settled(settled).is_empty());
    }

    #[test]
    fn a_telling_that_raced_with_a_change_is_repeated() {
        let files = LaunchFiles::default();
        let start = Instant::now();
        files.add(vec![PathBuf::from("a.mp4")], start);
        let later = start + SETTLE;
        let Next::Tell { version } = files.next(later) else {
            panic!();
        };
        // The page could not take them before the teller recorded that it told.
        files.retell();
        files.told(version);
        assert!(matches!(files.next(later), Next::Tell { .. }));
    }

    #[test]
    fn the_teller_retries_until_the_page_can_be_told() {
        let files = std::sync::Arc::new(LaunchFiles::default());
        let past = Instant::now()
            .checked_sub(SETTLE)
            .unwrap_or_else(Instant::now);
        files.add(vec![PathBuf::from("a.mp4")], past);
        let (sent, heard) = std::sync::mpsc::channel();
        let teller = std::sync::Arc::clone(&files);
        std::thread::spawn(move || {
            let mut tries = 0;
            teller.run_teller(move || {
                tries += 1;
                // Not listening the first time, listening the second.
                let told = tries > 1;
                let _ = sent.send(told);
                told
            })
        });
        assert_eq!(heard.recv_timeout(Duration::from_secs(5)), Ok(false));
        assert_eq!(heard.recv_timeout(Duration::from_secs(5)), Ok(true));
        // Told: nothing more until something changes.
        assert!(heard.recv_timeout(SETTLE * 3).is_err());
        files.retell();
        assert_eq!(heard.recv_timeout(Duration::from_secs(5)), Ok(true));
    }
}
