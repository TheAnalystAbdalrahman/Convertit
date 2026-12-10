//! Input selection rules shared by the file dialog and drag-and-drop.
//!
//! Every offered item goes through the same policy, in this order:
//!
//! 1. At most [`MAX_OFFERED_ITEMS`] items per selection, counted before anything is inspected.
//!    Folders, unsupported files and duplicates all count.
//! 2. Only paths in a local form are inspected further: an absolute drive-letter path
//!    (`C:\…` or `\\?\C:\…`) with no `.`/`..` or `:` (alternate stream) parts. UNC, device,
//!    relative and drive-relative paths are skipped without touching the file system.
//! 3. The drive must be local (fixed, removable, optical or RAM disk). Mapped network drives
//!    are skipped before any metadata is read from them.
//! 4. Parent folders are checked with link-free metadata from the root down. A path through a
//!    symbolic link or junction is skipped, because its target may not be local.
//! 5. The item itself is inspected with link-free metadata. Links are not followed, folders are
//!    counted but never listed or recursed into, and no file is opened for reading.
//!
//! This is blocking work: run it off the event loop.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

pub const MEDIA_EXTENSIONS: [&str; 6] = ["mp4", "mov", "mkv", "webm", "m4a", "wav"];
/// The images Convert reads: those it writes, then HEIC and AVIF (#130).
pub const IMAGE_EXTENSIONS: [&str; 7] = ["jpg", "jpeg", "png", "webp", "heic", "heif", "avif"];
/// The images whose metadata can be removed: those Convertit also writes.
pub const METADATA_EXTENSIONS: [&str; 4] = ["jpg", "jpeg", "png", "webp"];
pub const PDF_EXTENSIONS: [&str; 1] = ["pdf"];
/// Everything the tools take: media, images, then PDFs. Each tool says which it can use.
pub const CONVERT_EXTENSIONS: [&str; 14] = [
    "mp4", "mov", "mkv", "webm", "m4a", "wav", "jpg", "jpeg", "png", "webp", "heic", "heif",
    "avif", "pdf",
];
/// External subtitle files that can be burned into a video (#132).
pub const SUBTITLE_EXTENSIONS: [&str; 3] = ["srt", "ass", "ssa"];
pub const MAX_OFFERED_ITEMS: usize = 1000;
pub const TOO_MANY_ITEMS: &str = "You can add up to 1,000 items at a time.";

/// Case-insensitive check of `path`'s extension against `extensions`.
fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| extensions.iter().any(|m| ext.eq_ignore_ascii_case(m)))
}

/// Case-insensitive check against [`MEDIA_EXTENSIONS`].
#[cfg(test)]
pub fn has_media_extension(path: &Path) -> bool {
    has_extension(path, &MEDIA_EXTENSIONS)
}

/// Case-insensitive check against [`IMAGE_EXTENSIONS`].
pub fn has_image_extension(path: &Path) -> bool {
    has_extension(path, &IMAGE_EXTENSIONS)
}

/// Case-insensitive check against [`METADATA_EXTENSIONS`].
pub fn has_metadata_extension(path: &Path) -> bool {
    has_extension(path, &METADATA_EXTENSIONS)
}

/// Case-insensitive check against [`PDF_EXTENSIONS`].
pub fn has_pdf_extension(path: &Path) -> bool {
    has_extension(path, &PDF_EXTENSIONS)
}

/// Case-insensitive check against [`CONVERT_EXTENSIONS`].
pub fn has_convert_extension(path: &Path) -> bool {
    has_extension(path, &CONVERT_EXTENSIONS)
}

/// The bound on one selection, applied to the raw number of offered items.
pub fn check_offered_count(count: usize) -> Result<(), &'static str> {
    if count > MAX_OFFERED_ITEMS {
        Err(TOO_MANY_ITEMS)
    } else {
        Ok(())
    }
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
    pub links: usize,
    pub not_local: usize,
    pub unavailable: usize,
}

