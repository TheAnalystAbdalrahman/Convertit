//! Packs chosen files and folders into a Zip archive (#135).
//!
//! [`plan`] lists what goes in before anything is written: each chosen file under its own
//! name, and each chosen folder under its name with everything inside it, empty folders
//! included. Symbolic links and junctions are left out and counted, never followed, so
//! the archive holds only what is really inside the chosen folders. A OneDrive file that
//! is only online is refused rather than downloaded. [`write`] then packs the
//! plan with Deflate. Names are stored as UTF-8 with the zip's UTF-8 flag. A file of nearly
//! 4 GB or more is stored as Zip64. Each entry's modification time is kept, in local time as
//! zip tools expect.
//!
//! Every name must be one Windows can hold as written (no device names such as `CON`, no
//! trailing dot or space), and no two names may be ones Windows treats as the same, so the
//! zip unpacks on Windows to exactly what it lists (see [`crate::archive_name`]).
//!
//! Files are only read. A file opened for packing is checked to be the plain file that was
//! planned, at the place it was planned with every link resolved, so neither the file nor a
//! folder above it swapped for a link since is followed; each folder is checked the same
//! way before and after it is listed. A file whose length changed is reported instead of
//! being packed half-written.

// The zip job that uses this comes in the next step of #135.
#![allow(dead_code)]

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, File, Metadata};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipWriter};

/// The most entries one archive may hold, so a huge folder tree is refused while it is
/// listed rather than after it has filled the memory.
const MAX_ENTRIES: usize = 1_000_000;
/// How deep folders may nest inside a chosen folder.
const MAX_DEPTH: usize = 128;
/// Files at least this large are stored as Zip64. Deflate can make incompressible data a
/// little larger, so this stays well below 4 GiB.
const ZIP64_FROM: u64 = 0xF000_0000;
const CHUNK: usize = 1024 * 1024;

/// One thing to put in the archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub source: PathBuf,
    /// Its name in the archive, with `/` between folders. A folder's ends in `/`.
    pub name: String,
    /// The planned length of a file, or `None` for a folder.
    pub len: Option<u64>,
    modified: Option<SystemTime>,
    /// Where it really was when planned, every link in the path resolved. A file is read
    /// only if the handle opened on it is still there.
    place: PathBuf,
}

/// What an archive will hold.
#[derive(Debug, Default)]
pub struct Plan {
    pub entries: Vec<Entry>,
    /// The bytes of all the files together.
    pub total: u64,
    /// Links, junctions and anything else that is neither a file nor a folder, left out.
    pub left_out: usize,
}

/// Why planning or packing stopped.
#[derive(Debug, PartialEq, Eq)]
pub enum Stopped {
    Cancelled,
    Failed(String),
}

/// Lists what packing `sources` puts in an archive, or says why it cannot be packed.
/// Setting `cancel` stops the listing at the next item.
pub fn plan(sources: &[PathBuf], cancel: &AtomicBool) -> Result<Plan, Stopped> {
    let mut walk = Walk {
        plan: Plan::default(),
        names: HashSet::new(),
        cancel,
    };
    for source in sources {
        let name = simple_name(source)?;
        // A chosen link is left out before its target is looked for: it may have none.
        if fs::symlink_metadata(source).is_ok_and(|metadata| is_link(&metadata)) {
            walk.plan.left_out += 1;
            continue;
        }
        let place = fs::canonicalize(source)
            .map_err(|error| Stopped::Failed(format!("\"{name}\" could not be read: {error}.")))?;
        walk.add(source, name, place, 0)?;
    }
    if walk.plan.entries.is_empty() {
        return Err(Stopped::Failed(
            "There is nothing to zip: links and shortcuts to folders are left out.".into(),
        ));
    }
    Ok(walk.plan)
}

/// The name a chosen item, or an item inside a chosen folder, has in the archive.
fn simple_name(path: &Path) -> Result<String, Stopped> {
    let name = path.file_name().ok_or_else(|| {
        Stopped::Failed("A chosen item has no name, such as a whole drive.".into())
    })?;
    let name = name.to_str().ok_or_else(|| {
        Stopped::Failed(format!(
            "\"{}\" has a name that cannot be stored in a zip.",
            name.to_string_lossy()
        ))
    })?;
    crate::archive_name::check_part(name).map_err(|why| {
        Stopped::Failed(format!(
            "\"{name}\" {why}, so a zip holding it would not unpack on Windows. Rename it, \
             then zip again."
        ))
    })?;
    Ok(name.to_owned())
}

fn too_many() -> Stopped {
    Stopped::Failed(format!(
        "There are more than {MAX_ENTRIES} files and folders to zip. Choose fewer."
    ))
}

