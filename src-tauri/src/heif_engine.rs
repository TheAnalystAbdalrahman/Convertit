//! Finds Convertit's HEIC and AVIF helper and verifies it before first use (#130).
//!
//! `convertit-heif.exe` is pinned like qpdf: by name, byte size and SHA-256 in
//! `scripts/dev-heif-engine-lock.json`, embedded at build time, and verified by the same rules
//! (see `engine_locator`). Nothing here downloads, extracts or runs anything; `heif_decode`
//! runs it.
//!
//! # Where it is looked for
//!
//! 1. `CONVERTIT_HEIF_ENGINE_DIR`, if set. It must be a local drive path (`C:\...`), and it is
//!    the only place searched.
//! 2. Otherwise `heif-engine` next to the application executable, and nowhere else.

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::engine_locator::{self, Candidate, LocateError, Pin};

/// The environment variable that names the helper's folder explicitly.
pub const HEIF_ENGINE_DIR_VAR: &str = "CONVERTIT_HEIF_ENGINE_DIR";

const LOCK_JSON: &str = include_str!("../../scripts/dev-heif-engine-lock.json");
const HELPER: &str = "convertit-heif.exe";
const FOLDER: &str = "heif-engine";

/// A verified helper folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeifEngine {
    pub dir: PathBuf,
    pub version: String,
}

impl HeifEngine {
    pub fn helper(&self) -> PathBuf {
        self.dir.join(HELPER)
    }
}

/// Why the helper could not be used, worded for HEIC and AVIF images.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeifEngineError(pub LocateError);

impl fmt::Display for HeifEngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            LocateError::BadPins(detail) => {
                write!(f, "The HEIC and AVIF reader pins are unreadable: {detail}")
            }
            LocateError::InvalidOverride => {
                write!(
                    f,
                    "{HEIF_ENGINE_DIR_VAR} must be a folder path on a local drive."
                )
            }
            LocateError::NotFound { .. } => f.write_str(
                "The HEIC and AVIF reader is missing. Reinstall Convertit, or set up the development engine.",
            ),
            LocateError::Mismatch { file, reason, .. } => write!(
                f,
                "The HEIC and AVIF reader file {file} failed verification ({reason}). Reinstall Convertit."
            ),
        }
    }
}

impl std::error::Error for HeifEngineError {}

/// The embedded pin list and version.
pub fn pins() -> Result<(String, Vec<Pin>), HeifEngineError> {
    engine_locator::parse_pins(LOCK_JSON, &[HELPER]).map_err(HeifEngineError)
}

/// The folders to search, in order. `exe_dir` is only consulted without an override.
pub fn candidate_dirs(
    exe_dir: impl FnOnce() -> Option<PathBuf>,
    override_dir: Option<OsString>,
) -> Result<Vec<Candidate>, HeifEngineError> {
    if let Some(value) = override_dir.filter(|value| !value.is_empty()) {
        let dir = PathBuf::from(value);
        if !engine_locator::is_local_drive_path(&dir) {
            return Err(HeifEngineError(LocateError::InvalidOverride));
        }
        return Ok(vec![Candidate {
            dir,
            exclusive: true,
        }]);
    }
    let exe_dir = exe_dir()
        .filter(|dir| engine_locator::is_local_drive_path(dir))
        .ok_or(HeifEngineError(LocateError::NotFound {
            searched: Vec::new(),
        }))?;
    Ok(vec![Candidate {
        dir: exe_dir.join(FOLDER),
        exclusive: true,
    }])
}

/// Finds and verifies the helper for this process. Tests call `locate_in` directly, since
/// they cannot safely change the process environment.
#[cfg_attr(test, allow(dead_code))]
pub fn locate() -> Result<HeifEngine, HeifEngineError> {
    let exe_dir = || {
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf))
    };
    let candidates = candidate_dirs(exe_dir, std::env::var_os(HEIF_ENGINE_DIR_VAR))?;
    let (version, pins) = pins()?;
    locate_in(&candidates, &version, &pins)
}

/// Verifies the first candidate that holds any pinned file; see `engine_locator::locate_in`.
pub fn locate_in(
    candidates: &[Candidate],
    version: &str,
    pins: &[Pin],
) -> Result<HeifEngine, HeifEngineError> {
    engine_locator::locate_in(candidates, version, pins)
        .map(|engine| HeifEngine {
            dir: engine.dir,
            version: engine.version,
        })
        .map_err(HeifEngineError)
}

/// The verified helper, found once. A failure is not cached, so a repaired install is picked
/// up on the next attempt without restarting the app.
#[derive(Default)]
pub struct HeifEngineCache(Mutex<Option<HeifEngine>>);

impl HeifEngineCache {
    /// Returns the cached helper, or locates and verifies it. Blocking: verification hashes
    /// the helper.
    #[cfg_attr(test, allow(dead_code))]
    pub fn get(&self) -> Result<HeifEngine, String> {
        self.get_with(locate)
    }

