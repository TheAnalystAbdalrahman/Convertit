//! Finds the local FFmpeg/FFprobe engine and verifies it before first use (#14, #10).
//!
//! The engine is a fixed set of files (two executables and their DLLs) pinned by byte size
//! and SHA-256 in `scripts/dev-media-engine-lock.json`, which is embedded at build time.
//! A directory is used only if every pinned file is present with the exact size and hash.
//! Nothing here downloads, extracts or runs anything.
//!
//! # Where the engine is looked for
//!
//! 1. `CONVERTIT_ENGINE_DIR`, if set. It must be a local drive path (`C:\...`), and it is
//!    the only place searched, so a wrong value fails clearly instead of falling back.
//! 2. `engine` next to the application executable, then the executable's own directory.
//!
//! UNC shares, device paths and relative paths are never searched, so verification never
//! reads over the network. A directory that holds any pinned file, or one whose entry for
//! a pinned file cannot be read, is verified as a whole; if that fails, the search stops
//! with the error instead of moving on, so a damaged install is reported, not masked.
//! A dedicated engine folder (the override or `engine`) must also hold no other `.exe` or
//! `.dll`, so a stray library cannot be loaded beside the engine. The executable's own
//! directory necessarily holds the app's files, so only the pinned files are checked there.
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
    /// `CONVERTIT_ENGINE_DIR` is not a local drive path.
    InvalidOverride,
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
            Self::InvalidOverride => {
                write!(f, "{ENGINE_DIR_VAR} must be a folder path on a local drive.")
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
    parse_pins(LOCK_JSON, &[FFMPEG, FFPROBE])
}

/// Reads a lock file's version and pins, and checks that each of `executables` is pinned.
/// The PDF engine's lock is read the same way.
pub(crate) fn parse_pins(
    json: &str,
    executables: &[&str],
) -> Result<(String, Vec<Pin>), LocateError> {
    let bad = |detail: String| Err(LocateError::BadPins(detail));
    let lock: Lock =
        serde_json::from_str(json).map_err(|error| LocateError::BadPins(error.to_string()))?;
    if lock.version.trim().is_empty() {
        return bad("the engine version is empty".into());
    }
    if executables
        .iter()
        .any(|name| !lock.files.iter().any(|pin| pin.name == *name))
    {
        return bad("an executable is not pinned".into());
    }
    let mut seen = std::collections::HashSet::new();
    for pin in &lock.files {
        let simple = !pin.name.is_empty()
            && pin
                .name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            && !pin.name.starts_with('.')
            && !pin.name.ends_with('.');
        let hex = pin.sha256.len() == 64
            && pin
                .sha256
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c));
        if !simple || !hex || pin.bytes == 0 {
            return bad(format!("invalid entry {}", pin.name));
        }
        // Windows names are case-insensitive.
        if !seen.insert(pin.name.to_ascii_lowercase()) {
            return bad(format!("{} is pinned twice", pin.name));
        }
    }
    Ok((lock.version, lock.files))
}

/// One directory to search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub dir: PathBuf,
    /// A dedicated engine folder: no `.exe` or `.dll` other than the pinned ones.
    pub exclusive: bool,
}

/// Whether `path` is an absolute path on a local drive letter (`C:\...` or `\\?\C:\...`).
/// UNC shares, device namespaces and relative or drive-relative paths are not.
pub fn is_local_drive_path(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    let mut components = path.components();
    matches!(
        components.next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    ) && matches!(components.next(), Some(Component::RootDir))
        && components.all(|c| matches!(c, Component::Normal(_)))
}

