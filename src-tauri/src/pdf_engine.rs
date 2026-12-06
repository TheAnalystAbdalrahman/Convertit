//! Finds the local qpdf engine and verifies it before first use (#9).
//!
//! qpdf is pinned like the media engine: by name, byte size and SHA-256 in
//! `scripts/dev-pdf-engine-lock.json`, embedded at build time. It is verified by the same
//! rules as the media engine (see `engine_locator`): every pinned file must be a regular file
//! of the exact size and hash, and the folder may hold no other `.exe` or `.dll`. Nothing here
//! downloads, extracts or runs anything.
//!
//! # Where qpdf is looked for
//!
//! 1. `CONVERTIT_PDF_ENGINE_DIR`, if set. It must be a local drive path (`C:\...`), and it is
//!    the only place searched.
//! 2. Otherwise `pdf-engine` next to the application executable, and nowhere else. Unlike the
//!    media engine, the executable's own folder is not searched: qpdf's Microsoft C++ runtime
//!    files have common names, and a copy there that belongs to the app would make that folder
//!    look like a damaged qpdf.

// The PDF tools (#21, #22, #26) are the first callers. Until they land, only tests use this.
#![cfg_attr(not(test), allow(dead_code))]

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::engine_locator::{self, Candidate, LocateError, Pin};

/// The environment variable that names a qpdf folder explicitly.
pub const PDF_ENGINE_DIR_VAR: &str = "CONVERTIT_PDF_ENGINE_DIR";

const LOCK_JSON: &str = include_str!("../../scripts/dev-pdf-engine-lock.json");
const QPDF: &str = "qpdf.exe";
const FOLDER: &str = "pdf-engine";

/// A verified qpdf folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfEngine {
    pub dir: PathBuf,
    pub version: String,
}

impl PdfEngine {
    pub fn qpdf(&self) -> PathBuf {
        self.dir.join(QPDF)
    }
}

/// Why qpdf could not be used, worded for the PDF tools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfEngineError(pub LocateError);

impl fmt::Display for PdfEngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            LocateError::BadPins(detail) => {
                write!(f, "The PDF engine pins are unreadable: {detail}")
            }
            LocateError::InvalidOverride => {
                write!(
                    f,
                    "{PDF_ENGINE_DIR_VAR} must be a folder path on a local drive."
                )
            }
            LocateError::NotFound { .. } => f.write_str(
                "The PDF engine is missing. Reinstall Convertit, or set up the development engine.",
            ),
            LocateError::Mismatch { file, reason, .. } => write!(
                f,
                "The PDF engine file {file} failed verification ({reason}). Reinstall Convertit."
            ),
        }
    }
}

impl std::error::Error for PdfEngineError {}

/// The embedded pin list and qpdf version.
pub fn pins() -> Result<(String, Vec<Pin>), PdfEngineError> {
    engine_locator::parse_pins(LOCK_JSON, &[QPDF]).map_err(PdfEngineError)
}

/// The folders to search, in order. `exe_dir` is only consulted without an override.
pub fn candidate_dirs(
    exe_dir: impl FnOnce() -> Option<PathBuf>,
    override_dir: Option<OsString>,
) -> Result<Vec<Candidate>, PdfEngineError> {
    if let Some(value) = override_dir.filter(|value| !value.is_empty()) {
        let dir = PathBuf::from(value);
        if !engine_locator::is_local_drive_path(&dir) {
            return Err(PdfEngineError(LocateError::InvalidOverride));
        }
        return Ok(vec![Candidate {
            dir,
            exclusive: true,
        }]);
    }
    let exe_dir = exe_dir()
        .filter(|dir| engine_locator::is_local_drive_path(dir))
        .ok_or(PdfEngineError(LocateError::NotFound {
            searched: Vec::new(),
        }))?;
    Ok(vec![Candidate {
        dir: exe_dir.join(FOLDER),
        exclusive: true,
    }])
}