impl Skipped {
    /// For example "2 items skipped: 1 folder, 1 unsupported file". `None` if nothing was skipped.
    pub fn summary(&self) -> Option<String> {
        fn count(n: usize, one: &str, many: &str) -> String {
            format!("{n} {}", if n == 1 { one } else { many })
        }
        let total =
            self.folders + self.unsupported + self.links + self.not_local + self.unavailable;
        if total == 0 {
            return None;
        }
        let parts: Vec<String> = [
            (self.folders, "folder", "folders"),
            (self.unsupported, "unsupported file", "unsupported files"),
            (self.links, "linked item", "linked items"),
            (
                self.not_local,
                "item not on a local drive",
                "items not on a local drive",
            ),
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

/// The outcome of classifying one picker choice or one drop.
#[derive(Debug, Default)]
pub struct Accepted {
    /// Supported local files in offered order, without exact duplicates.
    pub paths: Vec<PathBuf>,
    pub skipped: Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Media,
    Folder,
    Unsupported,
    Link,
    NotLocal,
    Unavailable,
}

/// Applies the module policy to the dialog's or a drop's items. Blocking; never recursive.
pub fn classify(offered: &[PathBuf]) -> Result<Accepted, &'static str> {
    classify_with(offered, local_volume, has_convert_extension)
}

/// [`classify`] for a subtitle file to burn in.
pub fn classify_subtitles(offered: &[PathBuf]) -> Result<Accepted, &'static str> {
    classify_with(offered, local_volume, |path| {
        has_extension(path, &SUBTITLE_EXTENSIONS)
    })
}

/// [`classify`] for tools that take any kind of file, such as Rename.
pub fn classify_any_file(offered: &[PathBuf]) -> Result<Accepted, &'static str> {
    classify_with(offered, local_volume, |_| true)
}

/// [`classify`] with the drive check injected, so tests can stand in for a network drive.
fn classify_with(
    offered: &[PathBuf],
    mut volume_is_local: impl FnMut(&Path) -> bool,
    supported: impl Fn(&Path) -> bool,
) -> Result<Accepted, &'static str> {
    check_offered_count(offered.len())?;
    let mut volumes: HashMap<PathBuf, bool> = HashMap::new();
    let mut folders: HashMap<PathBuf, Option<Kind>> = HashMap::new();
    let mut seen: HashSet<&Path> = HashSet::new();
    let mut accepted = Accepted::default();
    for path in offered {
        let kind = match local_root(path) {
            None => Kind::NotLocal,
            Some(root) => {
                let local = *volumes
                    .entry(root)
                    .or_insert_with_key(|root| volume_is_local(root));
                if !local {
                    Kind::NotLocal
                } else if let Some(kind) = check_parents(path, &mut folders) {
                    kind
                } else {
                    inspect(path, &supported)
                }
            }
        };
        let skipped = &mut accepted.skipped;
        match kind {
            Kind::Media => {
                if seen.insert(path.as_path()) {
                    accepted.paths.push(path.clone());
                }
            }
            Kind::Folder => skipped.folders += 1,
            Kind::Unsupported => skipped.unsupported += 1,
            Kind::Link => skipped.links += 1,
            Kind::NotLocal => skipped.not_local += 1,
            Kind::Unavailable => skipped.unavailable += 1,
        }
    }
    Ok(accepted)
}

/// The drive root (`C:\`) of a path in the supported local form, without touching the file system.
#[cfg(windows)]
fn local_root(path: &Path) -> Option<PathBuf> {
    use std::path::Prefix;
    let mut components = path.components();
    let root = match components.next()? {
        Component::Prefix(prefix) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) if letter.is_ascii_alphabetic() => {
                PathBuf::from(format!("{}:\\", char::from(letter.to_ascii_uppercase())))
            }
            _ => return None,
        },
        _ => return None,
    };
    if components.next()? != Component::RootDir {
        return None;
    }
    let plain = components.all(|part| match part {
        Component::Normal(name) => !name.as_encoded_bytes().contains(&b':'),
        _ => false,
    });
    plain.then_some(root)
}

