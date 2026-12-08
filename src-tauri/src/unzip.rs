//! Checks and unpacks Zip archives (#135).
//!
//! [`list`] reads the archive's central directory and checks every entry before anything
//! is written. One unsafe entry refuses the whole archive, so a refused archive writes
//! nothing:
//! - names are decoded as UTF-8 when the zip says so or they are valid UTF-8, and otherwise
//!   with the system's OEM code page, as Windows Explorer and 7-Zip do;
//! - a name may not be absolute or hold `..`, a drive, a `:` stream, characters Windows
//!   refuses, a trailing dot or space, or a device name such as `CON` or `com1.txt`;
//! - two names that Windows would treat as the same, such as `Read.txt` and `READ.TXT`, or
//!   a file and a folder of one name, are refused rather than one replacing the other;
//! - password-protected entries, compression other than Stored and Deflate, entries that
//!   share bytes, and entries that claim to unpack to more than Deflate can produce are
//!   refused.
//!
//! Links are left out and counted, never created. [`extract`] then writes the checked
//! entries into a new, empty folder. No path inside that folder is ever resolved: each
//! folder is opened by its one name inside the folder above it, and must be a plain folder,
//! not a link; each file is created new by its one name inside its folder, so nothing is
//! replaced or written through a link, even one put there while unpacking. Every byte is
//! counted against the size the archive declares, and the zip reader checks each file's
//! CRC.

// The extract job uses this in the next change.
#![allow(dead_code)]

use std::collections::HashMap;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use zip::{CompressionMethod, ZipArchive};

use crate::archive_name::{check_part, fold};

pub use crate::zip_create::Stopped;

/// The most entries an archive may hold.
pub(crate) const MAX_ENTRIES: usize = 1_000_000;
/// How deep an entry's folders may nest.
const MAX_DEPTH: usize = 128;
/// Deflate unpacks to at most about 1032 times its compressed size. An entry that claims
/// more than this many times, plus a little, is refused as a zip bomb or damaged.
const MAX_RATIO: u64 = 1100;
const RATIO_SLACK: u64 = 1024;
/// General-purpose flag bit 11: the entry's name is UTF-8.
const UTF8_FLAG: u16 = 0x0800;
/// The file-type bits of a Unix mode, and their value for a folder.
const S_IFMT: u32 = 0o170_000;
const S_IFDIR: u32 = 0o040_000;
const CHUNK: usize = 1024 * 1024;

const DAMAGED: &str = "This file is damaged or is not a Zip archive.";
pub(crate) const PASSWORD: &str = "This archive is protected by a password. Convertit cannot unpack password-protected archives yet.";

/// One checked entry to unpack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub(crate) index: usize,
    /// Where it unpacks to, inside the target folder.
    pub path: PathBuf,
    pub folder: bool,
    /// The size the archive declares for a file; 0 for a folder.
    pub size: u64,
}

/// What an archive unpacks to.
#[derive(Debug, Default)]
pub struct Listing {
    pub items: Vec<Item>,
    /// The bytes of all the files together.
    pub total: u64,
    /// Links left out.
    pub links: usize,
}

pub(crate) fn failed(message: impl Into<String>) -> Stopped {
    Stopped::Failed(message.into())
}

pub(crate) fn refused(name: &str, why: &str) -> Stopped {
    failed(format!("{name:?} {why}, so this archive was not unpacked."))
}

pub(crate) fn check_cancel(cancel: &AtomicBool) -> Result<(), Stopped> {
    if cancel.load(Ordering::Relaxed) {
        Err(Stopped::Cancelled)
    } else {
        Ok(())
    }
}

/// Opens an archive, or says it is damaged.
pub fn open<R: Read + Seek>(reader: R) -> Result<ZipArchive<R>, Stopped> {
    ZipArchive::new(reader).map_err(|error| match error {
        zip::result::ZipError::Io(error) => failed(format!("Could not read the archive: {error}")),
        _ => failed(DAMAGED),
    })
}

/// Checks every entry of `archive` and lists what it unpacks to, or says why it may not
/// be unpacked.
pub fn list<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    cancel: &AtomicBool,
) -> Result<Listing, Stopped> {
    #[cfg(windows)]
    let code_page = windows_sys::Win32::Globalization::CP_OEMCP;
    #[cfg(not(windows))]
    let code_page = 0;
    list_in(archive, cancel, code_page)
}