/// Finds and verifies qpdf for this process. Tests call `locate_in` directly, since they
/// cannot safely change the process environment.
#[cfg_attr(test, allow(dead_code))]
pub fn locate() -> Result<PdfEngine, PdfEngineError> {
    let exe_dir = || {
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf))
    };
    let candidates = candidate_dirs(exe_dir, std::env::var_os(PDF_ENGINE_DIR_VAR))?;
    let (version, pins) = pins()?;
    locate_in(&candidates, &version, &pins)
}

/// Verifies the first candidate that holds any pinned file; see `engine_locator::locate_in`.
pub fn locate_in(
    candidates: &[Candidate],
    version: &str,
    pins: &[Pin],
) -> Result<PdfEngine, PdfEngineError> {
    engine_locator::locate_in(candidates, version, pins)
        .map(|engine| PdfEngine {
            dir: engine.dir,
            version: engine.version,
        })
        .map_err(PdfEngineError)
}

/// The verified qpdf, found once. A failure is not cached, so a repaired install is picked up
/// on the next attempt without restarting the app.
#[derive(Default)]
pub struct PdfEngineCache(Mutex<Option<PdfEngine>>);

impl PdfEngineCache {
    /// Returns the cached engine, or locates and verifies it. Blocking: verification hashes
    /// the engine files.
    #[cfg_attr(test, allow(dead_code))]
    pub fn get(&self) -> Result<PdfEngine, String> {
        self.get_with(locate)
    }