#[cfg(not(windows))]
fn local_root(path: &Path) -> Option<PathBuf> {
    let mut components = path.components();
    if components.next()? != Component::RootDir {
        return None;
    }
    let plain = components.all(|part| matches!(part, Component::Normal(_)));
    plain.then(|| PathBuf::from("/"))
}

/// Whether a drive root is a local drive. Mapped network drives and unknown roots are not.
#[cfg(windows)]
fn local_volume(root: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    // GetDriveTypeW results, from the Win32 documentation.
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_CDROM: u32 = 5;
    const DRIVE_RAMDISK: u32 = 6;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root_path_name: *const u16) -> u32;
    }
    let wide: Vec<u16> = root.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 string that lives for the whole call.
    let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
    matches!(
        kind,
        DRIVE_REMOVABLE | DRIVE_FIXED | DRIVE_CDROM | DRIVE_RAMDISK
    )
}

#[cfg(not(windows))]
fn local_volume(_root: &Path) -> bool {
    true
}

/// Checks each parent folder below the drive root, top down, without following links.
/// `None` means every parent is a plain folder. Results are cached per folder for one selection.
fn check_parents(path: &Path, cache: &mut HashMap<PathBuf, Option<Kind>>) -> Option<Kind> {
    let mut chain: Vec<&Path> = path
        .parent()?
        .ancestors()
        .filter(|folder| folder.parent().is_some())
        .collect();
    chain.reverse();
    for folder in chain {
        let found = match cache.get(folder) {
            Some(found) => *found,
            None => {
                let found = match fs::symlink_metadata(folder) {
                    Ok(meta) if meta.file_type().is_symlink() => Some(Kind::Link),
                    Ok(meta) if meta.is_dir() => None,
                    _ => Some(Kind::Unavailable),
                };
                cache.insert(folder.to_path_buf(), found);
                found
            }
        };
        if found.is_some() {
            return found;
        }
    }
    None
}

