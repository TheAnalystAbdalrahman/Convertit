//! Input selection rules shared by the file dialog and drag-and-drop.
//!
//! Only file-system metadata is inspected here; no input file is opened or read.

use std::fs;
use std::path::{Path, PathBuf};

pub const MEDIA_EXTENSIONS: [&str; 3] = ["mp4", "m4a", "wav"];
pub const MAX_INPUT_FILES: usize = 1000;
pub const TOO_MANY_FILES: &str = "You can choose up to 1,000 files at a time.";

/// Case-insensitive check against [`MEDIA_EXTENSIONS`].
pub fn has_media_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| MEDIA_EXTENSIONS.iter().any(|m| ext.eq_ignore_ascii_case(m)))
}

/// Adds `path` unless it is already chosen; fails once the file limit would be exceeded.
pub fn push_unique(paths: &mut Vec<PathBuf>, path: PathBuf) -> Result<(), &'static str> {
    if paths.contains(&path) {
        return Ok(());
    }
    if paths.len() >= MAX_INPUT_FILES {
        return Err(TOO_MANY_FILES);
    }
    paths.push(path);
    Ok(())
}

/// File names for the webview; full paths stay native.
pub fn display_names(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|path| {
            path.file_name().map_or_else(
                || "Unnamed file".to_string(),
                |name| name.to_string_lossy().into_owned(),
            )
        })
        .collect()
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Skipped {
    pub folders: usize,
    pub unsupported: usize,
    pub unavailable: usize,
}

impl Skipped {
    /// For example "2 items skipped: 1 folder, 1 unsupported file". `None` if nothing was skipped.
    pub fn summary(&self) -> Option<String> {
        fn count(n: usize, one: &str, many: &str) -> String {
            format!("{n} {}", if n == 1 { one } else { many })
        }
        let total = self.folders + self.unsupported + self.unavailable;
        if total == 0 {
            return None;
        }
        let parts: Vec<String> = [
            (self.folders, "folder", "folders"),
            (self.unsupported, "unsupported file", "unsupported files"),
            (self.unavailable, "unavailable item", "unavailable items"),
        ]
        .into_iter()
        .filter(|(n, _, _)| *n > 0)
        .map(|(n, one, many)| count(n, one, many))
        .collect();
        Some(format!(
            "{} skipped: {}",
            count(total, "item", "items"),
            parts.join(", ")
        ))
    }
}

#[derive(Debug)]
pub struct Dropped {
    pub paths: Vec<PathBuf>,
    pub skipped: Skipped,
}

/// Keeps dropped MP4, M4A and WAV files in drop order, without duplicates.
/// Folders are counted and skipped, never listed or recursed into.
pub fn accept_dropped(dropped: &[PathBuf]) -> Result<Dropped, &'static str> {
    let mut paths = Vec::new();
    let mut skipped = Skipped::default();
    for path in dropped {
        let metadata = if path.is_absolute() {
            fs::metadata(path).ok()
        } else {
            None
        };
        match metadata {
            Some(meta) if meta.is_dir() => skipped.folders += 1,
            Some(meta) if meta.is_file() && has_media_extension(path) => {
                push_unique(&mut paths, path.clone())?;
            }
            Some(meta) if meta.is_file() => skipped.unsupported += 1,
            _ => skipped.unavailable += 1,
        }
    }
    Ok(Dropped { paths, skipped })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A unique temporary folder removed when the test ends.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("convertit-drop-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }

        fn file(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, b"").expect("create temp file");
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn keeps_supported_files_and_explains_skips() {
        let tmp = TempDir::new("mixed");
        let video = tmp.file("two aac tracks ü 音.mp4");
        let audio = tmp.file("LOUD.WAV");
        let text = tmp.file("notes.txt");
        let folder = tmp.0.join("clips.mp4");
        fs::create_dir(&folder).expect("create folder");
        tmp.file("clips.mp4/inside.mp4");

        let dropped = accept_dropped(&[
            video.clone(),
            folder,
            text,
            video.clone(),
            audio.clone(),
            tmp.0.join("missing.m4a"),
        ])
        .expect("within limit");

        assert_eq!(dropped.paths, vec![video, audio]);
        assert_eq!(
            display_names(&dropped.paths),
            ["two aac tracks ü 音.mp4", "LOUD.WAV"]
        );
        assert_eq!(
            dropped.skipped,
            Skipped {
                folders: 1,
                unsupported: 1,
                unavailable: 1
            }
        );
        assert_eq!(
            dropped.skipped.summary().as_deref(),
            Some("3 items skipped: 1 folder, 1 unsupported file, 1 unavailable item")
        );
    }

    #[test]
    fn matches_extensions_case_insensitively() {
        assert!(has_media_extension(Path::new("a.MP4")));
        assert!(has_media_extension(Path::new("a.m4A")));
        assert!(!has_media_extension(Path::new("a.mp4.txt")));
        assert!(!has_media_extension(Path::new("mp4")));
    }

    #[test]
    fn empty_or_unsupported_drops_accept_nothing() {
        let empty = accept_dropped(&[]).expect("empty drop");
        assert!(empty.paths.is_empty());
        assert_eq!(empty.skipped.summary(), None);

        let tmp = TempDir::new("unsupported");
        let dropped = accept_dropped(&[tmp.file("a.txt"), tmp.file("b.mkv"), tmp.0.clone()])
            .expect("within limit");
        assert!(dropped.paths.is_empty());
        assert_eq!(
            dropped.skipped.summary().as_deref(),
            Some("3 items skipped: 1 folder, 2 unsupported files")
        );
    }

    #[test]
    fn relative_paths_are_unavailable() {
        let dropped = accept_dropped(&[PathBuf::from("clip.mp4")]).expect("within limit");
        assert!(dropped.paths.is_empty());
        assert_eq!(dropped.skipped.unavailable, 1);
    }

    #[test]
    fn rejects_more_than_the_file_limit() {
        let tmp = TempDir::new("limit");
        let mut files: Vec<PathBuf> = (0..MAX_INPUT_FILES)
            .map(|i| tmp.file(&format!("{i}.wav")))
            .collect();
        // A duplicate does not count towards the limit.
        files.push(files[0].clone());
        assert_eq!(
            accept_dropped(&files).expect("at limit").paths.len(),
            MAX_INPUT_FILES
        );

        files.push(tmp.file("extra.m4a"));
        assert_eq!(accept_dropped(&files).err(), Some(TOO_MANY_FILES));
    }
}
