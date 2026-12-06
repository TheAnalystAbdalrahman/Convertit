//! Reserve an output file and publish it without overwriting anything (#8).
//!
//! A job reserves a temporary file in the destination folder, lets the engine write into
//! it by path, and then publishes it under the first free final name. Publication refuses
//! an existing destination, so a file that appears after planning is never replaced; the
//! next candidate is tried instead. A failed or cancelled job removes only the file it
//! reserved, and only while it can prove that file is still the one it created.
//!
//! # Ownership
//!
//! The temporary file is created with `CREATE_NEW` directly in the destination folder, so
//! it is on the destination volume. This is checked against the folder's volume serial
//! number from `FILE_ID_INFO`. The creation handle stays open for the whole job as an
//! identity guard. While a handle is open, the file object cannot go away, so its file ID
//! cannot be reused. The guard has only `FILE_READ_ATTRIBUTES` access and shares read, write
//! and delete. Windows checks sharing only for read, write and delete access, so the engine
//! can open the file with any share mode, including `0`. If a held handle had `DELETE`
//! access, an ordinary writer that shares only read and write (CRT `_wsopen`, `fopen`) would
//! fail with a sharing violation. That is why `DELETE` is requested only after the engine
//! has finished.
//!
//! Until [`ReservedOutput::keep`], the file deletes itself: it is created through a second,
//! provisional handle with `DELETE` access and `FILE_FLAG_DELETE_ON_CLOSE`. If the process
//! ends before then, Windows closes that handle and removes the file, so a caller can
//! record the file's identity first and never leave an unrecorded file behind. `keep`
//! clears delete-on-close (`FILE_DISPOSITION_FLAG_ON_CLOSE` without `DELETE`, Windows 10
//! 1709 and later) and closes the provisional handle, after which the engine can open the
//! file. Publication keeps the file first if the caller has not.
//!
//! Publication and cleanup never reopen the temporary file by path. `ReOpenFile` derives a
//! new handle from the guard, and that handle always refers to the same file object. It then
//! renames the file with `FILE_RENAME_INFO` (`ReplaceIfExists` = FALSE) or marks it for
//! deletion. The derived handle does not share `DELETE`, so once it is open nobody else can
//! open the temporary entry to rename or delete it. Before acting, the module also checks
//! that the temporary path still names the reserved file, comparing `FILE_ID_INFO` without
//! following reparse points. If the engine or anyone else has put a different entry there,
//! nothing is published or removed and both entries are left in place. That check only
//! reads; every rename and deletion goes through the owned handle.
//!
//! The rename target is not resolved from a path either. `FILE_RENAME_INFO.RootDirectory`
//! is the destination folder handle opened at reservation, and `FileName` is one validated
//! simple name, so the file can only land in that folder object. The folder's path is
//! still compared with its reserved ID before publishing, but only to report a moved or
//! replaced folder early.
//!
//! # Contract
//!
//! `temp_path()` is a pathname handoff. It assumes the engine writes the file in place and
//! that the destination folder stays where it is while the engine writes. Final publication
//! and cleanup use owned handles and reject an ownership mismatch. Supporting arbitrary
//! shared destination ancestors, or ones moved concurrently, needs a controlled output
//! handoff from the caller first.
//!
//! # Scope
//!
//! Paths must be absolute, normalized local drive paths (`C:\...` or `\\?\C:\...`). Each path
//! is converted once into a single lossless UTF-16 `\\?\C:\...` form, and reservation,
//! publication and cleanup all use that form. UNC, device, volume-GUID and NT paths are
//! rejected. This validates local drive path syntax only; before wiring this to the engine, the
//! caller must establish that the destination is on a supported local volume. Behavior is
//! tested on local NTFS only. File systems without file IDs make
//! reservation fail with `Unsupported`. Flushing the engine's data for durability is not
//! handled here. On platforms other than Windows, reservation reports `Unsupported`.

#![cfg_attr(not(windows), allow(dead_code))]

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;

const MAX_RESERVE_ATTEMPTS: u32 = 100;
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
/// Temporary names are `.convertit-<pid>-<n>.part`.
const STAGING_PREFIX: &str = ".convertit-";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathError {
    /// Relative, drive-relative (`C:dir`) or rooted without a drive (`\dir`).
    NotAbsolute,
    /// UNC, device (`\\.\`), NT (`\??\`), volume-GUID or other `\\?\` namespaces.
    UnsupportedNamespace,
    InteriorNul,
    /// A `:` inside a name, which would address an alternate data stream.
    AlternateStream,
    /// Control characters or one of `< > " | ? *`.
    InvalidCharacter,
    /// `/`, empty, `.` or `..` parts, or a part ending in a dot or space.
    NotNormalized,
    /// A DOS device name (`CON`, `NUL`, `COM1`, ...) or the reservation's own name.
    ReservedName,
    TooLong,
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotAbsolute => "The path must be a full path that starts with a drive letter.",
            Self::UnsupportedNamespace => "Network, device and volume paths are not supported.",
            Self::InteriorNul => "The path contains a NUL character.",
            Self::AlternateStream => "The path names an alternate data stream.",
            Self::InvalidCharacter => "The path contains a character that names cannot use.",
            Self::NotNormalized => "The path has empty, '.' or '..' parts, trailing dots or '/'.",
            Self::ReservedName => "The path uses a name that Windows reserves.",
            Self::TooLong => "The path is too long.",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublishError {
    InvalidPath(PathError),
    /// Every candidate name was already taken.
    NoFreeName,
    /// A candidate was outside the reservation's folder.
    OtherFolder,
    /// Another handle still writes to or holds the temporary file.
    InUse,
    /// The temporary path no longer names the file this job created.
    OwnershipLost,
    /// The destination path no longer names the folder that was reserved in.
    DestinationChanged,
    /// The platform or file system does not provide what ownership checks need.
    Unsupported,
    /// The destination folder could not be opened, or a file could not be created in it.
    Folder(io::ErrorKind),
    /// Any other failure, such as one on the temporary file itself.
    Io(io::ErrorKind),
}

impl fmt::Display for PublishError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath(error) => fmt::Display::fmt(error, f),
            Self::NoFreeName => {
                f.write_str("No free output name is left in the destination folder.")
            }
            Self::OtherFolder => {
                f.write_str("The output must be saved next to its temporary file.")
            }
            Self::InUse => f.write_str("The temporary output file is still in use."),
            Self::OwnershipLost => {
                f.write_str("The temporary output file was replaced, so it was left untouched.")
            }
            Self::DestinationChanged => {
                f.write_str("The destination folder was moved or replaced.")
            }
            Self::Unsupported => {
                f.write_str("Saving outputs safely is not supported for this location.")
            }
            Self::Folder(kind) => match drive_problem(*kind) {
                Some(reason) => f.write_str(reason),
                None => write!(f, "The output could not be saved ({kind})."),
            },
            // Not about the folder, so only a full or read-only drive is named.
            Self::Io(kind) => match drive_full(*kind) {
                Some(reason) => f.write_str(reason),
                None => write!(f, "The output could not be saved ({kind})."),
            },
        }
    }
}