    fn get_with(
        &self,
        locate: impl FnOnce() -> Result<PdfEngine, PdfEngineError>,
    ) -> Result<PdfEngine, String> {
        let mut cached = self
            .0
            .lock()
            .map_err(|_| "The PDF engine state is unavailable.".to_string())?;
        if let Some(engine) = cached.as_ref() {
            return Ok(engine.clone());
        }
        let engine = locate().map_err(|error| error.to_string())?;
        *cached = Some(engine.clone());
        Ok(engine)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io;
    use std::sync::atomic::{AtomicU32, Ordering};

    use sha2::{Digest, Sha256};

    /// A fresh directory created exclusively by this test run; removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let base = std::env::temp_dir();
            loop {
                let n = NEXT.fetch_add(1, Ordering::Relaxed);
                let dir = base.join(format!(
                    "convertit-pdf-engine-test-{}-{n}-ü 音",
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

    fn fake_engine(dir: &Path) -> Vec<Pin> {
        let files: [(&str, &[u8]); 2] = [(QPDF, b"qpdf bytes"), ("qpdf30.dll", b"dll bytes")];
        files
            .iter()
            .map(|(name, contents)| {
                fs::write(dir.join(name), contents).unwrap();
                let digest = Sha256::digest(contents);
                Pin {
                    name: (*name).into(),
                    bytes: contents.len() as u64,
                    sha256: digest.iter().map(|byte| format!("{byte:02x}")).collect(),
                }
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
    fn embedded_pins_name_all_five_files_and_the_version() {
        let (version, pins) = pins().expect("embedded lock parses");
        assert_eq!(version, "12.4.3");
        // A missing runtime pin would make the real five-file folder fail as "unexpected file".
        let mut names: Vec<&str> = pins.iter().map(|pin| pin.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "msvcp140.dll",
                QPDF,
                "qpdf30.dll",
                "vcruntime140.dll",
                "vcruntime140_1.dll"
            ]
        );
    }

    #[test]
    fn a_lock_without_qpdf_is_rejected() {
        let sha = "a".repeat(64);
        let lock = format!(
            r#"{{"version":"1","files":[{{"name":"qpdf30.dll","bytes":1,"sha256":"{sha}"}}]}}"#
        );
        assert!(matches!(
            engine_locator::parse_pins(&lock, &[QPDF]),
            Err(LocateError::BadPins(_))
        ));
    }

    #[test]
    fn only_the_override_or_the_pdf_engine_folder_is_searched() {
        let exe_dir = PathBuf::from(r"C:\Program Files\Convertit");
        let never = || -> Option<PathBuf> { panic!("not consulted with an override") };
        let override_dir = PathBuf::from(r"D:\my qpdf");
        assert_eq!(
            candidate_dirs(never, Some(override_dir.clone().into_os_string())).unwrap(),
            only(&override_dir)
        );
        for bad in [r"relative\qpdf", r"\\server\share\qpdf"] {
            assert_eq!(
                candidate_dirs(never, Some(OsString::from(bad))),
                Err(PdfEngineError(LocateError::InvalidOverride))
            );
        }
        let expected = only(&exe_dir.join("pdf-engine"));
        assert_eq!(
            candidate_dirs(|| Some(exe_dir.clone()), None).unwrap(),
            expected
        );
        assert_eq!(
            candidate_dirs(|| Some(exe_dir.clone()), Some(OsString::new())).unwrap(),
            expected
        );
        for unusable in [None, Some(PathBuf::from(r"\\srv\s\app"))] {
            assert!(matches!(
                candidate_dirs(|| unusable, None),
                Err(PdfEngineError(LocateError::NotFound { .. }))
            ));
        }
    }

    #[test]
    fn a_verified_folder_gives_the_qpdf_path() {
        let temp = TempDir::new();
        let pins = fake_engine(&temp.0);
        let engine = locate_in(&only(&temp.0), "12.4.3", &pins).expect("verifies");
        assert_eq!(engine.qpdf(), temp.0.join(QPDF));
        assert_eq!(engine.version, "12.4.3");
    }

    #[test]
    fn failures_are_worded_for_the_pdf_engine() {
        let empty = TempDir::new();
        let pins = vec![Pin {
            name: QPDF.into(),
            bytes: 1,
            sha256: "a".repeat(64),
        }];
        let missing = locate_in(&only(&empty.0), "1", &pins).unwrap_err();
        assert_eq!(
            missing.to_string(),
            "The PDF engine is missing. Reinstall Convertit, or set up the development engine."
        );
        let temp = TempDir::new();
        let pins = fake_engine(&temp.0);
        fs::write(temp.0.join("qpdf30.dll"), b"DLL bytes").unwrap();
        let damaged = locate_in(&only(&temp.0), "1", &pins).unwrap_err();
        assert_eq!(
            damaged.to_string(),
            "The PDF engine file qpdf30.dll failed verification (unexpected contents). Reinstall Convertit."
        );
        assert_eq!(
            PdfEngineError(LocateError::InvalidOverride).to_string(),
            "CONVERTIT_PDF_ENGINE_DIR must be a folder path on a local drive."
        );
    }

    #[test]
    fn the_cache_keeps_a_found_engine_but_not_a_failure() {
        let cache = PdfEngineCache::default();
        let missing = || Err(PdfEngineError(LocateError::NotFound { searched: vec![] }));
        assert!(cache.get_with(missing).is_err());
        let engine = PdfEngine {
            dir: PathBuf::from(r"C:\qpdf"),
            version: "12.4.3".into(),
        };
        let found = engine.clone();
        assert_eq!(cache.get_with(move || Ok(found)), Ok(engine.clone()));
        let never = || -> Result<PdfEngine, PdfEngineError> { panic!("cached") };
        assert_eq!(cache.get_with(never), Ok(engine));
    }

    /// Verifies the real development engine when `CONVERTIT_PDF_ENGINE_DIR` names one.
    #[test]
    fn real_development_engine_verifies_when_configured() {
        let configured = std::env::var_os(PDF_ENGINE_DIR_VAR).filter(|value| !value.is_empty());
        if configured.is_none() {
            eprintln!("skipped: {PDF_ENGINE_DIR_VAR} is not set");
            return;
        }
        let candidates = candidate_dirs(|| None, configured).expect("valid override");
        let (version, pins) = pins().unwrap();
        let engine = locate_in(&candidates, &version, &pins).expect("dev engine");
        assert!(engine.qpdf().is_file());
    }
}