/// The directories to search, in order. `exe_dir` is only consulted without an override.
pub fn candidate_dirs(
    exe_dir: impl FnOnce() -> Option<PathBuf>,
    override_dir: Option<OsString>,
) -> Result<Vec<Candidate>, LocateError> {
    if let Some(value) = override_dir.filter(|value| !value.is_empty()) {
        let dir = PathBuf::from(value);
        if !is_local_drive_path(&dir) {
            return Err(LocateError::InvalidOverride);
        }
        return Ok(vec![Candidate {
            dir,
            exclusive: true,
        }]);
    }
    let not_found = || LocateError::NotFound {
        searched: Vec::new(),
    };
    let exe_dir = exe_dir().ok_or_else(not_found)?;
    if !is_local_drive_path(&exe_dir) {
        return Err(not_found());
    }
    Ok(vec![
        Candidate {
            dir: exe_dir.join("engine"),
            exclusive: true,
        },
        Candidate {
            dir: exe_dir,
            exclusive: false,
        },
    ])
}

/// Finds and verifies the engine for this process. Tests call `locate_in` directly, since
/// they cannot safely change the process environment.
#[cfg_attr(test, allow(dead_code))]
pub fn locate() -> Result<Engine, LocateError> {
    let exe_dir = || {
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf))
    };
    let candidates = candidate_dirs(exe_dir, std::env::var_os(ENGINE_DIR_VAR))?;
    let (version, pins) = pins()?;
    locate_in(&candidates, &version, &pins)
}

/// Verifies the first candidate that holds any part of the engine. A candidate that holds
/// part of it but fails verification is an error, not a reason to keep searching.
pub fn locate_in(
    candidates: &[Candidate],
    version: &str,
    pins: &[Pin],
) -> Result<Engine, LocateError> {
    for candidate in candidates {
        let holds_engine =
            pins.iter().any(
                |pin| match candidate.dir.join(&pin.name).symlink_metadata() {
                    Ok(_) => true,
                    Err(error) => error.kind() != io::ErrorKind::NotFound,
                },
            );
        if holds_engine {
            verify_dir(&candidate.dir, pins, candidate.exclusive)?;
            return Ok(Engine {
                dir: candidate.dir.clone(),
                version: version.to_string(),
            });
        }
    }
    Err(LocateError::NotFound {
        searched: candidates.iter().map(|c| c.dir.clone()).collect(),
    })
}

