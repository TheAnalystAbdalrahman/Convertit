//! Pure output-name planning (#8). No file system access happens here.
//!
//! The planner turns a source path and a target extension into a file name in one
//! destination folder. That name never matches an existing entry, an earlier plan or
//! the source itself, as far as a case-insensitive planning key can tell (see `fold`).
//! The key approximates NTFS and is not guaranteed to match it. Reserving and
//! publishing the file without overwriting is a separate, later step, and that step
//! must reject collisions on its own.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fmt;
use std::path::{Component, Path, PathBuf};

/// Longest file-name component NTFS accepts, in UTF-16 code units.
pub(crate) const MAX_COMPONENT_UTF16: usize = 255;
/// Highest numbered suffix tried, as in `name (9999).mp3`.
const MAX_SUFFIX: u32 = 9999;
const MAX_EXTENSION_LEN: usize = 16;
const FALLBACK_STEM: &str = "output";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {
    /// The extension must be 1–16 ASCII letters or digits, without a leading dot.
    InvalidExtension,
    /// The source path has no file name, for example a drive root.
    MissingSourceName,
    /// Every candidate up to `name (9999).ext` is already taken.
    NoFreeName,
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidExtension => "The output format has an invalid file extension.",
            Self::MissingSourceName => "The source file has no name.",
            Self::NoFreeName => "No free output name is left in the destination folder.",
        })
    }
}

impl std::error::Error for PlanError {}

/// Plans unique output names for one destination folder.
///
/// Precondition: `dir` and source paths are absolute and normalized. Aliases of one
/// folder are not detected here. Examples are a junction and its target, a mapped
/// drive and its UNC path, and a short 8.3 name and its long name. The source check
/// is therefore best-effort, and publication must still refuse to overwrite.
#[derive(Debug)]
pub struct OutputPlanner {
    dir: PathBuf,
    /// Case-folded names that already exist or were handed out by `plan`.
    taken: HashSet<String>,
}

impl OutputPlanner {
    /// `existing` lists the names already present in `dir`.
    pub fn new<I, S>(dir: impl Into<PathBuf>, existing: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        Self {
            dir: dir.into(),
            taken: existing
                .into_iter()
                .map(|name| fold(name.as_ref()))
                .collect(),
        }
    }

    #[cfg(test)]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Returns `dir/<name>.<extension>` and records the name as taken.
    pub fn plan(&mut self, source: &Path, extension: &str) -> Result<PathBuf, PlanError> {
        self.plan_tagged(source, None, extension)
    }

    /// Like [`Self::plan`], with `.tag` added to the stem, as in `film.ar.srt` or
    /// `film.ar (1).srt`, so that players find a subtitle file by the video's name.
    pub fn plan_tagged(
        &mut self,
        source: &Path,
        tag: Option<&str>,
        extension: &str,
    ) -> Result<PathBuf, PlanError> {
        let extension = validate_extension(extension)?;
        let source_name = source.file_name().ok_or(PlanError::MissingSourceName)?;
        let source_key = same_dir(source.parent(), &self.dir).then(|| fold(source_name));
        let mut stem = source
            .file_stem()
            .unwrap_or(source_name)
            .to_string_lossy()
            .into_owned();
        if let Some(tag) = tag {
            stem.push('.');
            stem.push_str(tag);
        }
        let stem = clean_stem(&stem);

        for n in 0..=MAX_SUFFIX {
            let name = candidate(&stem, n, &extension);
            let key = fold(OsStr::new(&name));
            if source_key.as_deref() == Some(key.as_str()) || self.taken.contains(&key) {
                continue;
            }
            self.taken.insert(key);
            return Ok(self.dir.join(name));
        }
        Err(PlanError::NoFreeName)
    }
}

/// Case-insensitive planning key from Rust's Unicode uppercasing.
///
/// This is a heuristic. It is not proven to match the upcase table of Windows or of
/// any given volume, and lossy decoding can merge distinct unpaired surrogates. A
/// planned name may still collide on disk, so publication must refuse to overwrite
/// and detect collisions on its own.
fn fold(name: &OsStr) -> String {
    name.to_string_lossy().to_uppercase()
}

fn same_dir(parent: Option<&Path>, dir: &Path) -> bool {
    let Some(parent) = parent else { return false };
    let key = |path: &Path| -> Vec<String> {
        path.components()
            .filter(|c| !matches!(c, Component::CurDir))
            .map(|c| fold(c.as_os_str()))
            .collect()
    };
    key(parent) == key(dir)
}

fn validate_extension(extension: &str) -> Result<String, PlanError> {
    let valid = (1..=MAX_EXTENSION_LEN).contains(&extension.len())
        && extension.bytes().all(|b| b.is_ascii_alphanumeric());
    if valid {
        Ok(extension.to_ascii_lowercase())
    } else {
        Err(PlanError::InvalidExtension)
    }
}

