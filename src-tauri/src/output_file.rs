//! Reserve an output file and publish it without overwriting anything (#8).
//!
//! A job first reserves a hidden temporary sibling with exclusive creation, lets the
//! engine write into it, and then publishes it under the first free final name. The
//! publish step uses an OS move that refuses an existing destination, so a file that
//! appears after planning is never replaced; the next candidate is tried instead.
//! If the job fails or is cancelled, dropping the reservation removes only the
//! temporary file it created.

use std::fmt;
use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_RESERVE_ATTEMPTS: u32 = 100;
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublishError {
    /// Every candidate name was already taken.
    NoFreeName,
    /// A candidate was outside the reservation's folder.
    OtherFolder,
    Io(io::ErrorKind),
}

impl fmt::Display for PublishError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoFreeName => {
                f.write_str("No free output name is left in the destination folder.")
            }
            Self::OtherFolder => {
                f.write_str("The output must be saved next to its temporary file.")
            }
            Self::Io(kind) => write!(f, "The output could not be saved ({kind})."),
        }
    }
}

impl std::error::Error for PublishError {}

/// A temporary output file owned by one job. Dropping it unpublished deletes it.
#[derive(Debug)]
pub struct ReservedOutput {
    temp: PathBuf,
    published: bool,
}

impl ReservedOutput {
    /// Creates an empty, uniquely named temporary file in `dir`, which must be absolute.
    pub fn create(dir: &Path) -> io::Result<Self> {
        if !dir.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "output folder must be absolute",
            ));
        }
        for _ in 0..MAX_RESERVE_ATTEMPTS {
            let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let temp = dir.join(format!(".convertit-{}-{n}.part", std::process::id()));
            match OpenOptions::new().write(true).create_new(true).open(&temp) {
                Ok(_) => {
                    return Ok(Self {
                        temp,
                        published: false,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "no free temporary name",
        ))
    }

    /// Where the engine should write. Overwriting this one file is allowed.
    pub fn temp_path(&self) -> &Path {
        &self.temp
    }

    /// Moves the temporary file to the first candidate that does not exist yet.
    /// Candidates must be in the same folder. Existing files are never replaced.
    pub fn publish_first_free<I>(mut self, candidates: I) -> Result<PathBuf, PublishError>
    where
        I: IntoIterator<Item = PathBuf>,
    {
        for candidate in candidates {
            if candidate.parent() != self.temp.parent() {
                return Err(PublishError::OtherFolder);
            }
            match move_no_replace(&self.temp, &candidate) {
                Ok(()) => {
                    self.published = true;
                    return Ok(candidate);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(PublishError::Io(error.kind())),
            }
        }
        Err(PublishError::NoFreeName)
    }
}

impl Drop for ReservedOutput {
    fn drop(&mut self) {
        if !self.published {
            let _ = std::fs::remove_file(&self.temp);
        }
    }
}

/// `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING` or `MOVEFILE_COPY_ALLOWED`: it
/// fails with `ERROR_ALREADY_EXISTS` when the destination exists, case-insensitively.
#[cfg(windows)]
fn move_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};

    let wide = |path: &Path| -> Vec<u16> {
        verbatim(path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    };
    let (from, to) = (wide(from), wide(to));
    // SAFETY: both buffers are NUL-terminated UTF-16 and outlive the call.
    let moved = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) };
    if moved == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Elsewhere, linking fails if the destination exists; the temporary name is then removed.
#[cfg(not(windows))]
fn move_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::hard_link(from, to)?;
    std::fs::remove_file(from)
}