/// A plan being listed.
struct Walk<'a> {
    plan: Plan,
    /// The names taken so far, as Windows compares them.
    names: HashSet<String>,
    cancel: &'a AtomicBool,
}

impl Walk<'_> {
    fn add(
        &mut self,
        path: &Path,
        name: String,
        place: PathBuf,
        depth: usize,
    ) -> Result<(), Stopped> {
        if self.cancel.load(Ordering::SeqCst) {
            return Err(Stopped::Cancelled);
        }
        let shown = name.rsplit('/').next().unwrap_or(&name).to_owned();
        let unreadable =
            |error: io::Error| Stopped::Failed(format!("\"{shown}\" could not be read: {error}."));
        let metadata = fs::symlink_metadata(path).map_err(unreadable)?;
        if is_link(&metadata) || !(metadata.is_file() || metadata.is_dir()) {
            self.plan.left_out += 1;
            return Ok(());
        }
        if self.plan.entries.len() >= MAX_ENTRIES {
            return Err(too_many());
        }
        let name = if metadata.is_dir() {
            format!("{name}/")
        } else {
            name
        };
        // Windows treats names that differ only by case as the same, so an archive holding
        // both could not be unpacked there; nor could one holding a file and a folder of
        // the same name.
        if !self
            .names
            .insert(crate::archive_name::fold(name.trim_end_matches('/')))
        {
            return Err(Stopped::Failed(format!(
                "Two chosen items would both be stored as \"{}\". Choose only one of them.",
                name.trim_end_matches('/')
            )));
        }
        let modified = metadata.modified().ok();
        if metadata.is_file() {
            if online_only(&metadata) {
                return Err(only_online(&shown));
            }
            self.plan.total = self.plan.total.saturating_add(metadata.len());
            self.plan.entries.push(Entry {
                source: path.to_owned(),
                name,
                len: Some(metadata.len()),
                modified,
                place,
            });
            return Ok(());
        }
        if depth >= MAX_DEPTH {
            return Err(Stopped::Failed(format!(
                "\"{shown}\" has folders nested more than {MAX_DEPTH} deep."
            )));
        }
        self.plan.entries.push(Entry {
            source: path.to_owned(),
            name: name.clone(),
            len: None,
            modified,
            place: place.clone(),
        });
        // The folder is opened once, checked to be the plain folder planned, and listed
        // through that same handle. The handle is held while everything inside is added,
        // and it does not share deletion, so the folder cannot be renamed or swapped for a
        // link meanwhile: the names listed are its own.
        let Some(folder) = open_folder(path, &place).map_err(unreadable)? else {
            return Err(Stopped::Failed(format!(
                "\"{shown}\" moved, or a folder holding it was replaced by a link, while it was \
                 being listed. Try again."
            )));
        };
        let mut children = Vec::new();
        let mut stopped = None;
        list_folder(&folder, &mut |child| {
            if self.cancel.load(Ordering::SeqCst) {
                stopped = Some(Stopped::Cancelled);
                return false;
            }
            // A folder too full for the archive is refused before all its names are held.
            if self.plan.entries.len() + children.len() >= MAX_ENTRIES {
                stopped = Some(too_many());
                return false;
            }
            children.push(path.join(child));
            true
        })
        .map_err(unreadable)?;
        if let Some(stopped) = stopped {
            return Err(stopped);
        }
        children.sort();
        for child in children {
            let simple = simple_name(&child)?;
            let child_place = place.join(&simple);
            self.add(&child, format!("{name}{simple}"), child_place, depth + 1)?;
        }
        drop(folder);
        Ok(())
    }
}

/// A symbolic link or a junction. Other reparse points, such as OneDrive's files, hold
/// their own data and are packed like any file or folder.
fn is_link(metadata: &Metadata) -> bool {
    metadata.file_type().is_symlink()
}

/// A OneDrive file whose data is not on this computer: reading it would download it.
#[cfg(windows)]
fn online_only(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    crate::checksum::is_online_only(metadata.file_attributes())
}

#[cfg(not(windows))]
fn online_only(_metadata: &Metadata) -> bool {
    false
}

fn only_online(shown: &str) -> Stopped {
    Stopped::Failed(format!(
        "\"{shown}\" is only in OneDrive online. Make it available on this device, then zip again."
    ))
}

/// Opens a planned file without following a link that has taken its place.
fn open(entry: &Entry) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options.open(&entry.source)
}