/// Replaces characters Windows forbids in file names.
fn clean_stem(stem: &str) -> String {
    stem.chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect()
}

/// Builds `stem.ext` or `stem (n).ext`, kept within the NTFS component limit.
fn candidate(stem: &str, n: u32, extension: &str) -> String {
    let suffix = if n == 0 {
        String::new()
    } else {
        format!(" ({n})")
    };
    // One extra unit is kept free for the `_` that a reserved device name receives.
    let budget = MAX_COMPONENT_UTF16 - suffix.len() - 1 - extension.len() - 1;
    let mut stem = truncate_utf16(stem, budget)
        .trim_end_matches(['.', ' '])
        .to_string();
    if stem.is_empty() {
        stem = FALLBACK_STEM.into();
    }
    let name = format!("{stem}{suffix}.{extension}");
    // Checked on the whole candidate: a suffix after a dot, as in `aux.backup (1)`,
    // leaves the reserved first component in place.
    if is_reserved_device(&name) {
        format!("_{name}")
    } else {
        name
    }
}

pub(crate) fn truncate_utf16(s: &str, max_units: usize) -> &str {
    let mut used = 0;
    for (i, c) in s.char_indices() {
        used += c.len_utf16();
        if used > max_units {
            return &s[..i];
        }
    }
    s
}