    fn get_with(
        &self,
        locate: impl FnOnce() -> Result<HeifEngine, HeifEngineError>,
    ) -> Result<HeifEngine, String> {
        let mut cached = self
            .0
            .lock()
            .map_err(|_| "The HEIC and AVIF reader state is unavailable.".to_string())?;
        if let Some(engine) = cached.as_ref() {
            return Ok(engine.clone());
        }
        let engine = locate().map_err(|error| error.to_string())?;
        *cached = Some(engine.clone());
        Ok(engine)
    }
}

/// The helper named by `CONVERTIT_HEIF_ENGINE_DIR`, verified, for tests that run it; `None`
/// when the variable is not set.
#[cfg(test)]
pub fn development_engine() -> Option<HeifEngine> {
    let configured = std::env::var_os(HEIF_ENGINE_DIR_VAR).filter(|value| !value.is_empty())?;
    let candidates = candidate_dirs(|| None, Some(configured)).expect("valid override");
    let (version, pins) = pins().unwrap();
    Some(locate_in(&candidates, &version, &pins).expect("the development helper verifies"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use sha2::{Digest, Sha256};

    fn only(dir: &Path) -> Vec<Candidate> {
        vec![Candidate {
            dir: dir.to_path_buf(),
            exclusive: true,
        }]
    }

    #[test]
    fn embedded_pins_name_the_helper_and_the_version() {
        let (version, pins) = pins().expect("embedded lock parses");
        assert_eq!(version, "libheif 1.23.7 (Convertit build 2)");
        let names: Vec<&str> = pins.iter().map(|pin| pin.name.as_str()).collect();
        assert_eq!(names, [HELPER]);
    }

    #[test]
    fn only_the_override_or_the_heif_engine_folder_is_searched() {
        let exe_dir = PathBuf::from(r"C:\Program Files\Convertit");
        let never = || -> Option<PathBuf> { panic!("not consulted with an override") };
        let override_dir = PathBuf::from(r"D:\my helper");
        assert_eq!(
            candidate_dirs(never, Some(override_dir.clone().into_os_string())).unwrap(),
            only(&override_dir)
        );
        for bad in [r"relative\heif", r"\\server\share\heif"] {
            assert_eq!(
                candidate_dirs(never, Some(OsString::from(bad))),
                Err(HeifEngineError(LocateError::InvalidOverride))
            );
        }
        let expected = only(&exe_dir.join("heif-engine"));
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
                Err(HeifEngineError(LocateError::NotFound { .. }))
            ));
        }
    }

    #[test]
    fn a_verified_folder_gives_the_helper_path_and_failures_are_worded_for_it() {
        let dir = std::env::temp_dir().join(format!(
            "convertit-heif-engine-test-{}-ü 音",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        let missing = locate_in(&only(&dir), "1", &pins().unwrap().1).unwrap_err();
        assert_eq!(
            missing.to_string(),
            "The HEIC and AVIF reader is missing. Reinstall Convertit, or set up the development engine."
        );
        let contents = b"helper bytes";
        fs::write(dir.join(HELPER), contents).unwrap();
        let pin = Pin {
            name: HELPER.into(),
            bytes: contents.len() as u64,
            sha256: Sha256::digest(contents)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
        };
        let engine = locate_in(&only(&dir), "1", std::slice::from_ref(&pin)).expect("verifies");
        assert_eq!(engine.helper(), dir.join(HELPER));
        fs::write(dir.join(HELPER), b"helper BYTES").unwrap();
        let damaged = locate_in(&only(&dir), "1", &[pin]).unwrap_err();
        assert_eq!(
            damaged.to_string(),
            "The HEIC and AVIF reader file convertit-heif.exe failed verification (unexpected contents). Reinstall Convertit."
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_cache_keeps_a_found_helper_but_not_a_failure() {
        let cache = HeifEngineCache::default();
        let missing = || Err(HeifEngineError(LocateError::NotFound { searched: vec![] }));
        assert!(cache.get_with(missing).is_err());
        let engine = HeifEngine {
            dir: PathBuf::from(r"C:\heif"),
            version: "1".into(),
        };
        let found = engine.clone();
        assert_eq!(cache.get_with(move || Ok(found)), Ok(engine.clone()));
        let never = || -> Result<HeifEngine, HeifEngineError> { panic!("cached") };
        assert_eq!(cache.get_with(never), Ok(engine));
    }

    /// Verifies the real development helper when `CONVERTIT_HEIF_ENGINE_DIR` names one.
    #[test]
    fn real_development_helper_verifies_when_configured() {
        match development_engine() {
            Some(engine) => assert!(engine.helper().is_file()),
            None => eprintln!("skipped: {HEIF_ENGINE_DIR_VAR} is not set"),
        }
    }
}