/// Whether the open `file` is at `place`, every link resolved: so it was reached through no
/// link put in its path since it was planned. Both paths hold each name as the disk does, so
/// they are compared exactly: in a case-sensitive folder `Selected` and `selected` are two
/// folders.
#[cfg(windows)]
fn in_place(file: &File, place: &Path) -> io::Result<bool> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_NAME_NORMALIZED, GetFinalPathNameByHandleW, VOLUME_NAME_DOS,
    };
    let mut buffer = vec![0u16; 512];
    loop {
        // SAFETY: `buffer` is writable for `buffer.len()` units and the handle is open.
        let written = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
            )
        } as usize;
        if written == 0 {
            return Err(io::Error::last_os_error());
        }
        if written < buffer.len() {
            let place: Vec<u16> = place.as_os_str().encode_wide().collect();
            return Ok(buffer[..written] == *place);
        }
        // Too small: `written` is the size needed, including the terminating NUL.
        buffer.resize(written + 1, 0);
    }
}

#[cfg(not(windows))]
fn in_place(_file: &File, _place: &Path) -> io::Result<bool> {
    Ok(true)
}

/// Opens the folder at `path` itself for listing, if it is a plain folder, not a link, and
/// at `place`. The handle does not share deletion: while it is held, the folder can be
/// neither renamed nor replaced.
#[cfg(windows)]
fn open_folder(path: &Path, place: &Path) -> io::Result<Option<File>> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, SYNCHRONIZE,
    };
    let folder = fs::OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = folder.metadata()?;
    let plain = metadata.is_dir() && !is_link(&metadata) && in_place(&folder, place)?;
    Ok(plain.then_some(folder))
}

/// Calls `each` with the name of everything in the open `folder`, through the handle
/// itself, until `each` returns false.
#[cfg(windows)]
fn list_folder(folder: &File, each: &mut dyn FnMut(OsString) -> bool) -> io::Result<()> {
    use std::mem::offset_of;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::ERROR_NO_MORE_FILES;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FULL_DIR_INFO, FileFullDirectoryInfo, FileFullDirectoryRestartInfo,
        GetFileInformationByHandleEx,
    };
    let length_at = offset_of!(FILE_FULL_DIR_INFO, FileNameLength);
    let name_at = offset_of!(FILE_FULL_DIR_INFO, FileName);
    // 64 KiB as u64s, so each record the system writes at an 8-aligned offset is aligned.
    let mut buffer = vec![0u64; 8 * 1024];
    let size = buffer.len() * size_of::<u64>();
    let damaged = || io::Error::from(io::ErrorKind::InvalidData);
    let mut class = FileFullDirectoryRestartInfo;
    loop {
        // SAFETY: `buffer` is writable for `size` bytes and the handle stays open.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                folder.as_raw_handle(),
                class,
                buffer.as_mut_ptr().cast(),
                size as u32,
            )
        };
        if ok == 0 {
            let error = io::Error::last_os_error();
            return match error.raw_os_error() {
                Some(code) if code == ERROR_NO_MORE_FILES as i32 => Ok(()),
                _ => Err(error),
            };
        }
        class = FileFullDirectoryInfo;
        let base = buffer.as_ptr().cast::<u8>();
        let mut offset = 0;
        loop {
            if offset + name_at > size {
                return Err(damaged());
            }
            // SAFETY: `offset + name_at` is inside `buffer`, so both fields read are, and
            // the system writes them as whole u32s at 4-aligned places.
            let (next, length) = unsafe {
                let record = base.add(offset);
                (
                    record.cast::<u32>().read() as usize,
                    record.add(length_at).cast::<u32>().read() as usize,
                )
            };
            if offset + name_at + length > size {
                return Err(damaged());
            }
            // SAFETY: the name's `length` bytes, at a 2-aligned place, are inside `buffer`.
            let name = unsafe {
                std::slice::from_raw_parts(base.add(offset + name_at).cast::<u16>(), length / 2)
            };
            let dot = u16::from(b'.');
            if name != [dot] && name != [dot, dot] && !each(OsString::from_wide(name)) {
                return Ok(());
            }
            if next == 0 {
                break;
            }
            offset += next;
        }
    }
}

#[cfg(not(windows))]
fn open_folder(path: &Path, _place: &Path) -> io::Result<Option<PathBuf>> {
    let metadata = fs::symlink_metadata(path)?;
    Ok(metadata.is_dir().then(|| path.to_owned()))
}

#[cfg(not(windows))]
fn list_folder(folder: &Path, each: &mut dyn FnMut(OsString) -> bool) -> io::Result<()> {
    for child in fs::read_dir(folder)? {
        if !each(child?.file_name()) {
            break;
        }
    }
    Ok(())
}