impl std::error::Error for PublishError {}

/// What a failed write means when the drive itself is the cause, whatever was being
/// written: it is full, or read-only (#33).
pub fn drive_full(kind: io::ErrorKind) -> Option<&'static str> {
    Some(match kind {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => {
            "The drive is full. Free up some space and try again."
        }
        io::ErrorKind::ReadOnlyFilesystem => {
            "The drive is read-only, so nothing can be saved on it."
        }
        _ => return None,
    })
}

/// What a failure to open the destination folder, or to create a file in it, means for the
/// person saving: a full or read-only drive ([`drive_full`]), a folder Convertit may not
/// write to, or one that is gone, as when a removable drive is taken out (#33). Only for
/// errors about the folder ([`PublishError::Folder`]); a file's own errors use
/// [`drive_full`].
pub fn drive_problem(kind: io::ErrorKind) -> Option<&'static str> {
    if let Some(reason) = drive_full(kind) {
        return Some(reason);
    }
    Some(match kind {
        io::ErrorKind::PermissionDenied => "Convertit is not allowed to save in this folder.",
        io::ErrorKind::NotFound => {
            "The folder could not be found. If it is on a removable drive, check that it is still connected."
        }
        _ => return None,
    })
}

/// A temporary output file owned by one job. Dropping it unpublished deletes it, if it
/// is provably still the file the job created.
#[derive(Debug)]
pub struct ReservedOutput(imp::Staged);

impl ReservedOutput {
    /// Creates an empty, uniquely named temporary file in `dir`. See the module docs for
    /// the accepted path forms. The file deletes itself, even if the process ends, until
    /// [`ReservedOutput::keep`].
    pub fn create(dir: &Path) -> Result<Self, PublishError> {
        imp::Staged::create(dir).map(Self)
    }

    /// Where the engine should write, in `\\?\` form so that long paths work. The engine may
    /// overwrite this file in place. If it replaces the file with a different one,
    /// publication fails with `OwnershipLost`.
    pub fn temp_path(&self) -> &Path {
        self.0.temp_path()
    }

    /// The volume and file ID of the file this reservation created, read from its own
    /// handle when it was created, so a file put in its place later never matches.
    pub fn identity(&self) -> (u64, [u8; 16]) {
        self.0.identity()
    }

    /// Stops the file from deleting itself when the process ends. Call this once its identity
    /// is recorded and before the engine opens it, which fails until then.
    pub fn keep(&mut self) -> Result<(), PublishError> {
        self.0.keep()
    }

    /// Lets go of the reservation the way a crash would: its handles close and no cleanup
    /// code runs.
    #[cfg(test)]
    pub(crate) fn abandon(self) {
        self.0.abandon();
    }

    /// Renames the temporary file to the first candidate that does not exist yet.
    /// Candidates must be in the reserved folder. Existing files are never replaced.
    /// Call this only after the engine has closed the file.
    pub fn publish_first_free<I>(self, candidates: I) -> Result<PathBuf, PublishError>
    where
        I: IntoIterator<Item = PathBuf>,
    {
        self.0.publish_first_free(&mut candidates.into_iter())
    }

    /// Removes the temporary file now and reports the outcome. Dropping does the same
    /// silently.
    pub fn discard(self) -> Result<(), PublishError> {
        self.0.discard()
    }
}

const BACKSLASH: u16 = b'\\' as u16;
const SLASH: u16 = b'/' as u16;
const COLON: u16 = b':' as u16;
const DOT: u16 = b'.' as u16;
const SPACE: u16 = b' ' as u16;
const QUESTION: u16 = b'?' as u16;
const INVALID_UNITS: [u16; 6] = [
    b'<' as u16,
    b'>' as u16,
    b'"' as u16,
    b'|' as u16,
    b'?' as u16,
    b'*' as u16,
];
/// `\\?\`: Win32 hands the rest of the path to the file system without rewriting it.
const VERBATIM: [u16; 4] = [BACKSLASH, BACKSLASH, QUESTION, BACKSLASH];
/// Length of `\\?\C:\`, the shortest canonical path.
const ROOT_LEN: usize = 7;
/// 32,767 UTF-16 units including the terminating NUL.
const MAX_LEN: usize = 32_766;

/// A validated local drive path in its one canonical form, `\\?\C:\a\b`. It has an upper-case
/// drive letter and no trailing separator except at the root. It is kept as UTF-16 so that
/// any name NTFS allows, including unpaired surrogates, round-trips unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LocalPath(Vec<u16>);

impl LocalPath {
    /// The single boundary where path input is checked and normalized.
    fn parse(raw: &[u16]) -> Result<Self, PathError> {
        if raw.contains(&0) {
            return Err(PathError::InteriorNul);
        }
        let (verbatim, body) = match raw.strip_prefix(&VERBATIM) {
            Some(rest) => (true, rest),
            None => (false, raw),
        };
        if !verbatim && matches!(raw.first(), Some(&(BACKSLASH | SLASH))) {
            // `\\server\share`, `\\.\device` and `\??\` are other namespaces. `\dir` is
            // relative to the current drive.
            let namespace = matches!(raw.get(1), Some(&(BACKSLASH | SLASH)))
                || raw.starts_with(&[BACKSLASH, QUESTION, QUESTION, BACKSLASH]);
            return Err(if namespace {
                PathError::UnsupportedNamespace
            } else {
                PathError::NotAbsolute
            });
        }
        let (letter, rest) = match body {
            [letter, COLON, rest @ ..] if is_ascii_letter(*letter) => (ascii_upper(*letter), rest),
            _ if verbatim => return Err(PathError::UnsupportedNamespace),
            _ => return Err(PathError::NotAbsolute),
        };
        let parts = match rest {
            [BACKSLASH, parts @ ..] => parts,
            [SLASH, ..] => return Err(PathError::NotNormalized),
            // `C:` or `C:dir` is relative to that drive's current folder.
            _ => return Err(PathError::NotAbsolute),
        };
        let mut canonical = Vec::with_capacity(ROOT_LEN + parts.len());
        canonical.extend_from_slice(&VERBATIM);
        canonical.extend_from_slice(&[letter, COLON, BACKSLASH]);
        if !parts.is_empty() {
            for (index, part) in parts.split(|&unit| unit == BACKSLASH).enumerate() {
                check_component(part)?;
                if index > 0 {
                    canonical.push(BACKSLASH);
                }
                canonical.extend_from_slice(part);
            }
        }
        if canonical.len() > MAX_LEN {
            return Err(PathError::TooLong);
        }
        Ok(Self(canonical))
    }

    fn join(&self, name: &[u16]) -> Result<Self, PathError> {
        check_component(name)?;
        let mut joined = self.0.clone();
        if joined.len() > ROOT_LEN {
            joined.push(BACKSLASH);
        }
        joined.extend_from_slice(name);
        if joined.len() > MAX_LEN {
            return Err(PathError::TooLong);
        }
        Ok(Self(joined))
    }