fn list_in<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    cancel: &AtomicBool,
    code_page: u32,
) -> Result<Listing, Stopped> {
    if archive.len() > MAX_ENTRIES {
        return Err(failed(
            "This archive holds more than a million items, more than Convertit unpacks.",
        ));
    }
    if archive.has_duplicate_names() {
        return Err(failed(
            "This archive holds two items of the same name, so it was not unpacked.",
        ));
    }
    let metadata = archive.metadata();
    let mut listing = Listing::default();
    // Each place something unpacks to, as Windows compares names: whether it is a folder,
    // and the name it came from.
    let mut places: HashMap<String, (bool, String)> = HashMap::new();
    for index in 0..metadata.len() {
        check_cancel(cancel)?;
        let entry = metadata.entry(index).map_err(|_| failed(DAMAGED))?;
        let flagged = entry.flags().as_u16() & UTF8_FLAG != 0;
        let Some(name) = decode(entry.name_raw(), flagged, code_page) else {
            let shown = String::from_utf8_lossy(entry.name_raw()).into_owned();
            return Err(refused(&shown, "has a name that is not valid text"));
        };
        if entry.is_symlink() {
            listing.links += 1;
            continue;
        }
        if entry.encrypted() {
            return Err(failed(PASSWORD));
        }
        let (parts, marked) = components(&name).map_err(|why| refused(&name, why))?;
        // The zip crate's own test looks at the raw name's last byte, which in a legacy
        // code page can end a character rather than mean `\`: "表" in code page 932 is
        // 0x95 0x5C. The decoded name says whether it ends in a separator, and a Unix mode
        // may say it is a folder.
        let folder = marked
            || entry
                .unix_mode()
                .is_some_and(|mode| mode & S_IFMT == S_IFDIR);
        let size = if folder { 0 } else { entry.size() };
        if !folder {
            match entry.compression() {
                CompressionMethod::Stored if size != entry.compressed_size() => {
                    return Err(refused(&name, "is damaged"));
                }
                CompressionMethod::Stored => {}
                CompressionMethod::Deflated
                    if size
                        > entry
                            .compressed_size()
                            .saturating_mul(MAX_RATIO)
                            .saturating_add(RATIO_SLACK) =>
                {
                    return Err(refused(
                        &name,
                        "claims to unpack to far more than it can hold",
                    ));
                }
                CompressionMethod::Deflated => {}
                other => {
                    return Err(refused(
                        &name,
                        &format!("uses a compression method Convertit cannot unpack ({other:?})"),
                    ));
                }
            }
        }
        claim(&mut places, &parts, folder, &name)?;
        listing.total = listing
            .total
            .checked_add(size)
            .ok_or_else(|| failed(DAMAGED))?;
        listing.items.push(Item {
            index,
            path: parts.iter().collect(),
            folder,
            size,
        });
    }
    // Entries that share their compressed bytes are how small archives unpack to huge ones.
    if archive
        .has_overlapping_files()
        .map_err(|_| failed(DAMAGED))?
    {
        return Err(failed(
            "This archive's items share their contents, as zip bombs do, so it was not unpacked.",
        ));
    }
    Ok(listing)
}

/// Decodes an entry's name: UTF-8 when it is flagged or valid, otherwise `code_page`.
fn decode(raw: &[u8], flagged: bool, code_page: u32) -> Option<String> {
    if let Ok(name) = std::str::from_utf8(raw) {
        return Some(name.to_owned());
    }
    if flagged {
        return None;
    }
    from_code_page(raw, code_page)
}

#[cfg(windows)]
fn from_code_page(raw: &[u8], code_page: u32) -> Option<String> {
    use windows_sys::Win32::Globalization::{MB_ERR_INVALID_CHARS, MultiByteToWideChar};
    let len = i32::try_from(raw.len()).ok()?;
    // SAFETY: `raw` holds `len` bytes; a null output with length 0 asks only for the length.
    let needed = unsafe {
        MultiByteToWideChar(
            code_page,
            MB_ERR_INVALID_CHARS,
            raw.as_ptr(),
            len,
            std::ptr::null_mut(),
            0,
        )
    };
    let mut wide = vec![0u16; usize::try_from(needed).ok().filter(|&n| n > 0)?];
    // SAFETY: `wide` holds `needed` UTF-16 units, the length asked for above.
    let written = unsafe {
        MultiByteToWideChar(
            code_page,
            MB_ERR_INVALID_CHARS,
            raw.as_ptr(),
            len,
            wide.as_mut_ptr(),
            needed,
        )
    };
    if written != needed {
        return None;
    }
    String::from_utf16(&wide).ok()
}

#[cfg(not(windows))]
fn from_code_page(_raw: &[u8], _code_page: u32) -> Option<String> {
    None
}

/// Splits a name into the folders and name it unpacks to, and whether it names a folder,
/// or says why it may not be unpacked.
pub(crate) fn components(name: &str) -> Result<(Vec<String>, bool), &'static str> {
    let folder = name.ends_with(['/', '\\']);
    let path = if folder {
        &name[..name.len() - 1]
    } else {
        name
    };
    if path.starts_with(['/', '\\']) {
        return Err("is an absolute path");
    }
    // "a/." names no file of its own: it would become "a".
    if !folder && path.rsplit(['/', '\\']).next() == Some(".") {
        return Err("has no name");
    }
    let mut parts = Vec::new();
    for part in path.split(['/', '\\']) {
        match part {
            "" => return Err("has an empty folder name"),
            "." => {}
            ".." => return Err("points outside the folder it unpacks to"),
            _ => {
                check_part(part)?;
                parts.push(part.to_owned());
            }
        }
    }
    if parts.is_empty() {
        return Err("has no name");
    }
    if parts.len() > MAX_DEPTH {
        return Err("is nested too deeply");
    }
    Ok((parts, folder))
}