/// Packs `plan` into `out` and returns it once the archive is complete. `progress` hears
/// the bytes of files packed so far. Setting `cancel` stops at the next chunk; `out` then
/// holds an unfinished archive that the caller removes.
pub fn write<W: Write + Seek>(
    plan: &Plan,
    out: W,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<W, Stopped> {
    let failed = |error: zip::result::ZipError| {
        Stopped::Failed(format!("The zip could not be written: {error}."))
    };
    let mut zip = ZipWriter::new(out);
    let mut done = 0u64;
    let mut buffer = vec![0; CHUNK];
    for entry in &plan.entries {
        if cancel.load(Ordering::SeqCst) {
            return Err(Stopped::Cancelled);
        }
        let options = SimpleFileOptions::default()
            .last_modified_time(entry.modified.and_then(dos_time).unwrap_or_default());
        let Some(len) = entry.len else {
            zip.add_directory(entry.name.as_str(), options)
                .map_err(failed)?;
            continue;
        };
        let shown = entry.name.rsplit('/').next().unwrap_or(&entry.name);
        let unreadable =
            |error: io::Error| Stopped::Failed(format!("\"{shown}\" could not be read: {error}."));
        let file = open(entry).map_err(unreadable)?;
        if !in_place(&file, &entry.place).map_err(unreadable)? {
            return Err(Stopped::Failed(format!(
                "\"{shown}\" moved, or a folder holding it was replaced by a link, before it was \
                 zipped. Try again."
            )));
        }
        let metadata = file.metadata().map_err(unreadable)?;
        if is_link(&metadata) || !metadata.is_file() {
            return Err(Stopped::Failed(format!(
                "\"{shown}\" was replaced by a link or a folder before it was zipped."
            )));
        }
        if online_only(&metadata) {
            return Err(only_online(shown));
        }
        let options = options
            .compression_method(CompressionMethod::Deflated)
            .large_file(len >= ZIP64_FROM);
        zip.start_file(entry.name.as_str(), options)
            .map_err(failed)?;
        // One byte more than planned is enough to tell that the file has grown.
        let mut reader = file.take(len + 1);
        let mut read = 0u64;
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err(Stopped::Cancelled);
            }
            let count = match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(unreadable(error)),
            };
            read += count as u64;
            if read > len {
                break;
            }
            zip.write_all(&buffer[..count])
                .map_err(|error| failed(error.into()))?;
            done += count as u64;
            progress(done);
        }
        if read != len {
            return Err(Stopped::Failed(format!(
                "\"{shown}\" changed while it was being zipped. Try again once it is no longer \
                 in use."
            )));
        }
    }
    zip.finish().map_err(failed)
}

/// A modification time as the local date and time zip entries store, or `None` outside
/// the years a zip can hold (1980 to 2107).
#[cfg(windows)]
fn dos_time(time: SystemTime) -> Option<DateTime> {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{
        FileTimeToSystemTime, SystemTimeToTzSpecificLocalTimeEx,
    };

    // FILETIME counts 100 ns intervals since 1601; Unix time starts 11,644,473,600 s later.
    const UNIX_FROM_1601: u64 = 11_644_473_600;
    let since_unix = time.duration_since(SystemTime::UNIX_EPOCH).ok()?;
    let ticks = since_unix
        .as_secs()
        .checked_add(UNIX_FROM_1601)?
        .checked_mul(10_000_000)?;
    let utc = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    // SAFETY: an all-zero SYSTEMTIME is valid.
    let mut universal: SYSTEMTIME = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    let mut local: SYSTEMTIME = unsafe { std::mem::zeroed() };
    // SAFETY: the pointers are to live FILETIME and SYSTEMTIME values. A null zone means
    // the current one, with its rules for that date, daylight saving included.
    let converted = unsafe {
        FileTimeToSystemTime(&utc, &mut universal) != 0
            && SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &universal, &mut local) != 0
    };
    if !converted {
        return None;
    }
    DateTime::from_date_and_time(
        local.wYear,
        u8::try_from(local.wMonth).ok()?,
        u8::try_from(local.wDay).ok()?,
        u8::try_from(local.wHour).ok()?,
        u8::try_from(local.wMinute).ok()?,
        u8::try_from(local.wSecond).ok()?,
    )
    .ok()
}

#[cfg(not(windows))]
fn dos_time(time: SystemTime) -> Option<DateTime> {
    civil(time.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs())
}