    /// The canonical parent folder and the final name, or `None` for a drive root.
    fn split(&self) -> Option<(&[u16], &[u16])> {
        if self.0.len() <= ROOT_LEN {
            return None;
        }
        let separator = self.0.iter().rposition(|&unit| unit == BACKSLASH)?;
        let parent_end = separator.max(ROOT_LEN);
        Some((&self.0[..parent_end], &self.0[separator + 1..]))
    }

    fn wide(&self) -> &[u16] {
        &self.0
    }
}

#[cfg(windows)]
impl LocalPath {
    fn from_path(path: &Path) -> Result<Self, PathError> {
        use std::os::windows::ffi::OsStrExt;
        Self::parse(&path.as_os_str().encode_wide().collect::<Vec<u16>>())
    }

    fn to_path_buf(&self) -> PathBuf {
        use std::os::windows::ffi::OsStringExt;
        PathBuf::from(std::ffi::OsString::from_wide(&self.0))
    }
}

fn check_component(part: &[u16]) -> Result<(), PathError> {
    if matches!(part, [] | [DOT] | [DOT, DOT]) {
        return Err(PathError::NotNormalized);
    }
    for &unit in part {
        // Callers that pass a single component (not split by the parser) must not smuggle either
        // separator past the component boundary.
        if unit == SLASH || unit == BACKSLASH {
            return Err(PathError::NotNormalized);
        }
        if unit == COLON {
            return Err(PathError::AlternateStream);
        }
        if unit < 0x20 || INVALID_UNITS.contains(&unit) {
            return Err(PathError::InvalidCharacter);
        }
    }
    // Win32 strips these, so `a.` and `a` would name the same file in one form but not the other.
    if matches!(part.last(), Some(&(DOT | SPACE))) {
        return Err(PathError::NotNormalized);
    }
    if is_device_name(part) {
        return Err(PathError::ReservedName);
    }
    Ok(())
}

/// DOS device names, which Win32 resolves to devices in any folder and with any extension.
fn is_device_name(part: &[u16]) -> bool {
    const NAMES: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
    let stem = part.split(|&unit| unit == DOT).next().unwrap_or(part);
    let end = stem
        .iter()
        .rposition(|&unit| unit != SPACE)
        .map_or(0, |last| last + 1);
    let stem = &stem[..end];
    if NAMES.iter().any(|name| eq_ascii_upper(stem, name)) {
        return true;
    }
    // COM0-COM9 and LPT0-LPT9, including the superscript digits ¹ ² ³.
    match stem {
        [a, b, c, digit] => {
            let prefix = [*a, *b, *c];
            (eq_ascii_upper(&prefix, "COM") || eq_ascii_upper(&prefix, "LPT"))
                && matches!(*digit, 0x30..=0x39 | 0xB2 | 0xB3 | 0xB9)
        }
        _ => false,
    }
}

fn ascii_upper(unit: u16) -> u16 {
    if (u16::from(b'a')..=u16::from(b'z')).contains(&unit) {
        unit - 0x20
    } else {
        unit
    }
}

fn is_ascii_letter(unit: u16) -> bool {
    (u16::from(b'A')..=u16::from(b'Z')).contains(&ascii_upper(unit))
}

/// Compares `units` with an upper-case ASCII `word`, ignoring ASCII case.
fn eq_ascii_upper(units: &[u16], word: &str) -> bool {
    units.len() == word.len()
        && units
            .iter()
            .zip(word.bytes())
            .all(|(&unit, byte)| ascii_upper(unit) == u16::from(byte))
}

fn eq_ignore_ascii_case(a: &[u16], b: &[u16]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(&x, &y)| ascii_upper(x) == ascii_upper(y))
}

/// No-replace publication needs handle-based rename and file IDs, which this slice only
/// implements for Windows. Elsewhere, reservation fails before anything is created.
#[cfg(not(windows))]
mod imp {
    use super::PublishError;
    use std::path::{Path, PathBuf};

    #[derive(Debug)]
    pub enum Staged {}

    impl Staged {
        pub fn create(_dir: &Path) -> Result<Self, PublishError> {
            Err(PublishError::Unsupported)
        }

        pub fn temp_path(&self) -> &Path {
            match *self {}
        }

        pub fn keep(&mut self) -> Result<(), PublishError> {
            match *self {}
        }

        #[cfg(test)]
        pub fn abandon(self) {
            match self {}
        }

        pub fn identity(&self) -> (u64, [u8; 16]) {
            match *self {}
        }

        pub fn publish_first_free(
            self,
            _candidates: &mut dyn Iterator<Item = PathBuf>,
        ) -> Result<PathBuf, PublishError> {
            match self {}
        }

        pub fn discard(self) -> Result<(), PublishError> {
            match self {}
        }
    }
}

/// Removes a temporary output that an earlier run reserved and never settled, if the file
/// at `path` is still that one: a regular file named like a reservation whose volume and
/// file ID are `identity`. Returns `true` once no such file is at `path`, including when
/// another file took its place, which is left alone. A path not named like a reservation
/// never held one, so it is never touched and gives `true`.
#[cfg(windows)]
pub fn remove_unsettled(path: &Path, identity: (u64, [u8; 16])) -> io::Result<bool> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if !(name.starts_with(STAGING_PREFIX) && name.ends_with(".part")) {
        return Ok(true);
    }
    imp::remove_if_same(path, identity)
}

