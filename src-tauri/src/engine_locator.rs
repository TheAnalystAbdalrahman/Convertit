//! Finds the local FFmpeg/FFprobe engine and verifies it before first use (#14, #10).
//!
//! The engine is a fixed set of files (two executables and their DLLs) pinned by byte size
//! and SHA-256 in `scripts/dev-media-engine-lock.json`, which is embedded at build time.
//! A directory is used only if every pinned file is present with the exact size and hash.
//! Nothing here downloads, extracts or runs anything.
//!
//! # Where the engine is looked for
//!
//! 1. `CONVERTIT_ENGINE_DIR`, if set. It must be an absolute path, and it is the only place
//!    searched, so a wrong value fails clearly instead of falling back silently.
//! 2. `engine` next to the application executable, then the executable's own directory.
//!
//! # Not provided
//!
//! - The files are verified by path and later started by path. Another process that can
//!   write into the engine directory between the two could swap a file. The supported
//!   layouts are the per-user install folder and a developer's own checkout.
//! - These are development pins. Distribution pins and notices are tracked in #10.

use std::ffi::OsString;
use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use sha2::{Digest, Sha256};

/// The environment variable that names an engine directory explicitly.
pub const ENGINE_DIR_VAR: &str = "CONVERTIT_ENGINE_DIR";

const LOCK_JSON: &str = include_str!("../../scripts/dev-media-engine-lock.json");
const FFMPEG: &str = "ffmpeg.exe";
const FFPROBE: &str = "ffprobe.exe";

/// One pinned engine file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Pin {
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Deserialize)]
struct Lock {
    version: String,
    files: Vec<Pin>,
}

/// A verified engine directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Engine {
    pub dir: PathBuf,
    pub version: String,
}

impl Engine {
    pub fn ffmpeg(&self) -> PathBuf {
        self.dir.join(FFMPEG)
    }

    pub fn ffprobe(&self) -> PathBuf {
        self.dir.join(FFPROBE)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocateError {
    /// The embedded pin list could not be read. A build defect, not a user problem.
    BadPins(String),
    /// `CONVERTIT_ENGINE_DIR` is set to a relative path.
    RelativeOverride,
    /// No searched directory holds the engine at all.
    NotFound { searched: Vec<PathBuf> },
    /// A directory holds the engine, but a file is missing or differs from its pin.
    Mismatch {
        dir: PathBuf,
        file: String,
        reason: String,
    },
}

impl fmt::Display for LocateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadPins(detail) => write!(f, "The media engine pins are unreadable: {detail}"),
            Self::RelativeOverride => {
                write!(f, "{ENGINE_DIR_VAR} must be an absolute folder path.")
            }
            Self::NotFound { .. } => f.write_str(
                "The media engine is missing. Reinstall Convertit, or set up the development engine.",
            ),
            Self::Mismatch { file, reason, .. } => write!(
                f,
                "The media engine file {file} failed verification ({reason}). Reinstall Convertit."
            ),
        }
    }
}

impl std::error::Error for LocateError {}

/// The embedded pin list and engine version.
pub fn pins() -> Result<(String, Vec<Pin>), LocateError> {
    let lock: Lock =
        serde_json::from_str(LOCK_JSON).map_err(|error| LocateError::BadPins(error.to_string()))?;
    let wanted = [FFMPEG, FFPROBE];
    if wanted
        .iter()
        .any(|name| !lock.files.iter().any(|pin| pin.name == *name))
    {
        return Err(LocateError::BadPins("an executable is not pinned".into()));
    }
    for pin in &lock.files {
        let simple = !pin.name.is_empty()
            && pin
                .name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            && !pin.name.starts_with('.');
        let hex = pin.sha256.len() == 64
            && pin
                .sha256
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c));
        if !simple || !hex || pin.bytes == 0 {
            return Err(LocateError::BadPins(format!("invalid entry {}", pin.name)));
        }
    }
    Ok((lock.version, lock.files))
}

/// The directories to search, in order.
pub fn candidate_dirs(
    exe_dir: &Path,
    override_dir: Option<OsString>,
) -> Result<Vec<PathBuf>, LocateError> {
    match override_dir.filter(|value| !value.is_empty()) {
        Some(value) => {
            let dir = PathBuf::from(value);
            if !dir.is_absolute() {
                return Err(LocateError::RelativeOverride);
            }
            Ok(vec![dir])
        }
        None => Ok(vec![exe_dir.join("engine"), exe_dir.to_path_buf()]),
    }
}