/// Records where an entry and its folders unpack to, or refuses it when it would land
/// where another entry does: two files, or a file and a folder, of one name. Two folders
/// of one name are one folder.
pub(crate) fn claim(
    places: &mut HashMap<String, (bool, String)>,
    parts: &[String],
    folder: bool,
    name: &str,
) -> Result<(), Stopped> {
    let mut path = String::new();
    for (depth, part) in parts.iter().enumerate() {
        if depth > 0 {
            path.push('/');
        }
        path.push_str(part);
        let is_folder = folder || depth + 1 < parts.len();
        match places.get(&fold(&path)) {
            None => {
                places.insert(fold(&path), (is_folder, name.to_owned()));
            }
            Some((true, _)) if is_folder => {}
            Some((_, other)) => {
                return Err(failed(format!(
                    "{other:?} and {name:?} would unpack to the same place, so this archive was not unpacked."
                )));
            }
        }
    }
    Ok(())
}

/// Unpacks `listing`'s items from `archive` into `target`, an empty folder, calling
/// `progress` with the bytes written so far. On an error or cancel, what was written
/// stays in `target` for the caller to remove.
pub fn extract<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    listing: &Listing,
    target: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<(), Stopped> {
    let mut unpacker = Unpacker::new(target, cancel, progress);
    for item in &listing.items {
        if item.folder {
            unpacker.folder(item)?;
            continue;
        }
        let mut entry = archive
            .by_index(item.index)
            .map_err(|_| refused(&shown(&item.path), "is damaged"))?;
        unpacker.file(item, &mut entry)?;
    }
    Ok(())
}

fn shown(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Writes checked items into a target folder, for Zip and 7z archives alike.
///
/// No path inside the target is ever resolved. Each folder is opened by its one name
/// inside the handle of the folder above it, without following a link, and each file is
/// created by its one name inside its folder's handle. So a folder swapped for a link at
/// any moment is refused, never written through, and the folders being written into
/// cannot be renamed while their handles are held.
pub(crate) struct Unpacker<'a> {
    target: &'a Path,
    cancel: &'a AtomicBool,
    progress: &'a mut dyn FnMut(u64),
    /// The target folder, once opened.
    root: Option<at::Folder>,
    /// The folders, from the target down, that the last item went into.
    open: Vec<(String, at::Folder)>,
    buffer: Vec<u8>,
    /// Bytes written so far.
    done: u64,
}

impl<'a> Unpacker<'a> {
    pub(crate) fn new(
        target: &'a Path,
        cancel: &'a AtomicBool,
        progress: &'a mut dyn FnMut(u64),
    ) -> Self {
        Self {
            target,
            cancel,
            progress,
            root: None,
            open: Vec::new(),
            buffer: vec![0; CHUNK],
            done: 0,
        }
    }

    /// Makes a folder item, and the folders it is in.
    pub(crate) fn folder(&mut self, item: &Item) -> Result<(), Stopped> {
        check_cancel(self.cancel)?;
        self.enter(&item.path)?;
        Ok(())
    }

    /// Writes a file item as a new file from `data`, which must hold exactly its declared
    /// size, and makes the folders it is in.
    pub(crate) fn file(&mut self, item: &Item, data: &mut dyn Read) -> Result<(), Stopped> {
        check_cancel(self.cancel)?;
        let shown = shown(&item.path);
        let name = item
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        let name = name.ok_or_else(|| refused(&shown, "has no name"))?;
        let folder = self.enter(item.path.parent().unwrap_or(Path::new("")))?;
        let damaged = || refused(&shown, "is damaged");
        let not_written = |error: io::Error| failed(format!("Could not write {shown:?}: {error}"));
        let mut out = folder.new_file(&name).map_err(not_written)?;
        let mut written = 0u64;
        loop {
            check_cancel(self.cancel)?;
            let read = match data.read(&mut self.buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(damaged()),
            };
            written += read as u64;
            if written > item.size {
                return Err(damaged());
            }
            out.write_all(&self.buffer[..read]).map_err(not_written)?;
            self.done += read as u64;
            (self.progress)(self.done);
        }
        if written != item.size {
            return Err(damaged());
        }
        Ok(())
    }