/// Checks every pinned file in `dir`: a regular file (not a link) of the pinned size and
/// hash. With `exclusive`, any other `.exe` or `.dll` in `dir` is also a mismatch.
pub fn verify_dir(dir: &Path, pins: &[Pin], exclusive: bool) -> Result<(), LocateError> {
    let mismatch = |file: &str, reason: &str| LocateError::Mismatch {
        dir: dir.to_path_buf(),
        file: file.to_string(),
        reason: reason.to_string(),
    };
    if exclusive {
        let entries = std::fs::read_dir(dir).map_err(|_| mismatch(".", "unreadable folder"))?;
        for entry in entries {
            let name = entry
                .map_err(|_| mismatch(".", "unreadable folder"))?
                .file_name();
            let name = name.to_string_lossy();
            let lower = name.to_ascii_lowercase();
            let code = lower.ends_with(".dll") || lower.ends_with(".exe");
            if code && !pins.iter().any(|pin| pin.name.eq_ignore_ascii_case(&name)) {
                return Err(mismatch(&name, "unexpected file"));
            }
        }
    }
    for pin in pins {
        let path = dir.join(&pin.name);
        let meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(mismatch(&pin.name, "missing"));
            }
            Err(_) => return Err(mismatch(&pin.name, "unreadable")),
        };
        if !meta.file_type().is_file() {
            return Err(mismatch(&pin.name, "not a regular file"));
        }
        if meta.len() != pin.bytes {
            return Err(mismatch(&pin.name, "unexpected size"));
        }
        let digest =
            sha256_file(&path, pin.bytes).map_err(|_| mismatch(&pin.name, "unreadable"))?;
        if digest != pin.sha256 {
            return Err(mismatch(&pin.name, "unexpected contents"));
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

    const MEDIA: &[&str] = &[FFMPEG, FFPROBE];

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

    fn only(dir: &Path) -> Vec<Candidate> {
        vec![Candidate {
            dir: dir.to_path_buf(),
            exclusive: true,
        }]
    }

    #[test]
    fn embedded_pins_parse_and_include_both_executables() {
        let (version, pins) = pins().expect("embedded lock parses");
        assert!(!version.is_empty());
        assert!(pins.iter().any(|pin| pin.name == FFMPEG));
        assert!(pins.iter().any(|pin| pin.name == FFPROBE));
    }

    #[test]
    fn bad_pin_lists_are_rejected() {
        let sha = "a".repeat(64);
        let entry = |name: &str| format!(r#"{{"name":"{name}","bytes":1,"sha256":"{sha}"}}"#);
        let lock = |version: &str, names: &[&str]| {
            let files: Vec<_> = names.iter().map(|name| entry(name)).collect();
            format!(r#"{{"version":"{version}","files":[{}]}}"#, files.join(","))
        };
        assert!(parse_pins(&lock("v1", &[FFMPEG, FFPROBE]), MEDIA).is_ok());
        for bad in [
            lock(" ", &[FFMPEG, FFPROBE]),
            lock("v1", &[FFMPEG]),
            lock("v1", &[FFMPEG, FFPROBE, "FFMPEG.EXE"]),
            lock("v1", &[FFMPEG, FFPROBE, "x.dll."]),
            lock("v1", &[FFMPEG, FFPROBE, "..\\x.dll"]),
            lock("v1", &[FFMPEG, FFPROBE, ".hidden.dll"]),
            "not json".to_string(),
        ] {
            assert!(
                matches!(parse_pins(&bad, MEDIA), Err(LocateError::BadPins(_))),
                "{bad}"
            );
        }
        let short_hash = r#"{"version":"v1","files":[{"name":"ffmpeg.exe","bytes":1,"sha256":"ab"},{"name":"ffprobe.exe","bytes":1,"sha256":"ab"}]}"#;
        assert!(matches!(
            parse_pins(short_hash, MEDIA),
            Err(LocateError::BadPins(_))
        ));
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
        let engine = locate_in(&only(&temp.0), "v1", &pins).expect("verifies");
        assert_eq!(engine.ffprobe(), temp.0.join(FFPROBE));
        assert_eq!(engine.ffmpeg(), temp.0.join(FFMPEG));
        assert_eq!(engine.version, "v1");
    }

    #[test]
    fn first_directory_with_any_engine_file_wins_and_empty_ones_are_skipped() {
        let empty = TempDir::new();
        let real = TempDir::new();
        let pins = fake_engine(&real.0);
        let mut candidates = only(&empty.0);
        candidates.extend(only(&real.0));
        let engine = locate_in(&candidates, "v1", &pins).unwrap();
        assert_eq!(engine.dir, real.0);
    }

    #[test]
    fn missing_engine_lists_searched_directories() {
        let empty = TempDir::new();
        let pins = vec![pin_for(FFPROBE, b"x")];
        match locate_in(&only(&empty.0), "v1", &pins) {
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
        let mut candidates = only(&damaged.0);
        candidates.extend(only(&good.0));
        // Same size, different contents.
        fs::write(damaged.0.join("avutil-61.dll"), b"DLL bytes").unwrap();
        match locate_in(&candidates, "v1", &pins) {
            Err(LocateError::Mismatch { file, reason, .. }) => {
                assert_eq!(file, "avutil-61.dll");
                assert_eq!(reason, "unexpected contents");
            }
            other => panic!("unexpected {other:?}"),
        }
        // Without FFprobe, the remaining files still mark the folder as the engine.
        fake_engine(&damaged.0);
        fs::remove_file(damaged.0.join(FFPROBE)).unwrap();
        match locate_in(&candidates, "v1", &pins) {
            Err(LocateError::Mismatch { file, reason, .. }) => {
                assert_eq!(file, FFPROBE);
                assert_eq!(reason, "missing");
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
            verify_dir(&temp.0, &pins, true),
            Err(LocateError::Mismatch { ref reason, .. }) if reason == "unexpected size"
        ));
        fake_engine(&temp.0);
        fs::remove_file(temp.0.join("avutil-61.dll")).unwrap();
        assert!(matches!(
            verify_dir(&temp.0, &pins, true),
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
            verify_dir(&temp.0, &pins, true),
            Err(LocateError::Mismatch { ref reason, .. }) if reason == "not a regular file"
        ));
    }

    #[test]
    fn dedicated_folders_reject_stray_code_but_the_app_folder_does_not() {
        let temp = TempDir::new();
        let pins = fake_engine(&temp.0);
        fs::write(temp.0.join("notes.txt"), b"fine").unwrap();
        assert_eq!(verify_dir(&temp.0, &pins, true), Ok(()));
        fs::write(temp.0.join("WINMM.DLL"), b"stray").unwrap();
        assert!(matches!(
            verify_dir(&temp.0, &pins, true),
            Err(LocateError::Mismatch { ref file, ref reason, .. })
                if file == "WINMM.DLL" && reason == "unexpected file"
        ));
        assert_eq!(verify_dir(&temp.0, &pins, false), Ok(()));
    }

    #[test]
    fn only_local_drive_paths_are_accepted() {
        for good in [
            r"C:\engine",
            r"\\?\C:\engine",
            r"D:\Programme ü\Convertit\engine",
        ] {
            assert!(is_local_drive_path(Path::new(good)), "{good}");
        }
        for bad in [
            r"\\server\share\engine",
            r"\\?\UNC\server\share\engine",
            r"\\.\C:\engine",
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\engine",
            r"C:relative",
            r"\rooted",
            r"relative\engine",
            r"C:\engine\..\other",
            "",
        ] {
            assert!(!is_local_drive_path(Path::new(bad)), "{bad}");
        }
    }

    #[test]
    fn override_must_be_local_and_is_the_only_candidate() {
        let exe_dir = PathBuf::from(r"C:\Program Files\Convertit");
        let never = || -> Option<PathBuf> { panic!("not consulted with an override") };
        for bad in [r"relative\engine", r"\\server\share\engine"] {
            assert_eq!(
                candidate_dirs(never, Some(OsString::from(bad))),
                Err(LocateError::InvalidOverride)
            );
        }
        let absolute = PathBuf::from(r"D:\my engine");
        assert_eq!(
            candidate_dirs(never, Some(absolute.clone().into_os_string())).unwrap(),
            only(&absolute)
        );
        let defaults = vec![
            Candidate {
                dir: exe_dir.join("engine"),
                exclusive: true,
            },
            Candidate {
                dir: exe_dir.clone(),
                exclusive: false,
            },
        ];
        assert_eq!(
            candidate_dirs(|| Some(exe_dir.clone()), None).unwrap(),
            defaults
        );
        assert_eq!(
            candidate_dirs(|| Some(exe_dir.clone()), Some(OsString::new())).unwrap(),
            defaults
        );
        for unusable in [
            None,
            Some(PathBuf::new()),
            Some(PathBuf::from(r"\\srv\s\app")),
        ] {
            assert!(matches!(
                candidate_dirs(|| unusable, None),
                Err(LocateError::NotFound { .. })
            ));
        }
    }

    /// Verifies the real development engine when `CONVERTIT_ENGINE_DIR` names one.
    #[test]
    fn real_development_engine_verifies_when_configured() {
        let configured = std::env::var_os(ENGINE_DIR_VAR).filter(|value| !value.is_empty());
        if configured.is_none() {
            return;
        }
        let candidates = candidate_dirs(|| None, configured).expect("valid override");
        let (version, pins) = pins().unwrap();
        let engine = locate_in(&candidates, &version, &pins).expect("dev engine");
        assert!(engine.ffprobe().is_file());
    }
}