/// Adds the `\\?\` prefix so paths longer than MAX_PATH work with `MoveFileExW`.
#[cfg(windows)]
fn verbatim(path: &Path) -> std::ffi::OsString {
    use std::ffi::OsString;
    let raw = path.as_os_str().to_string_lossy();
    let mut out = OsString::new();
    if raw.starts_with(r"\\?\") || raw.starts_with(r"\\.\") {
        out.push(path.as_os_str());
    } else if let Some(share) = raw.strip_prefix(r"\\") {
        out.push(r"\\?\UNC\");
        out.push(share);
    } else {
        out.push(r"\\?\");
        out.push(path.as_os_str());
    }
    out
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::{Arc, Barrier};

    /// A fresh folder under the system temp directory, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("convertit-test-{label}-{}-{n}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
        fn file(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn publishes_the_written_file_under_a_free_name() {
        let dir = TempDir::new("publish");
        let reserved = ReservedOutput::create(&dir.0).unwrap();
        assert!(reserved.temp_path().exists());
        fs::write(reserved.temp_path(), b"converted").unwrap();
        let target = dir.file("two aac tracks ü 音.mp3");
        let published = reserved.publish_first_free([target.clone()]).unwrap();
        assert_eq!(published, target);
        assert_eq!(fs::read(&target).unwrap(), b"converted");
        assert_eq!(names(&dir.0), ["two aac tracks ü 音.mp3"]);
    }

    #[test]
    fn never_replaces_an_existing_file_including_case_only_matches() {
        let dir = TempDir::new("existing");
        fs::write(dir.file("song.mp3"), b"original").unwrap();
        fs::write(dir.file("song (1).mp3"), b"also original").unwrap();
        let reserved = ReservedOutput::create(&dir.0).unwrap();
        fs::write(reserved.temp_path(), b"new").unwrap();
        let published = reserved
            .publish_first_free([
                dir.file("song.mp3"),
                dir.file("SONG (1).MP3"),
                dir.file("song (2).mp3"),
            ])
            .unwrap();
        assert_eq!(published, dir.file("song (2).mp3"));
        assert_eq!(fs::read(dir.file("song.mp3")).unwrap(), b"original");
        assert_eq!(
            fs::read(dir.file("song (1).mp3")).unwrap(),
            b"also original"
        );
        assert_eq!(fs::read(dir.file("song (2).mp3")).unwrap(), b"new");
    }

    #[test]
    fn failure_and_cancellation_remove_only_the_reserved_file() {
        let dir = TempDir::new("cleanup");
        fs::write(dir.file("keep.mp3"), b"keep").unwrap();
        let reserved = ReservedOutput::create(&dir.0).unwrap();
        let result = reserved.publish_first_free([dir.file("keep.mp3")]);
        assert_eq!(result, Err(PublishError::NoFreeName));
        drop(ReservedOutput::create(&dir.0).unwrap()); // A cancelled job.
        assert_eq!(names(&dir.0), ["keep.mp3"]);
        assert_eq!(fs::read(dir.file("keep.mp3")).unwrap(), b"keep");
    }

    #[test]
    fn rejects_candidates_in_another_folder() {
        let dir = TempDir::new("folder");
        let other = TempDir::new("other");
        let reserved = ReservedOutput::create(&dir.0).unwrap();
        let result = reserved.publish_first_free([other.file("a.mp3")]);
        assert_eq!(result, Err(PublishError::OtherFolder));
        assert!(names(&dir.0).is_empty() && names(&other.0).is_empty());
    }

    #[test]
    fn concurrent_jobs_never_share_a_name() {
        let dir = TempDir::new("race");
        let barrier = Arc::new(Barrier::new(8));
        let workers: Vec<_> = (0..8)
            .map(|i| {
                let (dir, barrier) = (dir.0.clone(), Arc::clone(&barrier));
                std::thread::spawn(move || {
                    let reserved = ReservedOutput::create(&dir).unwrap();
                    fs::write(reserved.temp_path(), i.to_string()).unwrap();
                    let candidates: Vec<_> =
                        (0..8).map(|n| dir.join(format!("out {n}.mp3"))).collect();
                    barrier.wait();
                    reserved.publish_first_free(candidates).unwrap()
                })
            })
            .collect();
        let mut published: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
        published.sort();
        published.dedup();
        assert_eq!(published.len(), 8);
        assert_eq!(names(&dir.0).len(), 8);
    }

    #[test]
    fn works_beyond_max_path() {
        let dir = TempDir::new("long");
        let deep = dir.0.join("d".repeat(120)).join("e".repeat(120));
        fs::create_dir_all(&deep).unwrap();
        let reserved = ReservedOutput::create(&deep).unwrap();
        let target = deep.join(format!("{}.mp3", "f".repeat(60)));
        assert!(target.as_os_str().len() > 260);
        assert_eq!(
            reserved.publish_first_free([target.clone()]).unwrap(),
            target
        );
        assert!(target.exists());
    }

    #[test]
    fn reports_missing_and_relative_folders() {
        let dir = TempDir::new("missing");
        let missing = ReservedOutput::create(&dir.file("nope")).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        let relative = ReservedOutput::create(Path::new("out")).unwrap_err();
        assert_eq!(relative.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn verbatim_handles_drive_unc_and_prefixed_paths() {
        assert_eq!(verbatim(Path::new(r"C:\a\b.mp3")), r"\\?\C:\a\b.mp3");
        assert_eq!(
            verbatim(Path::new(r"\\srv\share\b.mp3")),
            r"\\?\UNC\srv\share\b.mp3"
        );
        assert_eq!(verbatim(Path::new(r"\\?\C:\a")), r"\\?\C:\a");
    }
}