/// Link-free metadata for one item. Never opens, lists or follows it.
fn inspect(path: &Path, supported: impl Fn(&Path) -> bool) -> Kind {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Kind::Link,
        Ok(meta) if meta.is_dir() => Kind::Folder,
        Ok(meta) if meta.is_file() && supported(path) => Kind::Media,
        Ok(meta) if meta.is_file() => Kind::Unsupported,
        _ => Kind::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    use std::io::ErrorKind;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A temporary folder that this test run created exclusively, and so may remove.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let base = std::env::temp_dir();
            // Some Unix temp folders sit behind a symbolic link, which the policy rejects.
            #[cfg(not(windows))]
            let base = fs::canonicalize(&base).expect("resolve temp dir");
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos());
            for _ in 0..64 {
                let dir = base.join(format!(
                    "convertit-inputs-{name}-{}-{nanos}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                // create_dir fails if the folder exists, so an existing folder is never adopted.
                match fs::create_dir(&dir) {
                    Ok(()) => return Self(dir),
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("create temp dir: {error}"),
                }
            }
            panic!("no unused temp dir name");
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

    /// A drive check that counts calls and reports every drive as local.
    fn counting(calls: &Cell<usize>) -> impl FnMut(&Path) -> bool + '_ {
        move |_| {
            calls.set(calls.get() + 1);
            true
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

        let accepted = classify(&[
            video.clone(),
            folder,
            text,
            video.clone(),
            audio.clone(),
            tmp.0.join("missing.m4a"),
            PathBuf::from("clip.mp4"),
        ])
        .expect("within limit");

        // The folder's own media file is never listed: folders are not recursed into.
        assert_eq!(accepted.paths, vec![video, audio]);
        assert_eq!(
            display_names(&accepted.paths),
            ["two aac tracks ü 音.mp4", "LOUD.WAV"]
        );
        assert_eq!(
            accepted.skipped,
            Skipped {
                folders: 1,
                unsupported: 1,
                not_local: 1,
                unavailable: 1,
                ..Skipped::default()
            }
        );
        assert_eq!(
            accepted.skipped.summary().as_deref(),
            Some(
                "4 items skipped: 1 folder, 1 unsupported file, 1 item not on a local drive, \
                 1 unavailable item"
            )
        );
    }

    #[test]
    fn any_file_mode_accepts_every_regular_file_but_still_skips_folders() {
        let tmp = TempDir::new("any");
        let text = tmp.file("notes.txt");
        let raw = tmp.file("Photo 1.CR3");
        let accepted =
            classify_any_file(&[text.clone(), tmp.0.clone(), raw.clone()]).expect("within limit");
        assert_eq!(accepted.paths, vec![text, raw]);
        assert_eq!(accepted.skipped.folders, 1);
    }

    #[test]
    fn subtitle_mode_accepts_only_subtitle_files() {
        let tmp = TempDir::new("subtitles");
        let srt = tmp.file("film.ar.srt");
        let ass = tmp.file("Film.ASS");
        let ssa = tmp.file("old.ssa");
        let video = tmp.file("film.mkv");
        let text = tmp.file("film.txt");
        let accepted = classify_subtitles(&[srt.clone(), ass.clone(), ssa.clone(), video, text])
            .expect("within limit");
        assert_eq!(accepted.paths, vec![srt, ass, ssa]);
        assert_eq!(accepted.skipped.unsupported, 2);
    }

    #[test]
    fn matches_extensions_case_insensitively() {
        assert!(has_media_extension(Path::new("a.MP4")));
        assert!(has_media_extension(Path::new("a.m4A")));
        assert!(!has_media_extension(Path::new("a.mp4.txt")));
        assert!(!has_media_extension(Path::new("mp4")));
        assert!(has_image_extension(Path::new("a.JPEG")));
        assert!(has_image_extension(Path::new("a.WebP")));
        assert!(!has_image_extension(Path::new("a.gif")));
        for name in ["a.HEIC", "a.heif", "a.Avif"] {
            assert!(has_image_extension(Path::new(name)), "{name}");
            assert!(!has_metadata_extension(Path::new(name)), "{name}");
        }
        assert!(has_metadata_extension(Path::new("a.WebP")));
        assert!(!has_media_extension(Path::new("a.png")));
        assert!(has_pdf_extension(Path::new("a.PDF")));
        assert!(!has_pdf_extension(Path::new("a.pdf.txt")));
        assert!(!has_image_extension(Path::new("a.pdf")));
        for name in [
            "a.mp4", "a.M4A", "a.wav", "a.jpg", "a.Jpeg", "a.PNG", "a.webp", "a.Pdf", "a.MOV",
            "a.mkv", "a.WebM", "a.HEIC", "a.heif", "a.avif",
        ] {
            assert!(has_convert_extension(Path::new(name)), "{name}");
        }
        for name in ["a.gif", "a.tiff", "a.mp3", "a.avi", "png"] {
            assert!(!has_convert_extension(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn empty_or_unsupported_offers_accept_nothing() {
        let empty = classify(&[]).expect("empty offer");
        assert!(empty.paths.is_empty());
        assert_eq!(empty.skipped.summary(), None);

        let tmp = TempDir::new("unsupported");
        let accepted =
            classify(&[tmp.file("a.txt"), tmp.file("b.avi"), tmp.0.clone()]).expect("within limit");
        assert!(accepted.paths.is_empty());
        assert_eq!(
            accepted.skipped.summary().as_deref(),
            Some("3 items skipped: 1 folder, 2 unsupported files")
        );
    }

    #[test]
    fn bounds_every_offered_item_before_inspection() {
        let tmp = TempDir::new("limit");
        let video = tmp.file("a.mp4");
        let calls = Cell::new(0);

        // Duplicates and unsupported items count towards the bound too.
        let mut offered = vec![video.clone(); MAX_OFFERED_ITEMS];
        let at_limit =
            classify_with(&offered, counting(&calls), has_media_extension).expect("at limit");
        assert_eq!(at_limit.paths, vec![video]);
        assert_eq!(calls.get(), 1, "the drive is checked once per selection");

        calls.set(0);
        offered.push(tmp.0.join("notes.txt"));
        assert_eq!(
            classify_with(&offered, counting(&calls), has_media_extension).err(),
            Some(TOO_MANY_ITEMS)
        );
        assert_eq!(calls.get(), 0, "nothing is inspected over the bound");
        assert_eq!(
            check_offered_count(MAX_OFFERED_ITEMS + 1),
            Err(TOO_MANY_ITEMS)
        );
    }

    #[test]
    fn network_drives_are_skipped_before_metadata() {
        let tmp = TempDir::new("remote");
        let video = tmp.file("a.mp4");
        // Were the item inspected, an existing MP4 would be accepted.
        let accepted =
            classify_with(&[video], |_| false, has_media_extension).expect("within limit");
        assert!(accepted.paths.is_empty());
        assert_eq!(accepted.skipped.not_local, 1);
    }

    #[cfg(windows)]
    #[test]
    fn only_drive_letter_paths_are_local() {
        let tmp = TempDir::new("forms");
        let video = tmp.file("a.mp4");
        let calls = Cell::new(0);
        let offered = [
            r"\\server.invalid\share\a.mp4",
            r"\\?\UNC\server.invalid\share\a.mp4",
            r"\\.\pipe\a.mp4",
            r"\\?\GLOBALROOT\Device\a.mp4",
            r"C:a.mp4",
            r"\a.mp4",
            r"clip.mp4",
            r"C:\Windows\..\a.mp4",
            r"C:\notes.txt:hidden.mp4",
        ]
        .map(PathBuf::from);
        let accepted =
            classify_with(&offered, counting(&calls), has_media_extension).expect("within limit");
        assert!(accepted.paths.is_empty());
        assert_eq!(accepted.skipped.not_local, offered.len());
        assert_eq!(calls.get(), 0, "no drive was queried for these forms");

        // A verbatim drive path is still a local drive path.
        let verbatim = PathBuf::from(format!(r"\\?\{}", video.display()));
        let accepted = classify(std::slice::from_ref(&verbatim)).expect("within limit");
        assert_eq!(accepted.paths, vec![verbatim]);
    }

    #[cfg(windows)]
    #[test]
    fn the_temp_drive_is_local() {
        let tmp = TempDir::new("drive");
        let root = local_root(&tmp.0).expect("temp dir on a drive letter");
        assert!(local_volume(&root));
    }

    #[test]
    fn links_are_not_followed() {
        #[cfg(unix)]
        use std::os::unix::fs::{symlink as symlink_dir, symlink as symlink_file};
        #[cfg(windows)]
        use std::os::windows::fs::{symlink_dir, symlink_file};

        let tmp = TempDir::new("links");
        let target_dir = tmp.0.join("real");
        fs::create_dir(&target_dir).expect("create folder");
        let video = tmp.file("real/a.mp4");
        let file_link = tmp.0.join("link.mp4");
        let dir_link = tmp.0.join("linked");
        // Creating links needs Developer Mode or elevation on Windows; skip if unavailable.
        if symlink_file(&video, &file_link).is_err() || symlink_dir(&target_dir, &dir_link).is_err()
        {
            eprintln!("skipped: symbolic links cannot be created here");
            return;
        }

        let accepted =
            classify(&[file_link, dir_link.join("a.mp4"), dir_link]).expect("within limit");
        assert!(accepted.paths.is_empty());
        assert_eq!(accepted.skipped.links, 3);
    }

    /// The Explorer menu entry (#134) is offered for exactly the types Convertit opens.
    #[test]
    fn the_explorer_menu_lists_every_type_convertit_opens() {
        let hook = include_str!("../windows/explorer-menu.nsh");
        let listed = |verb: &str| -> Vec<&str> {
            let prefix = format!("!insertmacro {verb} ");
            hook.lines()
                .filter_map(|line| line.trim().strip_prefix(prefix.as_str()))
                .collect()
        };
        assert_eq!(listed("CONVERTIT_ADD_VERB"), CONVERT_EXTENSIONS);
        assert_eq!(listed("CONVERTIT_REMOVE_VERB"), CONVERT_EXTENSIONS);
    }
}