    /// Opens, making them where missing, `relative`'s folders inside the target, each a
    /// plain folder opened inside the one above it, and returns the innermost.
    fn enter(&mut self, relative: &Path) -> Result<&at::Folder, Stopped> {
        if self.root.is_none() {
            let root = at::Folder::root(self.target).map_err(|error| {
                failed(format!("Could not open the folder to unpack into: {error}"))
            })?;
            self.root = Some(root.ok_or_else(|| {
                failed("The folder to unpack into is not a plain folder, so nothing was unpacked.")
            })?);
        }
        let parts: Vec<String> = relative
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect();
        let kept = self
            .open
            .iter()
            .zip(&parts)
            .take_while(|((open, _), part)| open == *part)
            .count();
        self.open.truncate(kept);
        for depth in kept..parts.len() {
            let parent = match self.open.last() {
                Some((_, folder)) => folder,
                None => self.root.as_ref().expect("opened above"),
            };
            let shown = parts[..=depth].join("/");
            let folder = parent
                .folder(&parts[depth])
                .map_err(|error| failed(format!("Could not make the folder {shown:?}: {error}")))?;
            let folder = folder.ok_or_else(|| {
                failed(format!(
                    "{shown:?} is not a plain folder, so nothing was unpacked into it."
                ))
            })?;
            self.open.push((parts[depth].clone(), folder));
        }
        Ok(match self.open.last() {
            Some((_, folder)) => folder,
            None => self.root.as_ref().expect("opened above"),
        })
    }
}

/// Folders opened, and files created, by one name inside a folder handle.
#[cfg(windows)]
mod at {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::Path;
    use std::ptr::{null, null_mut};
    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_CREATE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN_IF,
        FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, NtCreateFile,
    };
    use windows_sys::Win32::Foundation::{
        ERROR_DIRECTORY, OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, UNICODE_STRING,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
        FileAttributeTagInfo, GetFileInformationByHandleEx, SYNCHRONIZE,
    };
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

    const FOLDER_ACCESS: u32 =
        FILE_TRAVERSE | FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    /// Others may read and write inside a held folder, but not rename or delete it.
    const FOLDER_SHARE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;

    /// An open, plain folder.
    pub(super) struct Folder(File);

    impl Folder {
        /// Opens the folder at `path` itself, or `None` if it is not a plain folder.
        pub(super) fn root(path: &Path) -> io::Result<Option<Folder>> {
            let file = OpenOptions::new()
                .access_mode(FOLDER_ACCESS)
                .share_mode(FOLDER_SHARE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)?;
            Ok(plain_folder(&file)?.then_some(Folder(file)))
        }

        /// Opens the folder `name` inside this one, making it if missing, or `None` if
        /// `name` is there but is a file, a link or another reparse point.
        pub(super) fn folder(&self, name: &str) -> io::Result<Option<Folder>> {
            let options =
                FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT;
            match open(
                &self.0,
                name,
                FOLDER_ACCESS,
                FOLDER_SHARE,
                FILE_OPEN_IF,
                options,
            ) {
                Ok(file) => Ok(plain_folder(&file)?.then_some(Folder(file))),
                Err(error) if error.raw_os_error() == Some(ERROR_DIRECTORY as i32) => Ok(None),
                Err(error) => Err(error),
            }
        }

        /// Creates the file `name` inside this folder. Anything already there, in any
        /// case, gives `AlreadyExists`: nothing is replaced or followed.
        pub(super) fn new_file(&self, name: &str) -> io::Result<File> {
            let options =
                FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT;
            open(
                &self.0,
                name,
                FILE_GENERIC_WRITE,
                FILE_SHARE_READ,
                FILE_CREATE,
                options,
            )
        }
    }

    /// Whether `file` is a folder that is not a link or other reparse point.
    fn plain_folder(file: &File) -> io::Result<bool> {
        /// Mirrors `FILE_ATTRIBUTE_TAG_INFO`.
        #[repr(C)]
        #[derive(Default)]
        struct Tag {
            attributes: u32,
            reparse_tag: u32,
        }
        let mut tag = Tag::default();
        // SAFETY: `tag` is a live, writable buffer of exactly its size, and the handle stays
        // open for the call.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileAttributeTagInfo,
                (&raw mut tag).cast(),
                size_of::<Tag>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(plain(tag.attributes, tag.reparse_tag))
    }

    /// Whether a folder with `attributes` and `reparse_tag` is a plain folder: not a link
    /// or a junction. Reparse points that do not stand for another name, such as OneDrive's
    /// folders, hold their own contents and are plain, as zip creation treats them.
    pub(super) fn plain(attributes: u32, reparse_tag: u32) -> bool {
        /// `IsReparseTagNameSurrogate`: the tag redirects to another name.
        const NAME_SURROGATE: u32 = 0x2000_0000;
        attributes & FILE_ATTRIBUTE_DIRECTORY != 0
            && (attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 || reparse_tag & NAME_SURROGATE == 0)
    }

    /// Opens `name`, one name component, inside the folder behind `root` with NtCreateFile
    /// and `RootDirectory`, so no path is parsed above it.
    fn open(
        root: &File,
        name: &str,
        access: u32,
        share: u32,
        disposition: u32,
        options: u32,
    ) -> io::Result<File> {
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let wide: Vec<u16> = name.encode_utf16().collect();
        let bytes = u16::try_from(wide.len() * 2)
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let object_name = UNICODE_STRING {
            Length: bytes,
            MaximumLength: bytes,
            Buffer: wide.as_ptr().cast_mut(),
        };
        let attributes = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: root.as_raw_handle(),
            ObjectName: &object_name,
            Attributes: OBJ_CASE_INSENSITIVE,
            SecurityDescriptor: null(),
            SecurityQualityOfService: null(),
        };
        let mut handle = null_mut();
        // SAFETY: an all-zero IO_STATUS_BLOCK is valid.
        let mut status_block: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
        // SAFETY: `attributes` points to `object_name`, which points to `wide`; all three
        // and `root` outlive the call. FILE_SYNCHRONOUS_IO_NONALERT makes the call complete
        // before it returns, so `status_block` is not written later.
        let status = unsafe {
            NtCreateFile(
                &mut handle,
                access,
                &attributes,
                &mut status_block,
                null(),
                FILE_ATTRIBUTE_NORMAL,
                share,
                disposition,
                options,
                null(),
                0,
            )
        };
        if status < 0 {
            // SAFETY: RtlNtStatusToDosError only maps the value.
            let code = unsafe { RtlNtStatusToDosError(status) };
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        // SAFETY: NtCreateFile succeeded, so `handle` is a new handle that nothing else owns.
        Ok(unsafe { File::from_raw_handle(handle) })
    }
}