#[cfg(not(windows))]
pub fn remove_unsettled(_path: &Path, _identity: (u64, [u8; 16])) -> io::Result<bool> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Handle-level helpers the rename journal (#13) shares: a folder handle, a file's
/// identity, and a rename inside a folder that never replaces an existing name.
#[cfg(windows)]
pub(crate) use imp::{file_identity, open_directory, rename_no_replace};

#[cfg(windows)]
mod imp {
    use super::{
        LocalPath, MAX_RESERVE_ATTEMPTS, NEXT_TEMP, PathError, PublishError, STAGING_PREFIX,
        eq_ignore_ascii_case,
    };
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::mem::offset_of;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::Ordering;
    use windows_sys::Wdk::Storage::FileSystem::{FileRenameInformation, NtSetInformationFile};
    use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, RtlNtStatusToDosError};
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_ON_CLOSE,
        FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_INFO_BY_HANDLE_CLASS,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
        FileAttributeTagInfo, FileDispositionInfo, FileDispositionInfoEx, FileIdInfo,
        FileStandardInfo, GetFileInformationByHandleEx, ReOpenFile, SetFileInformationByHandle,
    };
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

    const ERROR_SHARING_VIOLATION: i32 = 32;
    const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    /// Opens the entry itself: a link or junction is never followed.
    pub(super) const NO_FOLLOW: u32 = FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS;

    /// Mirrors `FILE_ID_INFO`. The pair is unique on the machine while a handle is open.
    #[repr(C)]
    #[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
    pub(super) struct FileId {
        pub(super) volume: u64,
        file: [u8; 16],
    }

    /// Mirrors `FILE_STANDARD_INFO`; the two flags are `BOOLEAN`s.
    #[repr(C)]
    #[derive(Default)]
    #[allow(dead_code)] // Filled in by the OS; only some fields are read.
    struct StandardInfo {
        allocation_size: i64,
        end_of_file: i64,
        number_of_links: u32,
        delete_pending: u8,
        directory: u8,
    }

    /// Mirrors `FILE_ATTRIBUTE_TAG_INFO`.
    #[repr(C)]
    #[derive(Default)]
    #[allow(dead_code)] // Filled in by the OS; only some fields are read.
    struct AttributeTagInfo {
        attributes: u32,
        reparse_tag: u32,
    }

    /// Mirrors the fixed part of `FILE_RENAME_INFO`. The first field is the
    /// `ReplaceIfExists`/`Flags` union; zero means "fail if the target exists".
    #[repr(C)]
    #[allow(dead_code)] // Only used to lay out a byte buffer.
    struct RenameInfo {
        replace_if_exists: u32,
        root_directory: *mut std::ffi::c_void,
        file_name_length: u32,
        file_name: [u16; 1],
    }

    const _: () = assert!(
        size_of::<FileId>() == 24
            && size_of::<StandardInfo>() == 24
            && size_of::<AttributeTagInfo>() == 8
    );

    #[derive(Debug)]
    pub struct Staged {
        dir: LocalPath,
        dir_path: PathBuf,
        dir_id: FileId,
        /// Traverse and attributes only, shares everything: it keeps `dir_id` from being
        /// reused without stopping anyone from renaming or deleting the folder, and it is
        /// the `RootDirectory` every publication rename is resolved against.
        dir_guard: File,
        name: Vec<u16>,
        temp_path: PathBuf,
        id: FileId,
        /// Attributes only; see "Ownership" in the module docs.
        guard: File,
        /// The creation handle, with `DELETE` and delete-on-close, until `keep`.
        provisional: Option<File>,
        settled: bool,
    }

    impl Staged {
        pub fn create(dir: &Path) -> Result<Self, PublishError> {
            let dir = LocalPath::from_path(dir).map_err(PublishError::InvalidPath)?;
            let dir_path = dir.to_path_buf();
            // Follows a link at the folder itself, as every later path-based open does.
            let dir_guard = open_directory(&dir_path).map_err(folder_error)?;
            let tag: AttributeTagInfo =
                query(&dir_guard, FileAttributeTagInfo).map_err(publish_error)?;
            if tag.attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
                return Err(PublishError::Io(io::ErrorKind::NotADirectory));
            }
            let dir_id: FileId =
                query(&dir_guard, FileIdInfo).map_err(|_| PublishError::Unsupported)?;

            for _ in 0..MAX_RESERVE_ATTEMPTS {
                let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
                let name: Vec<u16> = format!("{STAGING_PREFIX}{}-{n}.part", std::process::id())
                    .encode_utf16()
                    .collect();
                let temp_path = dir
                    .join(&name)
                    .map_err(PublishError::InvalidPath)?
                    .to_path_buf();
                // `write` only satisfies std's rule for `create_new`; `access_mode` replaces
                // the requested access. Delete-on-close needs `DELETE`.
                let created = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .access_mode(DELETE | FILE_READ_ATTRIBUTES)
                    .share_mode(SHARE_ALL)
                    .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_DELETE_ON_CLOSE)
                    .open(&temp_path);
                let provisional = match created {
                    Ok(file) => file,
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => return Err(folder_error(error)),
                };
                // Closing `provisional` on any early return removes the new file.
                let guard =
                    reopen(&provisional, FILE_READ_ATTRIBUTES, SHARE_ALL).map_err(publish_error)?;
                let id = match query::<FileId>(&guard, FileIdInfo) {
                    Ok(id) if id.volume == dir_id.volume => id,
                    result => {
                        return Err(match result {
                            Ok(_) => PublishError::DestinationChanged,
                            Err(_) => PublishError::Unsupported,
                        });
                    }
                };
                return Ok(Self {
                    dir,
                    dir_path,
                    dir_id,
                    dir_guard,
                    name,
                    temp_path,
                    id,
                    guard,
                    provisional: Some(provisional),
                    settled: false,
                });
            }
            Err(PublishError::Io(io::ErrorKind::AlreadyExists))
        }

        pub fn temp_path(&self) -> &Path {
            &self.temp_path
        }

        pub fn keep(&mut self) -> Result<(), PublishError> {
            let Some(provisional) = self.provisional.take() else {
                return Ok(());
            };
            // ON_CLOSE without DELETE clears the delete-on-close state.
            let flags: u32 = FILE_DISPOSITION_FLAG_ON_CLOSE;
            // SAFETY: `flags` is a complete FILE_DISPOSITION_INFO_EX (one ULONG) that outlives
            // the call, and the handle stays open for it.
            let ok = unsafe {
                SetFileInformationByHandle(
                    provisional.as_raw_handle(),
                    FileDispositionInfoEx,
                    (&raw const flags).cast(),
                    size_of::<u32>() as u32,
                )
            };
            if ok == 0 {
                let error = io::Error::last_os_error();
                // Still provisional: discarding it closes the handle, which removes it.
                self.provisional = Some(provisional);
                return Err(publish_error(error));
            }
            Ok(())
        }

        #[cfg(test)]
        pub fn abandon(mut self) {
            // Drop then only closes the handles.
            self.settled = true;
        }

        pub fn identity(&self) -> (u64, [u8; 16]) {
            (self.id.volume, self.id.file)
        }

        pub fn publish_first_free(
            mut self,
            candidates: &mut dyn Iterator<Item = PathBuf>,
        ) -> Result<PathBuf, PublishError> {
            self.keep()?;
            // Sharing only reading fails while a writer or deleter still has the file open,
            // and from here on blocks new ones.
            let mover = reopen(&self.guard, DELETE | FILE_READ_ATTRIBUTES, FILE_SHARE_READ)
                .map_err(publish_error)?;
            self.verify_owned(&mover)?;
            match path_id(&self.dir_path, FILE_FLAG_BACKUP_SEMANTICS) {
                Ok(id) if id == self.dir_id => {}
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(publish_error(error));
                }
                _ => return Err(PublishError::DestinationChanged),
            }
            for candidate in candidates {
                let target = LocalPath::from_path(&candidate).map_err(PublishError::InvalidPath)?;
                let Some((parent, name)) = target.split() else {
                    return Err(PublishError::InvalidPath(PathError::NotNormalized));
                };
                if parent != self.dir.wide() {
                    return Err(PublishError::OtherFolder);
                }
                if eq_ignore_ascii_case(name, &self.name) {
                    return Err(PublishError::InvalidPath(PathError::ReservedName));
                }
                // Resolved against the reserved folder object, not the path checked above.
                match rename_no_replace(&mover, &self.dir_guard, name) {
                    Ok(()) => {
                        self.settled = true;
                        return Ok(candidate);
                    }
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(publish_error(error)),
                }
            }
            Err(PublishError::NoFreeName)
        }

        pub fn discard(mut self) -> Result<(), PublishError> {
            self.settled = true;
            self.remove()
        }

        fn remove(&mut self) -> Result<(), PublishError> {
            // A provisional file goes when its handles close, which follows at once.
            if self.provisional.take().is_some() {
                return Ok(());
            }
            // Readers and writers that share DELETE may stay open. Not sharing DELETE stops
            // anyone from renaming the entry between the check and the deletion.
            let deleter = reopen(
                &self.guard,
                DELETE | FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
            )
            .map_err(publish_error)?;
            self.verify_owned(&deleter)?;
            delete_by_handle(&deleter).map_err(publish_error)
        }

        /// `claimed` comes from `ReOpenFile` on the guard, so it is the reserved object. This
        /// checks that the object is still a live regular file and that the path the engine
        /// was given still names it, so its output is in the object about to be acted on.
        fn verify_owned(&self, claimed: &File) -> Result<(), PublishError> {
            let id: FileId = query(claimed, FileIdInfo).map_err(publish_error)?;
            let standard: StandardInfo = query(claimed, FileStandardInfo).map_err(publish_error)?;
            let tag: AttributeTagInfo =
                query(claimed, FileAttributeTagInfo).map_err(publish_error)?;
            if id != self.id
                || standard.delete_pending != 0
                || standard.directory != 0
                || tag.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            {
                return Err(PublishError::OwnershipLost);
            }
            match path_id(&self.temp_path, NO_FOLLOW) {
                Ok(id) if id == self.id => Ok(()),
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(publish_error(error)),
                _ => Err(PublishError::OwnershipLost),
            }
        }
    }

    impl Drop for Staged {
        fn drop(&mut self) {
            if !self.settled {
                let _ = self.remove();
            }
        }
    }

    /// An error opening the destination folder or creating the temporary file in it.
    fn folder_error(error: io::Error) -> PublishError {
        match publish_error(error) {
            PublishError::Io(kind) => PublishError::Folder(kind),
            other => other,
        }
    }

    fn publish_error(error: io::Error) -> PublishError {
        if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) {
            PublishError::InUse
        } else {
            PublishError::Io(error.kind())
        }
    }

    /// An attribute-only handle. It never takes part in sharing checks.
    fn open_attributes(path: &Path, flags: u32) -> io::Result<File> {
        OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(SHARE_ALL)
            .custom_flags(flags)
            .open(path)
    }

    /// A folder handle usable as `FILE_RENAME_INFO.RootDirectory`. `FILE_TRAVERSE` lets
    /// relative opens go through it. Like attributes, it never takes part in sharing checks.
    pub(crate) fn open_directory(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .access_mode(FILE_TRAVERSE | FILE_READ_ATTRIBUTES)
            .share_mode(SHARE_ALL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
    }

    pub(super) fn path_id(path: &Path, flags: u32) -> io::Result<FileId> {
        query(&open_attributes(path, flags)?, FileIdInfo)
    }

    /// Deletes the entry at `path` itself if it is the regular file `identity`. Not sharing
    /// DELETE stops anyone from renaming the entry between the check and the deletion.
    /// Returns whether `path` is now free of that file.
    pub(super) fn remove_if_same(path: &Path, identity: (u64, [u8; 16])) -> io::Result<bool> {
        let file = match OpenOptions::new()
            .access_mode(DELETE | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(NO_FOLLOW)
            .open(path)
        {
            Ok(file) => file,
            // A missing folder gives NotFound too.
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
            Err(error) => return Err(error),
        };
        let id: FileId = query(&file, FileIdInfo)?;
        let standard: StandardInfo = query(&file, FileStandardInfo)?;
        let tag: AttributeTagInfo = query(&file, FileAttributeTagInfo)?;
        if (id.volume, id.file) != identity
            || standard.directory != 0
            || tag.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        {
            return Ok(true);
        }
        delete_by_handle(&file)?;
        Ok(true)
    }

    /// The volume serial number and 128-bit file ID of the object behind `file`.
    pub(crate) fn file_identity(file: &File) -> io::Result<(u64, [u8; 16])> {
        let id: FileId = query(file, FileIdInfo)?;
        Ok((id.volume, id.file))
    }

    /// Reads one fixed-size `FILE_*_INFO` record. `T` must be one of the `repr(C)` mirrors
    /// above. Those have only integer fields, so any bytes the OS writes form a valid `T`.
    fn query<T: Default>(file: &File, class: FILE_INFO_BY_HANDLE_CLASS) -> io::Result<T> {
        let mut info = T::default();
        // SAFETY: `info` is a live, writable buffer of exactly `size_of::<T>()` bytes, and the
        // handle stays open for the call.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                class,
                (&raw mut info).cast(),
                size_of::<T>() as u32,
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(info)
        }
    }

    /// Opens the object behind `file` again, without a path.
    fn reopen(file: &File, access: u32, share: u32) -> io::Result<File> {
        // SAFETY: `file` is an open handle. ReOpenFile only reads it and does not take
        // ownership.
        let handle = unsafe { ReOpenFile(file.as_raw_handle(), access, share, 0) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: ReOpenFile succeeded, so `handle` is a new handle that nothing else owns.
        Ok(unsafe { File::from_raw_handle(handle) })
    }

    /// Renames the file behind `file` to the simple name `target` inside the folder behind
    /// `root`, via `RootDirectory`. `target` must be one validated name component. It is
    /// never resolved as a path, so the process's current folder plays no part.
    /// `ReplaceIfExists` is FALSE, so an existing target, including a case-only match,
    /// gives `ERROR_ALREADY_EXISTS`. A target on another volume fails instead of copying.
    pub(crate) fn rename_no_replace(file: &File, root: &File, target: &[u16]) -> io::Result<()> {
        super::check_component(target).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let name_offset = offset_of!(RenameInfo, file_name);
        // The header, the name and a terminating NUL that `FileNameLength` does not count.
        let size = (name_offset + (target.len() + 1) * 2).max(size_of::<RenameInfo>());
        // Zeroed u64s: 8-byte aligned and `ReplaceIfExists` FALSE.
        let mut buffer = vec![0u64; size.div_ceil(8)];
        let info = buffer.as_mut_ptr().cast::<RenameInfo>();
        // SAFETY: `buffer` holds at least `size` bytes and is aligned for `RenameInfo`.
        // The writes stay inside it: the root handle, the length field, then the name at
        // `name_offset`. `root` is borrowed and stays open for the call below.
        unsafe {
            (&raw mut (*info).root_directory).write(root.as_raw_handle());
            (&raw mut (*info).file_name_length).write((target.len() * 2) as u32);
            let name = info.cast::<u8>().add(name_offset).cast::<u16>();
            std::ptr::copy_nonoverlapping(target.as_ptr(), name, target.len());
        }
        // The layout above is also FILE_RENAME_INFORMATION: the BOOLEAN/ULONG union, the
        // root handle and the length, then the name. The native call honours a non-null
        // `RootDirectory` with a relative name, which the Win32 wrapper rejects.
        // `file` comes from `ReOpenFile` without FILE_FLAG_OVERLAPPED, so the call
        // completes before returning and neither `status_block` nor `buffer` outlives it.
        // SAFETY: `status_block` is zeroed and writable for the call (an all-zero
        // IO_STATUS_BLOCK is valid). `buffer` is a complete FILE_RENAME_INFORMATION of
        // `size` bytes, the handle has DELETE access, and `root` is an open folder handle.
        let mut status_block: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
        let status = unsafe {
            NtSetInformationFile(
                file.as_raw_handle(),
                &mut status_block,
                buffer.as_ptr().cast(),
                size as u32,
                FileRenameInformation,
            )
        };
        if status >= 0 {
            Ok(())
        } else {
            // SAFETY: RtlNtStatusToDosError only maps the value.
            let code = unsafe { RtlNtStatusToDosError(status) };
            Err(io::Error::from_raw_os_error(code as i32))
        }
    }

    /// Deletes the file behind `file`. POSIX semantics remove the name at once, even
    /// while the guard is open. Older systems fall back to the classic flag, and the name
    /// then disappears when the last handle closes.
    fn delete_by_handle(file: &File) -> io::Result<()> {
        let flags: u32 = FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS;
        // SAFETY: `flags` is a complete FILE_DISPOSITION_INFO_EX (one ULONG) that outlives
        // the call.
        let posix = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfoEx,
                (&raw const flags).cast(),
                size_of::<u32>() as u32,
            )
        };
        if posix != 0 {
            return Ok(());
        }
        let delete_file: u8 = 1;
        // SAFETY: `delete_file` is a complete FILE_DISPOSITION_INFO (one BOOLEAN) that
        // outlives the call.
        let classic = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&raw const delete_file).cast(),
                1,
            )
        };
        if classic == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::fs::{self, OpenOptions};
    use std::io::{self, Write};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Barrier};
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    #[test]
    fn a_full_or_read_only_drive_is_said_plainly() {
        // Windows' "disk full" errors are the ones Rust reports as a full drive.
        for code in [112, 39] {
            let kind = io::Error::from_raw_os_error(code).kind();
            assert_eq!(kind, io::ErrorKind::StorageFull, "{code}");
        }
        assert_eq!(
            PublishError::Io(io::ErrorKind::StorageFull).to_string(),
            "The drive is full. Free up some space and try again."
        );
        assert_eq!(
            PublishError::Io(io::ErrorKind::ReadOnlyFilesystem).to_string(),
            "The drive is read-only, so nothing can be saved on it."
        );
        // Only an error about the folder is blamed on it; one on the temporary file, such as
        // a permission changed while the engine wrote it, is not.
        assert_eq!(
            PublishError::Folder(io::ErrorKind::PermissionDenied).to_string(),
            "Convertit is not allowed to save in this folder."
        );
        assert_eq!(
            PublishError::Io(io::ErrorKind::PermissionDenied).to_string(),
            "The output could not be saved (permission denied)."
        );
        assert_eq!(
            PublishError::Io(io::ErrorKind::NotFound).to_string(),
            "The output could not be saved (entity not found)."
        );
        assert_eq!(
            PublishError::Folder(io::ErrorKind::StorageFull).to_string(),
            PublishError::Io(io::ErrorKind::StorageFull).to_string()
        );
        assert_eq!(
            PublishError::Io(io::ErrorKind::Interrupted).to_string(),
            "The output could not be saved (operation interrupted)."
        );
        assert_eq!(
            drive_problem(io::ErrorKind::QuotaExceeded),
            drive_problem(io::ErrorKind::StorageFull)
        );
        assert_eq!(drive_problem(io::ErrorKind::InvalidData), None);
        // A file's own errors are not blamed on the folder.
        assert_eq!(
            drive_full(io::ErrorKind::StorageFull),
            drive_problem(io::ErrorKind::StorageFull)
        );
        assert_eq!(drive_full(io::ErrorKind::PermissionDenied), None);
        assert_eq!(drive_full(io::ErrorKind::NotFound), None);
    }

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

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    fn parse(text: &str) -> Result<Vec<u16>, PathError> {
        LocalPath::parse(&wide(text)).map(|path| path.0)
    }

    fn verbatim(path: &Path) -> PathBuf {
        let mut out = OsString::from(r"\\?\");
        out.push(path.as_os_str());
        PathBuf::from(out)
    }

    #[test]
    fn an_unsettled_reservation_is_removed_only_while_it_is_the_same_file() {
        let dir = TempDir::new("unsettled");
        // A crash leaves the reservation behind without settling it.
        let mut reserved = ReservedOutput::create(&dir.0).unwrap();
        reserved.keep().unwrap();
        let (path, identity) = (reserved.temp_path().to_path_buf(), reserved.identity());
        reserved.abandon();
        fs::write(&path, b"partial").unwrap();

        // Another file in its place is left alone, and the reservation counts as gone.
        let moved = dir.file("moved.part");
        fs::rename(&path, &moved).unwrap();
        fs::write(&path, b"someone else's").unwrap();
        assert!(remove_unsettled(&path, identity).unwrap());
        assert_eq!(fs::read(&path).unwrap(), b"someone else's");

        fs::remove_file(&path).unwrap();
        fs::rename(&moved, &path).unwrap();
        assert!(remove_unsettled(&path, identity).unwrap());
        assert!(!path.exists());
        // Already removed, or its folder is gone.
        assert!(remove_unsettled(&path, identity).unwrap());
        let in_missing = dir.file("gone").join(path.file_name().unwrap());
        assert!(remove_unsettled(&in_missing, identity).unwrap());

        // Only reservation names are ever touched.
        let other = dir.file("song.mp3");
        fs::write(&other, b"music").unwrap();
        let id = file_identity(&fs::File::open(&other).unwrap()).unwrap();
        assert!(remove_unsettled(&other, id).unwrap());
        assert_eq!(fs::read(&other).unwrap(), b"music");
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

        // A name that is not valid Unicode (an unpaired surrogate) survives unchanged.
        let mut odd = OsString::from_wide(&[u16::from(b'a'), 0xD800]);
        odd.push(".mp3");
        let reserved = ReservedOutput::create(&dir.0).unwrap();
        fs::write(reserved.temp_path(), b"odd").unwrap();
        let target = dir.0.join(&odd);
        assert_eq!(reserved.publish_first_free([target.clone()]), Ok(target));
        let listed: Vec<OsString> = fs::read_dir(&dir.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(listed.contains(&odd));
        assert_eq!(fs::read(dir.0.join(&odd)).unwrap(), b"odd");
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
        let reserved = ReservedOutput::create(&dir.0).unwrap();
        fs::write(reserved.temp_path(), b"partial").unwrap();
        assert_eq!(reserved.discard(), Ok(()));
        assert_eq!(names(&dir.0), ["keep.mp3"]);
        assert_eq!(fs::read(dir.file("keep.mp3")).unwrap(), b"keep");
    }

    #[test]
    fn a_reservation_removes_itself_if_abandoned_before_it_is_kept() {
        let dir = TempDir::new("abandoned");
        // As a crash before the caller recorded it: the handles close and no code runs.
        let reserved = ReservedOutput::create(&dir.0).unwrap();
        assert_eq!(names(&dir.0).len(), 1);
        reserved.abandon();
        assert!(names(&dir.0).is_empty());

        // Once kept it stays, for recovery to remove by its recorded identity.
        let mut reserved = ReservedOutput::create(&dir.0).unwrap();
        reserved.keep().unwrap();
        reserved.keep().unwrap();
        let path = reserved.temp_path().to_path_buf();
        reserved.abandon();
        assert!(path.exists());
        fs::remove_file(&path).unwrap();

        // Discarding or publishing one that was never kept works as before.
        let reserved = ReservedOutput::create(&dir.0).unwrap();
        assert_eq!(reserved.discard(), Ok(()));
        assert!(names(&dir.0).is_empty());
        let reserved = ReservedOutput::create(&dir.0).unwrap();
        fs::write(reserved.temp_path(), b"done").unwrap();
        let out = dir.file("out.mp3");
        assert_eq!(reserved.publish_first_free([out.clone()]), Ok(out.clone()));
        assert_eq!(fs::read(&out).unwrap(), b"done");
        assert_eq!(names(&dir.0), ["out.mp3"]);
    }

    #[test]
    fn never_publishes_or_removes_an_entry_it_did_not_create() {
        let dir = TempDir::new("owner");
        // Publication: the staged name was moved away and a foreign file put in its place.
        let mut reserved = ReservedOutput::create(&dir.0).unwrap();
        reserved.keep().unwrap();
        let staged = reserved.temp_path().to_path_buf();
        fs::write(&staged, b"ours").unwrap();
        fs::rename(&staged, dir.file("moved-1.part")).unwrap();
        fs::write(&staged, b"foreign").unwrap();
        let result = reserved.publish_first_free([dir.file("out.mp3")]);
        assert_eq!(result, Err(PublishError::OwnershipLost));
        assert_eq!(fs::read(&staged).unwrap(), b"foreign");
        assert_eq!(fs::read(dir.file("moved-1.part")).unwrap(), b"ours");
        assert!(!dir.file("out.mp3").exists());

        // Cleanup: the same swap, then the job is cancelled.
        let mut reserved = ReservedOutput::create(&dir.0).unwrap();
        reserved.keep().unwrap();
        let staged = reserved.temp_path().to_path_buf();
        fs::rename(&staged, dir.file("moved-2.part")).unwrap();
        fs::write(&staged, b"foreign").unwrap();
        assert_eq!(reserved.discard(), Err(PublishError::OwnershipLost));
        assert_eq!(fs::read(&staged).unwrap(), b"foreign");
        assert!(dir.file("moved-2.part").exists());
    }

    #[test]
    fn staging_does_not_block_ordinary_writers() {
        let dir = TempDir::new("writer");
        let share_all = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let crt_share = FILE_SHARE_READ | FILE_SHARE_WRITE;

        // Control: a held DELETE handle stops a writer that does not share DELETE.
        let control = dir.file("control.bin");
        fs::write(&control, b"").unwrap();
        let holder = OpenOptions::new()
            .access_mode(DELETE)
            .share_mode(share_all)
            .open(&control)
            .unwrap();
        let blocked = OpenOptions::new()
            .write(true)
            .share_mode(crt_share)
            .open(&control)
            .unwrap_err();
        assert_eq!(blocked.raw_os_error(), Some(32)); // ERROR_SHARING_VIOLATION
        drop(holder);
        fs::remove_file(&control).unwrap();

        // Until it is kept, the reservation's provisional handle does the same.
        let mut reserved = ReservedOutput::create(&dir.0).unwrap();
        let blocked = OpenOptions::new()
            .write(true)
            .share_mode(crt_share)
            .open(reserved.temp_path())
            .unwrap_err();
        assert_eq!(blocked.raw_os_error(), Some(32));

        // Once kept, its guard does not: CRT-style and exclusive writers both open it.
        reserved.keep().unwrap();
        let mut writer = OpenOptions::new()
            .write(true)
            .share_mode(crt_share)
            .open(reserved.temp_path())
            .unwrap();
        writer.write_all(b"crt").unwrap();
        drop(writer);
        let mut writer = OpenOptions::new()
            .write(true)
            .truncate(true)
            .share_mode(0)
            .open(reserved.temp_path())
            .unwrap();
        writer.write_all(b"exclusive").unwrap();
        drop(writer);
        let target = dir.file("out.mp3");
        assert_eq!(
            reserved.publish_first_free([target.clone()]),
            Ok(target.clone())
        );
        assert_eq!(fs::read(&target).unwrap(), b"exclusive");

        // Publishing while the writer is still open is refused. Cleanup cannot claim the
        // file either, so it is left in place rather than removed by path.
        let mut reserved = ReservedOutput::create(&dir.0).unwrap();
        reserved.keep().unwrap();
        let staged = reserved.temp_path().to_path_buf();
        let mut writer = OpenOptions::new()
            .write(true)
            .share_mode(crt_share)
            .open(&staged)
            .unwrap();
        writer.write_all(b"busy").unwrap();
        let result = reserved.publish_first_free([dir.file("busy.mp3")]);
        assert_eq!(result, Err(PublishError::InUse));
        drop(writer);
        assert_eq!(fs::read(&staged).unwrap(), b"busy");
        assert!(!dir.file("busy.mp3").exists());
        assert_eq!(fs::read(&target).unwrap(), b"exclusive");
    }

    #[test]
    fn refuses_to_publish_under_its_own_temporary_name() {
        let dir = TempDir::new("self");
        let reserved = ReservedOutput::create(&dir.0).unwrap();
        let own = reserved
            .temp_path()
            .file_name()
            .unwrap()
            .to_ascii_uppercase();
        let result = reserved.publish_first_free([dir.0.join(own)]);
        assert_eq!(
            result,
            Err(PublishError::InvalidPath(PathError::ReservedName))
        );
        assert!(names(&dir.0).is_empty());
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
    fn rename_resolves_the_name_against_the_directory_handle() {
        let source = TempDir::new("anchor-src");
        let dest = TempDir::new("anchor-dst");
        let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let name = format!("anchored-{}-{n}.bin", std::process::id());
        let file = source.file("moving.bin");
        fs::write(&file, b"moved").unwrap();
        fs::write(dest.file("taken.bin"), b"original").unwrap();
        let root = imp::open_directory(&dest.0).unwrap();
        let mover = OpenOptions::new()
            .access_mode(DELETE)
            .share_mode(FILE_SHARE_READ)
            .open(&file)
            .unwrap();

        // An existing name in the handle's folder is never replaced.
        let taken = imp::rename_no_replace(&mover, &root, &wide("taken.bin")).unwrap_err();
        assert_eq!(taken.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(dest.file("taken.bin")).unwrap(), b"original");

        // A relative name lands in the handle's folder, not in the current folder.
        imp::rename_no_replace(&mover, &root, &wide(&name)).unwrap();
        drop(mover);
        assert_eq!(fs::read(dest.file(&name)).unwrap(), b"moved");
        assert!(!std::env::current_dir().unwrap().join(&name).exists());
        assert!(names(&source.0).is_empty());

        // Anything other than one simple name is refused before Windows sees it.
        let other = source.file("other.bin");
        fs::write(&other, b"").unwrap();
        let mover = OpenOptions::new()
            .access_mode(DELETE)
            .share_mode(FILE_SHARE_READ)
            .open(&other)
            .unwrap();
        for bad in [r"..\x.bin", r"sub\x.bin", r"C:\x.bin", ""] {
            let error = imp::rename_no_replace(&mover, &root, &wide(bad)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{bad}");
        }
        drop(mover);
        assert_eq!(names(&source.0), ["other.bin"]);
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
    fn stages_on_the_destination_volume_beyond_max_path() {
        let dir = TempDir::new("long");
        let deep = dir.0.join("d".repeat(120)).join("e".repeat(120));
        fs::create_dir_all(&deep).unwrap();
        let long_deep = verbatim(&deep);
        let name = |suffix: &str| format!("{}{suffix}.mp3", "f".repeat(60));
        let existing = deep.join(name(""));
        assert!(existing.as_os_str().len() > 260);
        fs::write(&existing, b"original").unwrap();

        // Both input forms map to one representation: a regular folder with extended-length
        // candidates, then the reverse.
        for (folder, base, expected) in [(&deep, &long_deep, " (1)"), (&long_deep, &deep, " (2)")] {
            let reserved = ReservedOutput::create(folder).unwrap();
            let staged = reserved.temp_path().to_path_buf();
            assert!(staged.as_os_str().encode_wide().take(4).eq(wide(r"\\?\")));
            assert_eq!(staged.parent(), Some(long_deep.as_path()));
            let staged_id = imp::path_id(&staged, imp::NO_FOLLOW).unwrap();
            let folder_id = imp::path_id(&deep, imp::NO_FOLLOW).unwrap();
            assert_eq!(staged_id.volume, folder_id.volume);
            fs::write(&staged, expected.as_bytes()).unwrap();
            let candidates: Vec<PathBuf> = ["", " (1)", " (2)"]
                .into_iter()
                .map(|suffix| base.join(name(suffix)))
                .collect();
            let published = reserved.publish_first_free(candidates).unwrap();
            assert_eq!(published, base.join(name(expected)));
            assert_eq!(fs::read(&published).unwrap(), expected.as_bytes());
        }
        assert_eq!(fs::read(&existing).unwrap(), b"original");
        assert_eq!(names(&deep).len(), 3);
    }

    #[test]
    fn reports_typed_errors_for_unusable_folders() {
        let dir = TempDir::new("missing");
        let missing = ReservedOutput::create(&dir.file("nope")).unwrap_err();
        assert_eq!(missing, PublishError::Folder(io::ErrorKind::NotFound));
        assert_eq!(
            missing.to_string(),
            "The folder could not be found. If it is on a removable drive, check that it is still connected."
        );
        fs::write(dir.file("file"), b"").unwrap();
        let file = ReservedOutput::create(&dir.file("file")).unwrap_err();
        assert_eq!(file, PublishError::Io(io::ErrorKind::NotADirectory));
        for (path, error) in [
            ("out", PathError::NotAbsolute),
            (r"\\srv\share\out", PathError::UnsupportedNamespace),
            (r"C:\out\..\out", PathError::NotNormalized),
        ] {
            let result = ReservedOutput::create(Path::new(path)).unwrap_err();
            assert_eq!(result, PublishError::InvalidPath(error), "{path}");
        }
        assert_eq!(names(&dir.0), ["file"]);
    }

    #[test]
    fn accepts_local_drive_paths_in_one_canonical_form() {
        let expected = Ok(wide(r"\\?\C:\a\b.mp3"));
        assert_eq!(parse(r"C:\a\b.mp3"), expected);
        assert_eq!(parse(r"c:\a\b.mp3"), expected);
        assert_eq!(parse(r"\\?\C:\a\b.mp3"), expected);
        assert_eq!(parse(r"\\?\c:\a\b.mp3"), expected);
        assert_eq!(parse(r"C:\"), Ok(wide(r"\\?\C:\")));
        assert_eq!(parse(r"C:\a b\ü 音~1.x"), Ok(wide(r"\\?\C:\a b\ü 音~1.x")));

        let mut lone = wide(r"C:\a\x");
        lone.push(0xDC00);
        let parsed = LocalPath::parse(&lone).unwrap();
        assert_eq!(parsed.0[4..], lone[..]);
        let round_trip: Vec<u16> = parsed.to_path_buf().as_os_str().encode_wide().collect();
        assert_eq!(round_trip, parsed.0);

        let root = LocalPath::parse(&wide(r"C:\")).unwrap();
        let file = root.join(&wide("x")).unwrap();
        assert_eq!(file.0, wide(r"\\?\C:\x"));
        assert_eq!(file.split(), Some((root.wide(), &wide("x")[..])));
        assert_eq!(root.split(), None);
    }

    #[test]
    fn rejects_unsupported_and_inconsistent_paths() {
        use PathError::*;
        for (path, error) in [
            ("out", NotAbsolute),
            ("C:", NotAbsolute),
            ("C:out", NotAbsolute),
            (r"\out", NotAbsolute),
            (r"\\srv\share\a", UnsupportedNamespace),
            ("//srv/share/a", UnsupportedNamespace),
            (r"\\?\UNC\srv\share\a", UnsupportedNamespace),
            (r"\\.\C:\a", UnsupportedNamespace),
            (r"\??\C:\a", UnsupportedNamespace),
            (
                r"\\?\GLOBALROOT\Device\HarddiskVolume1\a",
                UnsupportedNamespace,
            ),
            (
                r"\\?\Volume{00000000-0000-0000-0000-000000000000}\a",
                UnsupportedNamespace,
            ),
            ("C:/a", NotNormalized),
            (r"C:\a/b", NotNormalized),
            (r"C:\a\\b", NotNormalized),
            (r"C:\a\", NotNormalized),
            (r"C:\a\.\b", NotNormalized),
            (r"C:\a\..\b", NotNormalized),
            (r"C:\a\b.", NotNormalized),
            (r"C:\a\b ", NotNormalized),
            (r"C:\a\b.mp3:s", AlternateStream),
            (r"C:\a\b.mp3::$DATA", AlternateStream),
            (r"C:\a\b?.mp3", InvalidCharacter),
            (r"C:\a\b*.mp3", InvalidCharacter),
            ("C:\\a\\b\u{1}", InvalidCharacter),
            (r"C:\a\CON", ReservedName),
            (r"C:\a\nul.mp3", ReservedName),
            (r"C:\a\com1 .txt", ReservedName),
            ("C:\\a\\LPT\u{b9}", ReservedName),
        ] {
            assert_eq!(parse(path), Err(error), "{path}");
        }
        let mut nul = wide(r"C:\a");
        nul.push(0);
        nul.extend(wide("b"));
        assert_eq!(LocalPath::parse(&nul), Err(InteriorNul));
        let long = format!(r"C:\{}", vec!["d".repeat(200); 170].join(r"\"));
        assert_eq!(parse(&long), Err(TooLong));
    }
}