/// Finds and verifies the engine for this process. Tests call `locate_in` directly, since
/// they cannot safely change the process environment.
#[cfg_attr(test, allow(dead_code))]
pub fn locate() -> Result<Engine, LocateError> {
    let exe = std::env::current_exe().map_err(|_| LocateError::NotFound {
        searched: Vec::new(),
    })?;
    let exe_dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    let dirs = candidate_dirs(&exe_dir, std::env::var_os(ENGINE_DIR_VAR))?;
    let (version, pins) = pins()?;
    locate_in(&dirs, &version, &pins)
}

/// Uses the first directory that contains the FFprobe executable, then verifies all of it.
/// A directory that holds the engine but fails verification is an error, not a reason to
/// keep searching, so a damaged install is reported instead of masked.
pub fn locate_in(dirs: &[PathBuf], version: &str, pins: &[Pin]) -> Result<Engine, LocateError> {
    for dir in dirs {
        if dir.join(FFPROBE).symlink_metadata().is_ok() {
            verify_dir(dir, pins)?;
            return Ok(Engine {
                dir: dir.clone(),
                version: version.to_string(),
            });
        }
    }
    Err(LocateError::NotFound {
        searched: dirs.to_vec(),
    })
}

/// Checks every pinned file in `dir`: a regular file (not a link) of the pinned size and hash.
pub fn verify_dir(dir: &Path, pins: &[Pin]) -> Result<(), LocateError> {
    for pin in pins {
        let mismatch = |reason: &str| LocateError::Mismatch {
            dir: dir.to_path_buf(),
            file: pin.name.clone(),
            reason: reason.to_string(),
        };
        let path = dir.join(&pin.name);
        let meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(mismatch("missing"));
            }
            Err(_) => return Err(mismatch("unreadable")),
        };
        if !meta.file_type().is_file() {
            return Err(mismatch("not a regular file"));
        }
        if meta.len() != pin.bytes {
            return Err(mismatch("unexpected size"));
        }
        let digest = sha256_file(&path, pin.bytes).map_err(|_| mismatch("unreadable"))?;
        if digest != pin.sha256 {
            return Err(mismatch("unexpected contents"));
        }
    }
    Ok(())
}