/// The date and time `seconds` after 1970-01-01 00:00, or `None` outside the years a zip
/// can hold.
#[cfg(any(not(windows), test))]
fn civil(seconds: u64) -> Option<DateTime> {
    let days = seconds / 86_400;
    let rest = seconds % 86_400;
    // Howard Hinnant's days-to-civil, for days since 1970.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    DateTime::from_date_and_time(
        u16::try_from(year).ok()?,
        month as u8,
        day as u8,
        (rest / 3600) as u8,
        (rest % 3600 / 60) as u8,
        (rest % 60) as u8,
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::io::Cursor;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("convertit-zip-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn listed(sources: &[PathBuf]) -> Result<Plan, Stopped> {
        plan(sources, &AtomicBool::new(false))
    }

    fn pack(sources: &[PathBuf]) -> (Plan, Vec<u8>) {
        let plan = listed(sources).unwrap();
        let bytes = write(
            &plan,
            Cursor::new(Vec::new()),
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .unwrap()
        .into_inner();
        (plan, bytes)
    }

    /// The archive's entries in order: each name, and a file's SHA-256 as read back.
    fn contents(bytes: &[u8]) -> Vec<(String, Option<Vec<u8>>)> {
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        (0..archive.len())
            .map(|i| {
                let mut file = archive.by_index(i).unwrap();
                let name = file.name().unwrap().into_owned();
                if file.is_dir() {
                    return (name, None);
                }
                assert_eq!(file.compression(), CompressionMethod::Deflated);
                let mut data = Vec::new();
                file.read_to_end(&mut data).unwrap();
                (name, Some(Sha256::digest(&data).to_vec()))
            })
            .collect()
    }

    #[test]
    fn files_and_folders_round_trip_with_identical_contents() {
        let dir = folder("round-trip");
        let photos = dir.join("Photos");
        fs::create_dir_all(photos.join("empty")).unwrap();
        fs::create_dir_all(photos.join("trip")).unwrap();
        let big: Vec<u8> = (0..3 * CHUNK as u32).map(|i| (i * 7 % 251) as u8).collect();
        fs::write(photos.join("trip").join("beach.raw"), &big).unwrap();
        fs::write(photos.join("notes.txt"), "hello").unwrap();
        fs::write(dir.join("report.pdf"), "").unwrap();

        let (plan, bytes) = pack(&[photos.clone(), dir.join("report.pdf")]);
        assert_eq!(plan.total, big.len() as u64 + 5);
        assert_eq!(plan.left_out, 0);
        let hash = |data: &[u8]| Some(Sha256::digest(data).to_vec());
        assert_eq!(
            contents(&bytes),
            vec![
                ("Photos/".into(), None),
                ("Photos/empty/".into(), None),
                ("Photos/notes.txt".into(), hash(b"hello")),
                ("Photos/trip/".into(), None),
                ("Photos/trip/beach.raw".into(), hash(&big)),
                ("report.pdf".into(), hash(b"")),
            ]
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn non_latin_names_are_stored_as_flagged_utf8() {
        let dir = folder("names");
        let name = "Фото 写真 ñ.txt";
        fs::write(dir.join(name), "x").unwrap();
        let (_, bytes) = pack(&[dir.join(name)]);
        // The local header's general purpose flags hold bit 11, the UTF-8 flag, and the
        // name follows the 30-byte header as it is.
        let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
        assert_ne!(flags & 1 << 11, 0);
        assert_eq!(&bytes[30..30 + name.len()], name.as_bytes());
        // No extra field: a small file is not stored as Zip64, which older tools cannot read.
        assert_eq!(u16::from_le_bytes([bytes[28], bytes[29]]), 0);
        assert_eq!(contents(&bytes)[0].0, name);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn modification_times_are_kept() {
        let dir = folder("times");
        let path = dir.join("old.txt");
        fs::write(&path, "x").unwrap();
        let when = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(when)
            .unwrap();
        let (_, bytes) = pack(&[path]);
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        let stored = archive.by_index(0).unwrap().last_modified().unwrap();
        assert_eq!(Some(stored), dos_time(when));
        // 2017-07-14 02:40 UTC, give or take the time zone.
        assert_eq!((stored.year(), stored.month()), (2017, 7));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn civil_dates_match_known_days() {
        let at = |seconds| {
            civil(seconds).map(|d: DateTime| {
                (
                    d.year(),
                    d.month(),
                    d.day(),
                    d.hour(),
                    d.minute(),
                    d.second(),
                )
            })
        };
        assert_eq!(at(315_532_800), Some((1980, 1, 1, 0, 0, 0)));
        assert_eq!(at(951_782_400 + 3_661), Some((2000, 2, 29, 1, 1, 0)));
        assert_eq!(at(1_500_000_000), Some((2017, 7, 14, 2, 40, 0)));
        assert_eq!(at(0), None, "1970 is before what a zip can hold");
    }

    #[cfg(windows)]
    #[test]
    fn links_are_left_out_and_never_followed() {
        let dir = folder("links");
        let outside = dir.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("secret.txt"), "secret").unwrap();
        let chosen = dir.join("chosen");
        fs::create_dir(&chosen).unwrap();
        fs::write(chosen.join("kept.txt"), "kept").unwrap();
        // A junction needs no special rights, unlike a symbolic link.
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(chosen.join("door"))
            .arg(&outside)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let made_link =
            std::os::windows::fs::symlink_file(outside.join("secret.txt"), chosen.join("link.txt"))
                .is_ok();

        let (plan, bytes) = pack(std::slice::from_ref(&chosen));
        assert_eq!(plan.left_out, 1 + usize::from(made_link));
        let names: Vec<String> = contents(&bytes).into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, ["chosen/", "chosen/kept.txt"]);
        assert_eq!(
            listed(&[chosen.join("door")]).unwrap_err(),
            Stopped::Failed(
                "There is nothing to zip: links and shortcuts to folders are left out.".into()
            )
        );
        fs::remove_dir(chosen.join("door")).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Writes a file of just over 4 GiB, so it is slow and needs that much free space: run
    /// with `cargo test --release -- --ignored over_4_gib`.
    #[test]
    #[ignore]
    fn a_file_over_4_gib_round_trips_as_zip64() {
        let dir = folder("zip64");
        let path = dir.join("huge.bin");
        let len = (1u64 << 32) + 3;
        let file = File::create(&path).unwrap();
        file.set_len(len).unwrap();
        drop(file);
        let out = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(dir.join("huge.zip"))
            .unwrap();
        let planned = listed(&[path]).unwrap();
        let out = write(&planned, out, &AtomicBool::new(false), &mut |_| {}).unwrap();
        let mut archive = zip::ZipArchive::new(out).unwrap();
        let mut entry = archive.by_index(0).unwrap();
        assert_eq!(entry.size(), len);
        let mut zeros = 0u64;
        let mut buffer = vec![0; CHUNK];
        loop {
            let count = entry.read(&mut buffer).unwrap();
            if count == 0 {
                break;
            }
            assert!(buffer[..count].iter().all(|&byte| byte == 0));
            zeros += count as u64;
        }
        assert_eq!(zeros, len);
        drop(entry);
        drop(archive);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_file_only_in_onedrive_online_is_refused_not_downloaded() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_OFFLINE, SetFileAttributesW,
        };
        let set = |path: &Path, attributes: u32| {
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
            // SAFETY: `wide` is NUL-terminated and outlives the call.
            assert_ne!(unsafe { SetFileAttributesW(wide.as_ptr(), attributes) }, 0);
        };
        let dir = folder("online");
        fs::create_dir(dir.join("docs")).unwrap();
        let path = dir.join("docs").join("cloud.txt");
        fs::write(&path, "in the cloud").unwrap();
        // How Windows marks a file whose data is elsewhere.
        set(&path, FILE_ATTRIBUTE_OFFLINE);
        let refused = Stopped::Failed(
            "\"cloud.txt\" is only in OneDrive online. Make it available on this device, then zip again."
                .into(),
        );
        assert_eq!(listed(&[dir.join("docs")]).unwrap_err(), refused);

        // Marked only after it was listed: refused when it is opened.
        set(&path, FILE_ATTRIBUTE_NORMAL);
        let planned = listed(&[dir.join("docs")]).unwrap();
        set(&path, FILE_ATTRIBUTE_OFFLINE);
        let result = write(
            &planned,
            Cursor::new(Vec::new()),
            &AtomicBool::new(false),
            &mut |_| {},
        );
        assert_eq!(result.unwrap_err(), refused);
        set(&path, FILE_ATTRIBUTE_NORMAL);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn names_that_would_clash_on_windows_are_refused() {
        let dir = folder("case");
        fs::create_dir_all(dir.join("a")).unwrap();
        fs::create_dir_all(dir.join("b")).unwrap();
        fs::write(dir.join("a").join("Report.txt"), "1").unwrap();
        fs::write(dir.join("b").join("report.TXT"), "2").unwrap();
        let error = listed(&[
            dir.join("a").join("Report.txt"),
            dir.join("b").join("report.TXT"),
        ])
        .unwrap_err();
        assert_eq!(
            error,
            Stopped::Failed(
                "Two chosen items would both be stored as \"report.TXT\". Choose only one of them."
                    .into()
            )
        );
        fs::create_dir(dir.join("b").join("Notes")).unwrap();
        fs::write(dir.join("a").join("notes"), "3").unwrap();
        let error =
            listed(&[dir.join("a").join("notes"), dir.join("b").join("Notes")]).unwrap_err();
        assert_eq!(
            error,
            Stopped::Failed(
                "Two chosen items would both be stored as \"Notes\". Choose only one of them."
                    .into()
            )
        );
        // Windows compares by its own upper case, so U+1F80 and U+1F88 are one name,
        // though Rust's upper case of each is two characters.
        fs::write(dir.join("a").join("\u{1F80}.txt"), "6").unwrap();
        fs::write(dir.join("b").join("\u{1F88}.txt"), "7").unwrap();
        let error = listed(&[
            dir.join("a").join("\u{1F80}.txt"),
            dir.join("b").join("\u{1F88}.txt"),
        ])
        .unwrap_err();
        assert!(
            matches!(&error, Stopped::Failed(message) if message.starts_with("Two chosen items")),
            "{error:?}"
        );
        // But final and medial sigma are two names on Windows, so both are kept.
        fs::write(dir.join("a").join("σ.txt"), "4").unwrap();
        fs::write(dir.join("b").join("ς.txt"), "5").unwrap();
        let both = listed(&[dir.join("a").join("σ.txt"), dir.join("b").join("ς.txt")]).unwrap();
        assert_eq!(both.entries.len(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn names_windows_cannot_unpack_are_refused() {
        let dir = folder("device-names");
        // Only a verbatim path can make these names.
        let verbatim = |name: &str| PathBuf::from(format!(r"\\?\{}", dir.join(name).display()));
        for name in ["CON.txt", "report.txt.", "trailing "] {
            fs::write(verbatim(name), "x").unwrap();
            let Err(Stopped::Failed(message)) = listed(&[verbatim(name)]) else {
                panic!("{name} was not refused");
            };
            assert!(message.contains("would not unpack on Windows"), "{message}");
            fs::remove_file(verbatim(name)).unwrap();
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_folder_swapped_for_a_junction_after_planning_is_never_read() {
        let dir = folder("swap");
        let chosen = dir.join("chosen");
        fs::create_dir_all(chosen.join("sub")).unwrap();
        fs::write(chosen.join("sub").join("file.txt"), "planned").unwrap();
        let outside = dir.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("file.txt"), "secret!").unwrap();
        let plan = listed(std::slice::from_ref(&chosen)).unwrap();

        // Same name and length, so only where it really is tells them apart.
        fs::rename(chosen.join("sub"), dir.join("sub-before")).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(chosen.join("sub"))
            .arg(&outside)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let result = write(
            &plan,
            Cursor::new(Vec::new()),
            &AtomicBool::new(false),
            &mut |_| {},
        );
        let Err(Stopped::Failed(message)) = result else {
            panic!("the swapped folder was read");
        };
        assert_eq!(
            message,
            "\"file.txt\" moved, or a folder holding it was replaced by a link, before it was zipped. Try again."
        );
        // A folder is checked the same way before and after it is listed.
        let planned = plan
            .entries
            .iter()
            .find(|entry| entry.name == "chosen/sub/")
            .unwrap();
        assert!(
            open_folder(&chosen.join("sub"), &planned.place)
                .unwrap()
                .is_none()
        );
        assert!(
            open_folder(&chosen, &plan.entries[0].place)
                .unwrap()
                .is_some()
        );
        fs::remove_dir(chosen.join("sub")).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    /// In a case-sensitive folder, `Selected` and `selected` are two folders, so a planned
    /// folder swapped for a junction to its namesake in the other is refused too.
    #[cfg(windows)]
    #[test]
    fn a_swap_to_a_folder_differing_only_in_case_is_never_read() {
        let dir = folder("case-swap");
        let made = std::process::Command::new("fsutil")
            .args(["file", "setCaseSensitiveInfo"])
            .arg(&dir)
            .arg("enable")
            .output()
            .unwrap();
        if !made.status.success() {
            eprintln!("skipped: this system cannot make a case-sensitive folder: {made:?}");
            return;
        }
        let chosen = dir.join("Selected");
        let other = dir.join("selected");
        for (root, text) in [(&chosen, "planned"), (&other, "secret!")] {
            fs::create_dir_all(root.join("sub")).unwrap();
            fs::write(root.join("sub").join("file.txt"), text).unwrap();
        }
        let plan = listed(std::slice::from_ref(&chosen)).unwrap();

        fs::rename(chosen.join("sub"), dir.join("sub-before")).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(chosen.join("sub"))
            .arg(other.join("sub"))
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let result = write(
            &plan,
            Cursor::new(Vec::new()),
            &AtomicBool::new(false),
            &mut |_| {},
        );
        let Err(Stopped::Failed(message)) = result else {
            panic!("the folder differing only in case was read");
        };
        assert!(message.starts_with("\"file.txt\" moved"), "{message}");
        fs::remove_dir(chosen.join("sub")).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Zip times are local, by the time zone's rules for that date, daylight saving
    /// included: checked against .NET's own conversion, in winter and in summer.
    #[cfg(windows)]
    #[test]
    fn local_times_follow_the_rules_for_their_date() {
        for (seconds, utc) in [
            (1_484_395_200u64, "2017,1,14,12,0,0"),
            (1_500_033_600, "2017,7,14,12,0,0"),
        ] {
            let script = format!(
                "[TimeZoneInfo]::ConvertTimeFromUtc([DateTime]::new({utc},[DateTimeKind]::Utc),\
                 [TimeZoneInfo]::Local).ToString('yyyy M d H m s')"
            );
            let out = std::process::Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            let expected: Vec<u16> = String::from_utf8_lossy(&out.stdout)
                .split_whitespace()
                .map(|part| part.parse().unwrap())
                .collect();
            let when = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
            let local = dos_time(when).unwrap();
            let found = [
                local.year(),
                u16::from(local.month()),
                u16::from(local.day()),
                u16::from(local.hour()),
                u16::from(local.minute()),
                u16::from(local.second()),
            ];
            assert_eq!(found.as_slice(), expected.as_slice(), "{utc} UTC");
        }
    }

    /// A folder is listed through the handle it was checked with, and while that handle is
    /// held the folder can be neither renamed nor swapped for a link.
    #[cfg(windows)]
    #[test]
    fn a_folder_being_listed_cannot_be_moved_or_swapped() {
        let dir = folder("held");
        let chosen = dir.join("chosen");
        fs::create_dir_all(chosen.join("sub")).unwrap();
        fs::write(chosen.join("a.txt"), "a").unwrap();
        let place = fs::canonicalize(&chosen).unwrap();
        let held = open_folder(&chosen, &place).unwrap().unwrap();
        assert!(fs::rename(&chosen, dir.join("moved")).is_err());
        let mut names = Vec::new();
        list_folder(&held, &mut |name| {
            names.push(name);
            true
        })
        .unwrap();
        names.sort();
        assert_eq!(names, ["a.txt", "sub"]);
        drop(held);
        fs::rename(&chosen, dir.join("moved")).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A chosen link whose target is gone is left out and counted, like any link.
    #[cfg(windows)]
    #[test]
    fn a_chosen_link_to_nothing_is_left_out() {
        let dir = folder("broken-link");
        let gone = dir.join("gone");
        fs::create_dir(&gone).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(dir.join("door"))
            .arg(&gone)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        fs::remove_dir(&gone).unwrap();
        fs::write(dir.join("kept.txt"), "kept").unwrap();
        let plan = listed(&[dir.join("door"), dir.join("kept.txt")]).unwrap();
        assert_eq!(plan.left_out, 1);
        let names: Vec<&str> = plan
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, ["kept.txt"]);
        fs::remove_dir(dir.join("door")).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn listing_stops_when_cancelled() {
        let dir = folder("cancel-listing");
        fs::create_dir(dir.join("inside")).unwrap();
        fs::write(dir.join("inside").join("a.txt"), "a").unwrap();
        assert_eq!(
            plan(&[dir.join("inside")], &AtomicBool::new(true)).unwrap_err(),
            Stopped::Cancelled
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_that_changes_length_is_reported() {
        let dir = folder("changed");
        let path = dir.join("growing.log");
        fs::write(&path, "abc").unwrap();
        let planned = listed(std::slice::from_ref(&path)).unwrap();
        for now in ["abcd", "ab"] {
            fs::write(&path, now).unwrap();
            let error = write(
                &planned,
                Cursor::new(Vec::new()),
                &AtomicBool::new(false),
                &mut |_| {},
            )
            .unwrap_err();
            assert_eq!(
                error,
                Stopped::Failed(
                    "\"growing.log\" changed while it was being zipped. Try again once it is no \
                     longer in use."
                        .into()
                )
            );
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cancelling_stops_packing_and_progress_counts_bytes() {
        let dir = folder("cancel");
        for name in ["a", "b", "c"] {
            fs::write(dir.join(name), vec![1u8; CHUNK + 10]).unwrap();
        }
        let sources: Vec<PathBuf> = ["a", "b", "c"].iter().map(|name| dir.join(name)).collect();
        let planned = listed(&sources).unwrap();
        let cancel = AtomicBool::new(false);
        let mut seen = Vec::new();
        let result = write(&planned, Cursor::new(Vec::new()), &cancel, &mut |done| {
            seen.push(done);
            if done > CHUNK as u64 {
                cancel.store(true, Ordering::SeqCst);
            }
        });
        assert_eq!(result.unwrap_err(), Stopped::Cancelled);
        assert_eq!(seen, [CHUNK as u64, CHUNK as u64 + 10]);

        let mut seen = Vec::new();
        write(
            &planned,
            Cursor::new(Vec::new()),
            &AtomicBool::new(false),
            &mut |done| seen.push(done),
        )
        .unwrap();
        assert_eq!(seen.last(), Some(&planned.total));
        fs::remove_dir_all(&dir).unwrap();
    }
}