/// Windows treats `CON`, `con.txt` and `CON .tar.gz` as the console device, so the
/// part before the first dot is checked with trailing spaces removed.
fn is_reserved_device(stem: &str) -> bool {
    let base = stem
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ');
    let upper = base.to_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let mut chars = upper.chars();
    let prefix: String = chars.by_ref().take(3).collect();
    let digit = chars.next();
    (prefix == "COM" || prefix == "LPT")
        && chars.next().is_none()
        && matches!(digit, Some('0'..='9' | '¹' | '²' | '³'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn dir() -> PathBuf {
        PathBuf::from(r"C:\Out")
    }

    fn name(path: &Path) -> String {
        path.file_name().unwrap().to_string_lossy().into_owned()
    }

    fn plan_one(existing: &[&str], source: &str, ext: &str) -> String {
        let mut planner = OutputPlanner::new(dir(), existing);
        name(&planner.plan(Path::new(source), ext).unwrap())
    }

    #[test]
    fn swaps_the_extension_in_the_destination_folder() {
        let mut planner = OutputPlanner::new(dir(), Vec::<&str>::new());
        let planned = planner.plan(Path::new(r"D:\In\song.mp4"), "MP3").unwrap();
        assert_eq!(planned, dir().join("song.mp3"));
    }

    #[test]
    fn numbers_around_case_insensitive_collisions() {
        assert_eq!(
            plan_one(&["SONG.MP3", "Song (1).mp3"], r"D:\In\song.mp4", "mp3"),
            "song (2).mp3"
        );
    }

    #[test]
    fn never_targets_the_source_itself() {
        let source = r"C:\OUT\Song.MP3";
        assert_eq!(plan_one(&[], source, "mp3"), "Song (1).mp3");
        // Also when the caller's listing of the folder missed the source.
        let mut planner = OutputPlanner::new(r"c:\out\", Vec::<&str>::new());
        assert_eq!(
            name(&planner.plan(Path::new(source), "mp3").unwrap()),
            "Song (1).mp3"
        );
    }

    #[test]
    fn repeated_plans_in_one_batch_do_not_share_a_name() {
        let mut planner = OutputPlanner::new(dir(), Vec::<&str>::new());
        let a = planner.plan(Path::new(r"D:\A\clip.mp4"), "mp3").unwrap();
        let b = planner.plan(Path::new(r"D:\B\CLIP.mp4"), "mp3").unwrap();
        assert_eq!(
            (name(&a), name(&b)),
            ("clip.mp3".into(), "CLIP (1).mp3".into())
        );
    }

    #[test]
    fn adjusts_reserved_device_names() {
        for (source, expected) in [
            (r"D:\In\CON.mp4", "_CON.mp3"),
            (r"D:\In\con .mp4", "_con.mp3"),
            (r"D:\In\aux.backup.mp4", "_aux.backup.mp3"),
            (r"D:\In\com1.mp4", "_com1.mp3"),
            (r"D:\In\LPT².mp4", "_LPT².mp3"),
            (r"D:\In\console.mp4", "console.mp3"),
            (r"D:\In\COM10.mp4", "COM10.mp3"),
        ] {
            assert_eq!(plan_one(&[], source, "mp3"), expected, "{source}");
        }
    }

    #[test]
    fn numbered_names_for_reserved_dotted_stems_stay_escaped() {
        assert_eq!(
            plan_one(&["_aux.backup.mp3"], r"D:\In\aux.backup.mp4", "mp3"),
            "_aux.backup (1).mp3"
        );
        // A suffix after the device name already makes it safe, so no escape is added.
        assert_eq!(
            plan_one(&["_con.mp3"], r"D:\In\con.mp4", "mp3"),
            "con (1).mp3"
        );
    }

    #[test]
    fn trims_trailing_dots_and_spaces_and_falls_back_when_empty() {
        assert_eq!(plan_one(&[], r"D:\In\take. .mp4", "mp3"), "take.mp3");
        assert_eq!(plan_one(&[], r"D:\In\... .mp4", "mp3"), "output.mp3");
    }

    #[test]
    fn keeps_unicode_names() {
        assert_eq!(
            plan_one(&[], r"D:\In\two aac tracks ü 音.mp4", "m4a"),
            "two aac tracks ü 音.m4a"
        );
        // NTFS treats Ü and ü as the same name.
        assert_eq!(plan_one(&["Ü.MP3"], r"D:\In\ü.mp4", "mp3"), "ü (1).mp3");
    }

    #[test]
    fn shortens_long_names_to_the_component_limit() {
        let long = "音".repeat(400);
        let source = format!(r"D:\In\{long}.mp4");
        let mut planner = OutputPlanner::new(dir(), Vec::<&str>::new());
        let first = name(&planner.plan(Path::new(&source), "mp3").unwrap());
        let second = name(&planner.plan(Path::new(&source), "mp3").unwrap());
        for planned in [&first, &second] {
            assert!(planned.encode_utf16().count() <= MAX_COMPONENT_UTF16);
        }
        assert!(second.ends_with(" (1).mp3"));
    }

    #[test]
    fn rejects_bad_extensions_and_nameless_sources() {
        let mut planner = OutputPlanner::new(dir(), Vec::<&str>::new());
        for ext in ["", ".mp3", "mp 3", "mp3/", "abcdefghijklmnopq", "mp³"] {
            let result = planner.plan(Path::new(r"D:\In\a.mp4"), ext);
            assert_eq!(result, Err(PlanError::InvalidExtension), "{ext:?}");
        }
        let result = planner.plan(Path::new(r"C:\"), "mp3");
        assert_eq!(result, Err(PlanError::MissingSourceName));
    }

    #[test]
    fn reports_when_every_candidate_is_taken() {
        let existing: Vec<String> = std::iter::once("a.mp3".to_string())
            .chain((1..=MAX_SUFFIX).map(|n| format!("a ({n}).mp3")))
            .collect();
        let mut planner = OutputPlanner::new(dir(), &existing);
        let result = planner.plan(Path::new(r"D:\In\a.mp4"), "mp3");
        assert_eq!(result, Err(PlanError::NoFreeName));
    }

    fn is_valid_windows_name(name: &str) -> bool {
        !name.is_empty()
            && name.encode_utf16().count() <= MAX_COMPONENT_UTF16
            && !name.ends_with(['.', ' '])
            && !name
                .chars()
                .any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
            && !is_reserved_device(name)
    }

    proptest! {
        #[test]
        fn plans_are_unique_valid_and_never_the_source(
            existing in prop::collection::vec("[a-zA-Z ü.]{1,6}\\.(mp3|MP3)", 0..12),
            stems in prop::collection::vec(
                prop_oneof![
                    "[a-zA-Z0-9 .ü音:*?]{0,8}",
                    Just("con".to_string()),
                    Just("Lpt3 ".to_string()),
                    "[a-z]{250,300}",
                ],
                1..20,
            ),
            in_same_dir in prop::collection::vec(any::<bool>(), 20),
        ) {
            let mut planner = OutputPlanner::new(dir(), &existing);
            let mut seen: HashSet<String> = existing.iter().map(|n| n.to_uppercase()).collect();
            for (i, stem) in stems.iter().enumerate() {
                let folder = if in_same_dir[i] { r"c:\OUT" } else { r"D:\In" };
                // Not `join`: on Windows a stem such as "m:7" would replace the folder.
                let source = PathBuf::from(format!(r"{folder}\{stem}.mp3"));
                let planned = planner.plan(&source, "mp3").unwrap();
                let planned_name = name(&planned);
                prop_assert_eq!(planned.parent(), Some(planner.dir()));
                prop_assert!(is_valid_windows_name(&planned_name), "{}", planned_name);
                prop_assert!(planned_name.ends_with(".mp3"));
                prop_assert!(seen.insert(planned_name.to_uppercase()), "duplicate {}", planned_name);
                if in_same_dir[i] {
                    let source_name = source.file_name().unwrap().to_string_lossy();
                    prop_assert_ne!(planned_name.to_uppercase(), source_name.to_uppercase(), "source {:?} planned {:?}", source, planned);
                }
            }
        }
    }
}