/// Hashes at most `limit + 1` bytes, so a file that grows after the size check still fails.
fn sha256_file(path: &Path, limit: u64) -> io::Result<String> {
    let mut reader = File::open(path)?.take(limit.saturating_add(1));
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 0xf)] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A fresh directory created exclusively by this test run; removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let base = std::env::temp_dir();
            loop {
                let n = NEXT.fetch_add(1, Ordering::Relaxed);
                let dir = base.join(format!(
                    "convertit-engine-test-{}-{n}-ü 音",
                    std::process::id()
                ));
                match fs::create_dir(&dir) {
                    Ok(()) => return Self(dir),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("temp dir: {error}"),
                }
            }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn pin_for(name: &str, contents: &[u8]) -> Pin {
        let mut hasher = Sha256::new();
        hasher.update(contents);
        Pin {
            name: name.into(),
            bytes: contents.len() as u64,
            sha256: hex(&hasher.finalize()),
        }
    }

    fn fake_engine(dir: &Path) -> Vec<Pin> {
        let files: [(&str, &[u8]); 3] = [
            (FFMPEG, b"ffmpeg bytes"),
            (FFPROBE, b"ffprobe bytes"),
            ("avutil-61.dll", b"dll bytes"),
        ];
        files
            .iter()
            .map(|(name, contents)| {
                fs::write(dir.join(name), contents).unwrap();
                pin_for(name, contents)
            })
            .collect()
    }

    #[test]
    fn embedded_pins_parse_and_include_both_executables() {
        let (version, pins) = pins().expect("embedded lock parses");
        assert!(!version.is_empty());
        assert!(pins.iter().any(|pin| pin.name == FFMPEG));
        assert!(pins.iter().any(|pin| pin.name == FFPROBE));
    }

    #[test]
    fn hex_matches_known_sha256() {
        let mut hasher = Sha256::new();
        hasher.update(b"abc");
        assert_eq!(
            hex(&hasher.finalize()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn verified_directory_is_used() {
        let temp = TempDir::new();
        let pins = fake_engine(&temp.0);
        let engine = locate_in(std::slice::from_ref(&temp.0), "v1", &pins).expect("verifies");
        assert_eq!(engine.ffprobe(), temp.0.join(FFPROBE));
        assert_eq!(engine.ffmpeg(), temp.0.join(FFMPEG));
        assert_eq!(engine.version, "v1");
    }

    #[test]
    fn first_directory_with_ffprobe_wins_and_empty_ones_are_skipped() {
        let empty = TempDir::new();
        let real = TempDir::new();
        let pins = fake_engine(&real.0);
        let engine = locate_in(&[empty.0.clone(), real.0.clone()], "v1", &pins).unwrap();
        assert_eq!(engine.dir, real.0);
    }

    #[test]
    fn missing_engine_lists_searched_directories() {
        let empty = TempDir::new();
        let pins = vec![pin_for(FFPROBE, b"x")];
        match locate_in(std::slice::from_ref(&empty.0), "v1", &pins) {
            Err(LocateError::NotFound { searched }) => assert_eq!(searched, vec![empty.0.clone()]),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn damaged_engine_is_reported_not_skipped() {
        let damaged = TempDir::new();
        let good = TempDir::new();
        let pins = fake_engine(&damaged.0);
        fake_engine(&good.0);
        // Same size, different contents.
        fs::write(damaged.0.join("avutil-61.dll"), b"DLL bytes").unwrap();
        match locate_in(&[damaged.0.clone(), good.0.clone()], "v1", &pins) {
            Err(LocateError::Mismatch { file, reason, .. }) => {
                assert_eq!(file, "avutil-61.dll");
                assert_eq!(reason, "unexpected contents");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn missing_dll_and_wrong_size_are_mismatches() {
        let temp = TempDir::new();
        let pins = fake_engine(&temp.0);
        fs::write(temp.0.join(FFMPEG), b"longer ffmpeg bytes").unwrap();
        assert!(matches!(
            verify_dir(&temp.0, &pins),
            Err(LocateError::Mismatch { ref reason, .. }) if reason == "unexpected size"
        ));
        fake_engine(&temp.0);
        fs::remove_file(temp.0.join("avutil-61.dll")).unwrap();
        assert!(matches!(
            verify_dir(&temp.0, &pins),
            Err(LocateError::Mismatch { ref reason, .. }) if reason == "missing"
        ));
    }

    #[test]
    fn directory_in_place_of_a_file_is_rejected() {
        let temp = TempDir::new();
        let pins = fake_engine(&temp.0);
        fs::remove_file(temp.0.join("avutil-61.dll")).unwrap();
        fs::create_dir(temp.0.join("avutil-61.dll")).unwrap();
        assert!(matches!(
            verify_dir(&temp.0, &pins),
            Err(LocateError::Mismatch { ref reason, .. }) if reason == "not a regular file"
        ));
    }

    #[test]
    fn override_must_be_absolute_and_is_the_only_candidate() {
        let exe_dir = std::env::temp_dir();
        assert_eq!(
            candidate_dirs(&exe_dir, Some(OsString::from("relative\\engine"))),
            Err(LocateError::RelativeOverride)
        );
        let absolute = exe_dir.join("my engine");
        assert_eq!(
            candidate_dirs(&exe_dir, Some(absolute.clone().into_os_string())).unwrap(),
            vec![absolute]
        );
        assert_eq!(
            candidate_dirs(&exe_dir, None).unwrap(),
            vec![exe_dir.join("engine"), exe_dir.clone()]
        );
        assert_eq!(
            candidate_dirs(&exe_dir, Some(OsString::new())).unwrap(),
            vec![exe_dir.join("engine"), exe_dir]
        );
    }

    /// Verifies the real development engine when `CONVERTIT_ENGINE_DIR` names one.
    #[test]
    fn real_development_engine_verifies_when_configured() {
        let Some(dir) = std::env::var_os(ENGINE_DIR_VAR) else {
            return;
        };
        let (version, pins) = pins().unwrap();
        let engine = locate_in(&[PathBuf::from(dir)], &version, &pins).expect("dev engine");
        assert!(engine.ffprobe().is_file());
    }
}