/// Folders opened, and files created, by one name inside a folder, by path.
#[cfg(not(windows))]
mod at {
    use std::fs::{self, File, OpenOptions};
    use std::io;
    use std::path::{Path, PathBuf};

    pub(super) struct Folder(PathBuf);

    impl Folder {
        pub(super) fn root(path: &Path) -> io::Result<Option<Folder>> {
            let meta = fs::symlink_metadata(path)?;
            Ok(meta.is_dir().then(|| Folder(path.to_path_buf())))
        }

        pub(super) fn folder(&self, name: &str) -> io::Result<Option<Folder>> {
            let path = self.0.join(name);
            match fs::create_dir(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            let meta = fs::symlink_metadata(&path)?;
            Ok(meta.is_dir().then_some(Folder(path)))
        }

        pub(super) fn new_file(&self, name: &str) -> io::Result<File> {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(self.0.join(name))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Cursor;
    use zip::write::SimpleFileOptions;

    fn folder(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("convertit-unzip-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// One hand-made entry, for archives no zip tool would write.
    struct Raw<'a> {
        name: &'a [u8],
        data: &'a [u8],
        flags: u16,
        method: u16,
        /// The size the archive declares it unpacks to; `None` for the data's length.
        size: Option<u32>,
        /// High byte of "version made by": 0 for DOS, 3 for Unix.
        system: u8,
        external: u32,
        /// Point at the first entry's bytes instead of writing its own.
        shared: bool,
    }

    fn raw<'a>(name: &'a [u8], data: &'a [u8]) -> Raw<'a> {
        Raw {
            name,
            data,
            flags: 0,
            method: 0,
            size: None,
            system: 0,
            external: 0,
            shared: false,
        }
    }

    /// Builds a zip byte for byte from `entries`.
    fn raw_zip(entries: &[Raw]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for entry in entries {
            let mut crc = flate2::Crc::new();
            crc.update(entry.data);
            let compressed = entry.data.len() as u32;
            let size = entry.size.unwrap_or(compressed);
            let mut fields = Vec::new();
            for value in [entry.flags, entry.method, 0, 0x21] {
                fields.extend(value.to_le_bytes());
            }
            for value in [crc.sum(), compressed, size] {
                fields.extend(value.to_le_bytes());
            }
            fields.extend((entry.name.len() as u16).to_le_bytes());
            fields.extend(0u16.to_le_bytes());
            let offset = if entry.shared { 0 } else { out.len() as u32 };
            if !entry.shared {
                out.extend(0x0403_4b50u32.to_le_bytes());
                out.extend(20u16.to_le_bytes());
                out.extend(&fields);
                out.extend(entry.name);
                out.extend(entry.data);
            }
            central.extend(0x0201_4b50u32.to_le_bytes());
            central.extend((u16::from(entry.system) << 8 | 20).to_le_bytes());
            central.extend(20u16.to_le_bytes());
            central.extend(&fields);
            central.extend([0u8; 6]);
            central.extend(entry.external.to_le_bytes());
            central.extend(offset.to_le_bytes());
            central.extend(entry.name);
        }
        let start = out.len() as u32;
        let count = entries.len() as u16;
        out.extend(&central);
        out.extend(0x0605_4b50u32.to_le_bytes());
        out.extend([0u8; 4]);
        out.extend(count.to_le_bytes());
        out.extend(count.to_le_bytes());
        out.extend((central.len() as u32).to_le_bytes());
        out.extend(start.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out
    }

    fn listed(bytes: &[u8]) -> Result<Listing, Stopped> {
        list(
            &mut open(Cursor::new(bytes)).unwrap(),
            &AtomicBool::new(false),
        )
    }

    fn refusal(bytes: &[u8]) -> String {
        match listed(bytes) {
            Err(Stopped::Failed(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    fn unpack(bytes: &[u8], target: &Path) -> Result<Listing, Stopped> {
        let mut archive = open(Cursor::new(bytes)).unwrap();
        let listing = list(&mut archive, &AtomicBool::new(false))?;
        extract(
            &mut archive,
            &listing,
            target,
            &AtomicBool::new(false),
            &mut |_| {},
        )?;
        Ok(listing)
    }

    /// Every file and folder under `dir`, relative, with each file's contents.
    fn tree(dir: &Path) -> Vec<(String, Option<Vec<u8>>)> {
        let mut found = Vec::new();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(next) = pending.pop() {
            for child in fs::read_dir(&next).unwrap() {
                let path = child.unwrap().path();
                let name = path
                    .strip_prefix(dir)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                if path.is_dir() {
                    pending.push(path);
                    found.push((name, None));
                } else {
                    found.push((name, Some(fs::read(&path).unwrap())));
                }
            }
        }
        found.sort();
        found
    }

    #[test]
    fn unpacks_files_folders_and_non_latin_names() {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        writer.add_directory("empty/", deflated).unwrap();
        writer.start_file("папка/файл.txt", deflated).unwrap();
        writer.write_all(&b"text ".repeat(5000)).unwrap();
        writer
            .start_file("a/b/c.bin", SimpleFileOptions::default())
            .unwrap();
        writer.write_all(&[0, 1, 2, 255]).unwrap();
        let bytes = writer.finish().unwrap().into_inner();

        let target = folder("round-trip");
        let listing = unpack(&bytes, &target).unwrap();
        assert_eq!(listing.total, 25_004);
        assert_eq!(
            tree(&target),
            vec![
                ("a".to_owned(), None),
                ("a/b".to_owned(), None),
                ("a/b/c.bin".to_owned(), Some(vec![0, 1, 2, 255])),
                ("empty".to_owned(), None),
                ("папка".to_owned(), None),
                ("папка/файл.txt".to_owned(), Some(b"text ".repeat(5000))),
            ]
        );
        fs::remove_dir_all(&target).unwrap();
    }

    #[test]
    fn refuses_names_that_leave_the_folder() {
        let outside = "points outside the folder";
        let absolute = "is an absolute path";
        let drive = "names a drive or a stream";
        for (name, why) in [
            (&b"../evil.txt"[..], outside),
            (b"a/../../evil.txt", outside),
            (b"..\\evil.txt", outside),
            (b"a\\..\\..\\evil.txt", outside),
            (b"a/..", outside),
            (b"/evil.txt", absolute),
            (b"\\evil.txt", absolute),
            (b"\\\\server\\share\\evil.txt", absolute),
            (b"C:/evil.txt", drive),
            (b"C:evil.txt", drive),
            (b"good.txt:hidden", drive),
            (b"a//b.txt", "has an empty folder name"),
            (b"./", "has no name"),
            (b"a/.", "has no name"),
        ] {
            let message = refusal(&raw_zip(&[raw(b"fine.txt", b"x"), raw(name, b"x")]));
            assert!(
                message.contains(why) && message.ends_with("so this archive was not unpacked."),
                "{message}"
            );
        }
    }

    #[test]
    fn refuses_names_windows_cannot_hold() {
        let long = "x".repeat(256);
        for name in [
            "CON",
            "con.txt",
            "a/Nul.tar.gz",
            "aux .txt",
            "COM1",
            "lpt9.log",
            "COM¹",
            "lpt³.txt",
            "conin$",
            "CONOUT$.x",
            "COM0",
            "trailing.",
            "trailing ",
            "a/q?.txt",
            "star*",
            "pipe|",
            "quote\"",
            "<tag>",
            "bell\u{7}",
            &long,
        ] {
            let message = refusal(&raw_zip(&[raw(name.as_bytes(), b"x")]));
            assert!(
                message.ends_with("so this archive was not unpacked."),
                "{name}: {message}"
            );
        }
        // Names that only start like device names are fine.
        let target = folder("near-devices");
        let fine = raw_zip(&[
            raw(b"CONSOLE.txt", b"1"),
            raw(b"com10", b"2"),
            raw(b"nul_x", b"3"),
            raw(b"LPT", b"4"),
            raw(b"./dot/x.txt", b"5"),
        ]);
        unpack(&fine, &target).unwrap();
        assert_eq!(tree(&target).len(), 6);
        fs::remove_dir_all(&target).unwrap();
    }

    #[test]
    fn refuses_names_that_differ_only_by_case() {
        for pair in [
            [&b"Read.txt"[..], b"READ.TXT"],
            [b"a", b"A/b.txt"],
            [b"Folder/x", b"folder"],
            [b"\xc3\x89t\xc3\xa9.txt", b"\xc3\xa9T\xc3\x89.TXT"],
            [b"a/b.txt", b"a\\b.txt"],
        ] {
            let message = refusal(&raw_zip(&[raw(pair[0], b"1"), raw(pair[1], b"2")]));
            assert!(
                message.contains("would unpack to the same place"),
                "{message}"
            );
        }
        assert!(
            refusal(&raw_zip(&[raw(b"same", b"1"), raw(b"same", b"2")]))
                .contains("two items of the same name")
        );
        // Folders of one name are one folder.
        let target = folder("case-folders");
        unpack(
            &raw_zip(&[raw(b"Dir/x", b"1"), raw(b"dir/y", b"2"), raw(b"DIR/", b"")]),
            &target,
        )
        .unwrap();
        assert_eq!(
            tree(&target),
            vec![
                ("Dir".to_owned(), None),
                ("Dir/x".to_owned(), Some(b"1".to_vec())),
                ("Dir/y".to_owned(), Some(b"2".to_vec())),
            ]
        );
        fs::remove_dir_all(&target).unwrap();
    }

    #[test]
    fn leaves_links_out_and_never_creates_them() {
        let link = Raw {
            system: 3,
            external: 0o120_777 << 16,
            ..raw(b"link", b"../../outside")
        };
        let inside = raw(b"link/inside.txt", b"real");
        let target = folder("links");
        let listing = unpack(&raw_zip(&[link, inside]), &target).unwrap();
        assert_eq!(listing.links, 1);
        let meta = fs::symlink_metadata(target.join("link")).unwrap();
        assert!(meta.is_dir() && !meta.file_type().is_symlink());
        assert_eq!(fs::read(target.join("link/inside.txt")).unwrap(), b"real");
        fs::remove_dir_all(&target).unwrap();
    }

    #[test]
    fn says_a_password_is_needed() {
        let locked = Raw {
            flags: 1,
            ..raw(b"secret.txt", b"xxxxxxxxxxxxxxxx")
        };
        assert_eq!(
            refusal(&raw_zip(&[raw(b"open.txt", b"x"), locked])),
            PASSWORD
        );
    }

    #[test]
    fn refuses_zip_bombs_and_damage() {
        let bomb = Raw {
            method: 8,
            size: Some(1_000_000_000),
            ..raw(b"bomb.bin", b"\x03\x00")
        };
        assert!(refusal(&raw_zip(&[bomb])).contains("far more than it can hold"));
        let shared = Raw {
            shared: true,
            ..raw(b"again.bin", b"same bytes")
        };
        assert!(
            refusal(&raw_zip(&[raw(b"first.bin", b"same bytes"), shared]))
                .contains("share their contents")
        );
        let lying = Raw {
            size: Some(5),
            ..raw(b"stored.bin", b"ab")
        };
        assert!(refusal(&raw_zip(&[lying])).contains("is damaged"));
        let odd = Raw {
            method: 14,
            ..raw(b"lzma.bin", b"ab")
        };
        assert!(refusal(&raw_zip(&[odd])).contains("compression method"));
        let not_utf8 = Raw {
            flags: UTF8_FLAG,
            ..raw(b"bad\xff.txt", b"x")
        };
        assert!(refusal(&raw_zip(&[not_utf8])).contains("not valid text"));
        assert!(
            matches!(open(Cursor::new(b"not a zip at all".to_vec())), Err(Stopped::Failed(m)) if m == DAMAGED)
        );

        // A changed byte fails the CRC check while unpacking.
        let mut bytes = raw_zip(&[raw(b"data.bin", b"0123456789")]);
        let at = bytes.windows(10).position(|w| w == b"0123456789").unwrap();
        bytes[at] = b'X';
        let target = folder("crc");
        assert!(
            matches!(unpack(&bytes, &target), Err(Stopped::Failed(m)) if m.contains("is damaged"))
        );
        fs::remove_dir_all(&target).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn decodes_legacy_names_with_the_code_page() {
        // "Привет.txt" in code page 866 and "日本.txt" in 932, without the UTF-8 flag.
        let russian = b"\x8f\xe0\xa8\xa2\xa5\xe2.txt";
        let japanese = b"\x93\xfa\x96\x7b.txt";
        assert_eq!(decode(russian, false, 866).as_deref(), Some("Привет.txt"));
        assert_eq!(decode(japanese, false, 932).as_deref(), Some("日本.txt"));
        assert_eq!(
            decode("ok é".as_bytes(), true, 866).as_deref(),
            Some("ok é")
        );
        assert_eq!(
            decode("unflagged é".as_bytes(), false, 866).as_deref(),
            Some("unflagged é")
        );
        assert_eq!(decode(b"\x93\xfa", true, 932), None);

        let bytes = raw_zip(&[raw(russian, b"1")]);
        let listing = list_in(
            &mut open(Cursor::new(&bytes[..])).unwrap(),
            &AtomicBool::new(false),
            866,
        )
        .unwrap();
        assert_eq!(listing.items[0].path, PathBuf::from("Привет.txt"));
    }

    /// "表" in code page 932 is 0x95 0x5C, whose last byte is `\` alone: it is still a file,
    /// and unpacks as one with its contents.
    #[cfg(windows)]
    #[test]
    fn a_legacy_name_ending_in_a_backslash_byte_is_still_a_file() {
        let bytes = raw_zip(&[raw(b"\x95\x5c", b"hello")]);
        let mut archive = open(Cursor::new(&bytes[..])).unwrap();
        let listing = list_in(&mut archive, &AtomicBool::new(false), 932).unwrap();
        assert_eq!(listing.items[0].path, PathBuf::from("表"));
        assert!(!listing.items[0].folder);
        assert_eq!((listing.items[0].size, listing.total), (5, 5));
        let target = folder("trail-byte");
        extract(
            &mut archive,
            &listing,
            &target,
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(fs::read(target.join("表")).unwrap(), b"hello");
        fs::remove_dir_all(&target).unwrap();

        // A folder entry still is one: by its separator, or by a Unix folder mode alone.
        let mut unix_folder = raw(b"plain", b"");
        unix_folder.system = 3;
        unix_folder.external = 0o040_755 << 16;
        let bytes = raw_zip(&[raw(b"\x95\x5c/", b""), unix_folder]);
        let listing = list_in(
            &mut open(Cursor::new(&bytes[..])).unwrap(),
            &AtomicBool::new(false),
            932,
        )
        .unwrap();
        assert!(
            listing.items.iter().all(|item| item.folder),
            "{:?}",
            listing.items
        );
    }

    /// Links and junctions are not plain folders; folders that hold their own contents
    /// behind a reparse point, such as OneDrive's, are.
    #[cfg(windows)]
    #[test]
    fn only_links_and_junctions_are_not_plain_folders() {
        const FOLDER: u32 = 0x10;
        const REPARSE: u32 = 0x400;
        assert!(at::plain(FOLDER, 0));
        assert!(at::plain(FOLDER | REPARSE, 0x9000_001A), "OneDrive folder");
        assert!(!at::plain(FOLDER | REPARSE, 0xA000_0003), "junction");
        assert!(!at::plain(FOLDER | REPARSE, 0xA000_000C), "symbolic link");
        assert!(!at::plain(0x20, 0), "a file");
    }

    #[test]
    fn never_replaces_what_is_there_and_stops_on_cancel() {
        let bytes = raw_zip(&[raw(b"a/x.txt", b"new")]);
        let target = folder("existing");
        fs::create_dir(target.join("a")).unwrap();
        fs::write(target.join("a/x.txt"), b"old").unwrap();
        assert!(
            matches!(unpack(&bytes, &target), Err(Stopped::Failed(m)) if m.starts_with("Could not write"))
        );
        assert_eq!(fs::read(target.join("a/x.txt")).unwrap(), b"old");
        fs::remove_dir_all(&target).unwrap();

        let mut archive = open(Cursor::new(&bytes[..])).unwrap();
        assert_eq!(
            list(&mut archive, &AtomicBool::new(true)).unwrap_err(),
            Stopped::Cancelled
        );
        let listing = list(&mut archive, &AtomicBool::new(false)).unwrap();
        let target = folder("cancel");
        let result = extract(
            &mut archive,
            &listing,
            &target,
            &AtomicBool::new(true),
            &mut |_| {},
        );
        assert_eq!(result.unwrap_err(), Stopped::Cancelled);
        assert!(tree(&target).is_empty());
        fs::remove_dir_all(&target).unwrap();
    }

    /// Folders are opened inside the one above them, never by path: a folder swapped for a
    /// junction between two items is refused, and one being written into cannot be moved.
    #[cfg(windows)]
    #[test]
    fn a_folder_swapped_for_a_junction_is_never_written_through() {
        let dir = folder("swap");
        let target = dir.join("target");
        let outside = dir.join("outside");
        fs::create_dir(&target).unwrap();
        fs::create_dir(&outside).unwrap();
        let item = |index, path: &str, folder, size| Item {
            index,
            path: PathBuf::from(path),
            folder,
            size,
        };
        let cancel = AtomicBool::new(false);
        let (moved_while_held, result) = {
            let mut progress = |done: u64| {
                // While b/two.txt is written, `a` is no longer held, so it can be swapped.
                if done == 2 {
                    fs::rename(target.join("a"), dir.join("a-before")).unwrap();
                    let made = std::process::Command::new("cmd")
                        .args(["/C", "mklink", "/J"])
                        .arg(target.join("a"))
                        .arg(&outside)
                        .output()
                        .unwrap();
                    assert!(made.status.success(), "{made:?}");
                }
            };
            let mut unpacker = Unpacker::new(&target, &cancel, &mut progress);
            unpacker.folder(&item(0, "a", true, 0)).unwrap();
            // `a` is held open now, with nothing open inside it.
            let moved_while_held = fs::rename(target.join("a"), dir.join("a-held"));
            unpacker
                .file(&item(1, "b/two.txt", false, 2), &mut &b"22"[..])
                .unwrap();
            let result = unpacker.file(&item(2, "a/escaped.txt", false, 3), &mut &b"333"[..]);
            (moved_while_held, result)
        };
        assert!(
            moved_while_held.is_err(),
            "a folder being written into was moved"
        );
        assert_eq!(
            result,
            Err(failed(
                "\"a\" is not a plain folder, so nothing was unpacked into it."
            ))
        );
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
        assert_eq!(fs::read_dir(dir.join("a-before")).unwrap().count(), 0);
        fs::remove_dir(target.join("a")).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }
}
