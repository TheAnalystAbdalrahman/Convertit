//! Unpacks one chosen Zip or 7z archive into a new folder next to it (#135).
//!
//! Which kind it is comes from its first bytes, though a file named `.7z` is always read
//! as 7z. The archive is checked first (see [`crate::unzip`] and [`crate::un7z`]), so a
//! refused archive writes nothing. Its entries are then unpacked into a new temporary folder beside it, and only
//! when every file is written and checked is that folder given the archive's name:
//! `photos` for `photos.zip`, or the first free name after it, `photos (2)` and on, so
//! nothing is ever replaced or merged into. Cancelling or failing removes the temporary
//! folder and everything in it. The archive itself is only read.

// The commands that start this come in the next change.
#![allow(dead_code)]

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::convert_job::{JobEnd, JobUpdate};
use crate::media_convert::Progress;
use crate::un7z;
use crate::unzip::{self, Listing, Stopped};

/// The cluster size assumed when the system does not say: NTFS's largest default.
const UNKNOWN_CLUSTER: u64 = 64 * 1024;
/// The highest number tried after the name, as in `photos (9999)`.
const MAX_SUFFIX: u32 = 9999;
const TEMP_ATTEMPTS: u32 = 100;
/// How every 7z archive starts.
const SEVEN_Z_SIGNATURE: [u8; 6] = [b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C];

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Unpacks `archive` into a new folder next to it, reporting progress to `report`.
/// Setting `cancel` stops the job at the next step. Ends as finished, cancelled or failed;
/// a failure or cancel leaves nothing behind.
pub fn run(archive: &Path, cancel: &AtomicBool, report: &mut dyn FnMut(JobUpdate)) -> JobEnd {
    let cancelled = || cancel.load(Ordering::SeqCst);
    let stop = |message: String| {
        if cancelled() {
            JobEnd::Cancelled { cleaned: true }
        } else {
            JobEnd::Failed {
                message,
                cleaned: true,
            }
        }
    };
    let Some(dir) = archive.parent().filter(|dir| !dir.as_os_str().is_empty()) else {
        return stop("The archive has no folder to unpack into.".into());
    };
    let (mut opened, listing) = match open(archive, cancel) {
        Ok(opened) => opened,
        Err(Stopped::Cancelled) => return JobEnd::Cancelled { cleaned: true },
        Err(Stopped::Failed(message)) => return stop(message),
    };
    if let Err(message) = crate::free_space::check(dir, Some(estimate(&listing, cluster_size(dir))))
    {
        return stop(message);
    }
    let temp = match make_temp(dir) {
        Ok(temp) => temp,
        Err(error) => {
            return stop(format!(
                "Could not make a folder next to the archive: {}",
                crate::image_convert::not_written(error.kind())
            ));
        }
    };
    let discard = |message: String| {
        // Gone only if it is not there at all: any other error may hide what is left.
        let cleaned = fs::remove_dir_all(&temp).is_ok()
            || fs::symlink_metadata(&temp)
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
        if cancelled() {
            JobEnd::Cancelled { cleaned }
        } else {
            JobEnd::Failed { message, cleaned }
        }
    };
    let mut shown = None;
    let mut progress = |done: u64| {
        let percent = if listing.total == 0 {
            100
        } else {
            u128::from(done) * 100 / u128::from(listing.total)
        };
        if shown != Some(percent) {
            shown = Some(percent);
            report(JobUpdate::Progress(Progress {
                out_seconds: None,
                fraction: Some(percent as f64 / 100.0),
                done: false,
            }));
        }
    };
    progress(0);
    let unpacked = match &mut opened {
        Opened::Zip(zip) => unzip::extract(zip, &listing, &temp, cancel, &mut progress),
        Opened::SevenZ(reader) => un7z::extract(reader, &listing, &temp, cancel, &mut progress),
    };
    match unpacked {
        Ok(()) => {}
        Err(Stopped::Cancelled) => return discard(String::new()),
        Err(Stopped::Failed(message)) => return discard(message),
    }
    drop(opened);
    if cancelled() {
        return discard(String::new());
    }
    let stem = folder_stem(archive);
    let output = match publish(&temp, dir, &stem) {
        Ok(output) => output,
        Err(message) => return discard(message),
    };
    JobEnd::Finished {
        output,
        larger: false,
        note: match listing.links {
            0 => None,
            1 => Some("1 link was left out: links in archives are never created.".into()),
            links => Some(format!(
                "{links} links were left out: links in archives are never created."
            )),
        },
    }
}

/// An open archive of either kind.
enum Opened {
    Zip(zip::ZipArchive<File>),
    SevenZ(Box<sevenz_rust2::ArchiveReader<File>>),
}

/// Opens `archive` and checks what it unpacks to.
fn open(archive: &Path, cancel: &AtomicBool) -> Result<(Opened, Listing), Stopped> {
    let name = archive.file_name().unwrap_or_default().to_string_lossy();
    let metadata = fs::metadata(archive)
        .map_err(|error| Stopped::Failed(format!("Could not read {name:?}: {error}")))?;
    if online_only(&metadata) {
        return Err(Stopped::Failed(format!(
            "{name:?} is only in OneDrive online. Make it available on this device, then unpack it again."
        )));
    }
    let not_read = |error: io::Error| Stopped::Failed(format!("Could not read {name:?}: {error}"));
    let mut file = File::open(archive).map_err(not_read)?;
    let mut start = [0; 6];
    let signed = file.read_exact(&mut start).is_ok() && start == SEVEN_Z_SIGNATURE;
    file.seek(SeekFrom::Start(0)).map_err(not_read)?;
    // A file named .7z without the signature is a damaged 7z archive, not a damaged zip.
    let named = archive
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("7z"));
    if signed || named {
        let reader = un7z::open(file)?;
        let listing = un7z::list(&reader, metadata.len(), cancel)?;
        Ok((Opened::SevenZ(Box::new(reader)), listing))
    } else {
        let mut zip = unzip::open(file)?;
        let listing = unzip::list(&mut zip, cancel)?;
        Ok((Opened::Zip(zip), listing))
    }
}

#[cfg(windows)]
fn online_only(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    crate::checksum::is_online_only(metadata.file_attributes())
}

#[cfg(not(windows))]
fn online_only(_metadata: &fs::Metadata) -> bool {
    false
}

/// How much room unpacking `listing` needs on a volume of `cluster`-byte clusters: each
/// file's bytes rounded up to whole clusters, and a cluster more for each file and each
/// folder, the folders that names only imply included. A small file may fit in the
/// volume's index instead, so this errs on the side of room.
fn estimate(listing: &Listing, cluster: u64) -> u64 {
    let mut folders: HashSet<&Path> = HashSet::new();
    let mut needed = 0u64;
    for item in &listing.items {
        if item.folder {
            folders.insert(&item.path);
        } else {
            let clusters = item.size.div_ceil(cluster).saturating_add(1);
            needed = needed.saturating_add(clusters.saturating_mul(cluster));
        }
        // Once a folder is known, so are all the folders above it.
        for parent in item.path.ancestors().skip(1) {
            if parent.as_os_str().is_empty() || !folders.insert(parent) {
                break;
            }
        }
    }
    needed.saturating_add((folders.len() as u64).saturating_mul(cluster))
}

/// The size of the clusters files take room in on the volume holding `dir`, or
/// [`UNKNOWN_CLUSTER`] if the system does not say.
#[cfg(windows)]
fn cluster_size(dir: &Path) -> u64 {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceW, GetVolumePathNameW};
    let path: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    // The volume's root is never longer than the path, plus a closing backslash.
    let mut root = vec![0u16; path.len().max(261) + 1];
    // SAFETY: `path` ends in a NUL, and `root` is writable for its length.
    if unsafe { GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        return UNKNOWN_CLUSTER;
    }
    let (mut sectors, mut bytes, mut free, mut total) = (0u32, 0u32, 0u32, 0u32);
    // SAFETY: `root` holds a NUL-terminated volume root, and the outputs are live u32s.
    let ok = unsafe {
        GetDiskFreeSpaceW(
            root.as_ptr(),
            &mut sectors,
            &mut bytes,
            &mut free,
            &mut total,
        )
    };
    let cluster = u64::from(sectors) * u64::from(bytes);
    if ok == 0 || cluster == 0 {
        UNKNOWN_CLUSTER
    } else {
        cluster
    }
}

#[cfg(not(windows))]
fn cluster_size(_dir: &Path) -> u64 {
    UNKNOWN_CLUSTER
}

/// Makes a new, empty, uniquely named folder in `dir` to unpack into.
fn make_temp(dir: &Path) -> io::Result<PathBuf> {
    for _ in 0..TEMP_ATTEMPTS {
        let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let temp = dir.join(format!(".convertit-{}-{n}.unpacking", std::process::id()));
        match fs::create_dir(&temp) {
            Ok(()) => return Ok(temp),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// The name the unpacked folder takes: the archive's name without its extension, without
/// the dots and spaces Windows drops from the end of a name.
fn folder_stem(archive: &Path) -> String {
    let stem = archive.file_stem().unwrap_or_default().to_string_lossy();
    let stem = stem.trim_end_matches(['.', ' ']);
    if stem.is_empty() {
        "Unpacked".into()
    } else {
        stem.into()
    }
}

/// Renames `temp` to `stem`, or the first free name after it, in `dir`. Never replaces
/// or merges into anything already there.
fn publish(temp: &Path, dir: &Path, stem: &str) -> Result<PathBuf, String> {
    for n in 1..=MAX_SUFFIX {
        let target = dir.join(folder_name(stem, n));
        match rename_no_replace(temp, &target) {
            Ok(()) => return Ok(target),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "The unpacked folder could not be named: {}",
                    crate::image_convert::not_written(error.kind())
                ));
            }
        }
    }
    Err("No free name is left for the unpacked folder next to the archive.".into())
}

/// `stem`, or `stem (n)` from the second try on, cut so the whole name fits in the 255
/// UTF-16 units NTFS allows one name, without the dots and spaces Windows drops.
fn folder_name(stem: &str, n: u32) -> String {
    use crate::output_path::{MAX_COMPONENT_UTF16, truncate_utf16};
    let suffix = if n == 1 {
        String::new()
    } else {
        format!(" ({n})")
    };
    let cut = truncate_utf16(stem, MAX_COMPONENT_UTF16 - suffix.len()).trim_end_matches(['.', ' ']);
    format!("{}{suffix}", if cut.is_empty() { "Unpacked" } else { cut })
}

/// Renames `from` to `to`, failing with `AlreadyExists` when `to` exists.
#[cfg(windows)]
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    // MoveFileExW reads a plain path only up to 260 characters; a verbatim one, of a full
    // path with its `.` and `..` resolved, has no such limit.
    let wide = |path: &Path| -> io::Result<Vec<u16>> {
        let full: Vec<u16> = std::path::absolute(path)?
            .as_os_str()
            .encode_wide()
            .collect();
        let prefix: Vec<u16> = r"\\?\".encode_utf16().collect();
        let unc: Vec<u16> = r"\\?\UNC\".encode_utf16().collect();
        let device: Vec<u16> = r"\\.\".encode_utf16().collect();
        let mut out = if full.starts_with(&prefix) || full.starts_with(&device) {
            full
        } else if let Some(share) = full.strip_prefix(&prefix[..2]) {
            [&unc[..], share].concat()
        } else {
            [&prefix[..], &full[..]].concat()
        };
        out.push(0);
        Ok(out)
    };
    let (from, to) = (wide(from)?, wide(to)?);
    // SAFETY: both are NUL-terminated UTF-16 paths that outlive the call. No flags: an
    // existing `to` is never replaced.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    if fs::symlink_metadata(to).is_ok() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    fs::rename(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf_info::test_pdf::TempDir;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// A zip of `files`, each stored uncompressed so its bytes can be found in the archive.
    fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let stored =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (name, data) in files {
            writer.start_file(*name, stored).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn unpack(archive: &Path, cancel: &AtomicBool) -> (JobEnd, Vec<f64>) {
        let mut fractions = Vec::new();
        let end = run(archive, cancel, &mut |update| {
            if let JobUpdate::Progress(progress) = update {
                fractions.push(progress.fraction.unwrap());
            }
        });
        (end, fractions)
    }

    #[test]
    fn unpacks_into_a_new_folder_with_a_free_name() {
        let dir = TempDir::new("unzip-job");
        let archive = dir.0.join("photos.zip");
        fs::write(&archive, zip_of(&[("a/one.txt", b"1"), ("two.txt", b"22")])).unwrap();
        fs::create_dir(dir.0.join("Photos")).unwrap();
        fs::write(dir.0.join("photos (2)"), b"a file").unwrap();

        let (end, fractions) = unpack(&archive, &AtomicBool::new(false));
        let JobEnd::Finished { output, note, .. } = end else {
            panic!("{end:?}");
        };
        assert_eq!(output, dir.0.join("photos (3)"));
        assert_eq!(note, None);
        assert_eq!(fs::read(output.join("a/one.txt")).unwrap(), b"1");
        assert_eq!(fs::read(output.join("two.txt")).unwrap(), b"22");
        assert_eq!(
            names(&dir.0),
            ["Photos", "photos (2)", "photos (3)", "photos.zip"]
        );
        assert!(names(&dir.0.join("Photos")).is_empty());
        assert_eq!(fractions.first(), Some(&0.0));
        assert_eq!(fractions.last(), Some(&1.0));
    }

    #[test]
    fn a_refused_archive_writes_nothing() {
        let dir = TempDir::new("unzip-job");
        let archive = dir.0.join("evil.zip");
        fs::write(
            &archive,
            zip_of(&[("fine.txt", b"x"), ("../escaped.txt", b"x")]),
        )
        .unwrap();

        let (end, fractions) = unpack(&archive, &AtomicBool::new(false));
        assert!(
            matches!(&end, JobEnd::Failed { message, cleaned: true } if message.contains("points outside")),
            "{end:?}"
        );
        assert!(fractions.is_empty());
        assert_eq!(names(&dir.0), ["evil.zip"]);
        assert!(!dir.0.parent().unwrap().join("escaped.txt").exists());
    }

    #[test]
    fn a_damaged_file_removes_what_was_unpacked() {
        let dir = TempDir::new("unzip-job");
        let archive = dir.0.join("damaged.zip");
        let mut bytes = zip_of(&[("first.txt", b"fine"), ("second.txt", b"0123456789")]);
        let at = bytes.windows(10).position(|w| w == b"0123456789").unwrap();
        bytes[at] = b'X';
        fs::write(&archive, bytes).unwrap();

        let (end, _) = unpack(&archive, &AtomicBool::new(false));
        assert!(
            matches!(&end, JobEnd::Failed { message, cleaned: true } if message.contains("is damaged")),
            "{end:?}"
        );
        assert_eq!(names(&dir.0), ["damaged.zip"]);
    }

    #[test]
    fn cancelling_removes_what_was_unpacked() {
        let dir = TempDir::new("unzip-job");
        let archive = dir.0.join("big.zip");
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7 % 251) as u8).collect();
        fs::write(&archive, zip_of(&[("big.bin", &data), ("after.txt", b"x")])).unwrap();

        let cancel = AtomicBool::new(false);
        let end = run(&archive, &cancel, &mut |update| {
            if let JobUpdate::Progress(progress) = update
                && progress.fraction.unwrap() > 0.0
            {
                cancel.store(true, Ordering::SeqCst);
            }
        });
        assert_eq!(end, JobEnd::Cancelled { cleaned: true });
        assert_eq!(names(&dir.0), ["big.zip"]);
    }

    #[test]
    fn says_how_many_links_were_left_out() {
        let dir = TempDir::new("unzip-job");
        let archive = dir.0.join("links.zip");
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default();
        writer.add_symlink("one", "../../target", options).unwrap();
        writer.add_symlink("two", "C:/Windows", options).unwrap();
        writer.start_file("real.txt", options).unwrap();
        fs::write(&archive, writer.finish().unwrap().into_inner()).unwrap();

        let (end, _) = unpack(&archive, &AtomicBool::new(false));
        let JobEnd::Finished { output, note, .. } = end else {
            panic!("{end:?}");
        };
        let expected = "2 links were left out: links in archives are never created.";
        assert_eq!(note.as_deref(), Some(expected));
        assert_eq!(names(&output), ["real.txt"]);
    }

    #[test]
    fn names_the_folder_after_the_archive() {
        assert_eq!(folder_stem(Path::new(r"C:\x\Photos.zip")), "Photos");
        assert_eq!(folder_stem(Path::new(r"C:\x\notes..zip")), "notes");
        assert_eq!(folder_stem(Path::new(r"C:\x\a.tar.zip")), "a.tar");
        assert_eq!(folder_stem(Path::new(r"C:\x\ .zip")), "Unpacked");
    }

    #[test]
    fn a_numbered_name_still_fits_in_one_name() {
        let long = "a".repeat(300);
        assert_eq!(folder_name(&long, 1), "a".repeat(255));
        assert_eq!(folder_name(&long, 2), format!("{} (2)", "a".repeat(251)));
        assert_eq!(
            folder_name(&long, 9999),
            format!("{} (9999)", "a".repeat(248))
        );
        assert_eq!(folder_name("Photos", 3), "Photos (3)");
        // A character outside the BMP takes two units and is never cut in half.
        let wide = format!("{}\u{1F600}b", "a".repeat(250));
        assert_eq!(folder_name(&wide, 2), format!("{} (2)", "a".repeat(250)));
        // What the cut leaves at the end is trimmed as Windows would.
        let dots = format!("{}. .x", "a".repeat(249));
        assert_eq!(folder_name(&dots, 2), format!("{} (2)", "a".repeat(249)));
        assert_eq!(folder_name(&".".repeat(300), 2), "Unpacked (2)");
        for n in [1, 2, 9999] {
            assert!(folder_name(&long, n).encode_utf16().count() <= 255);
        }
    }

    #[test]
    fn publishes_past_the_old_path_length_limit() {
        let made = TempDir::new("long");
        let dir = made.0.join("d".repeat(200)).join("e".repeat(100));
        fs::create_dir_all(&dir).unwrap();
        let temp = make_temp(&dir).unwrap();
        fs::write(temp.join("f.txt"), b"x").unwrap();
        let stem = "s".repeat(120);
        let first = publish(&temp, &dir, &stem).unwrap();
        assert!(first.as_os_str().len() > 260, "{}", first.display());
        assert_eq!(fs::read(first.join("f.txt")).unwrap(), b"x");
        // A second one takes the next name, and the first is untouched.
        let temp = make_temp(&dir).unwrap();
        let second = publish(&temp, &dir, &stem).unwrap();
        assert_eq!(second, dir.join(format!("{stem} (2)")));
        assert_eq!(names(&first), ["f.txt"]);
    }

    fn item(path: &str, folder: bool, size: u64) -> unzip::Item {
        unzip::Item {
            index: 0,
            path: PathBuf::from(path),
            folder,
            size,
        }
    }

    #[test]
    fn the_room_needed_counts_whole_clusters_and_every_folder() {
        // 10,000 one-byte files in a/b, with no entries for the folders: on 128 KiB
        // clusters each file takes a cluster for its byte and one more, and a and b one each.
        let cluster = 128 * 1024;
        let listing = Listing {
            items: (0..10_000)
                .map(|n| item(&format!("a/b/{n}.txt"), false, 1))
                .collect(),
            total: 10_000,
            links: 0,
        };
        assert_eq!(estimate(&listing, cluster), (10_000 * 2 + 2) * cluster);
        // Folders listed and folders only implied by names count once each: x, x/y, x/z.
        // 5,000 bytes take two 4 KiB clusters, an empty file none, each one more.
        let listing = Listing {
            items: vec![
                item("x/y/1.txt", false, 5000),
                item("x/y", true, 0),
                item("x/z/2.txt", false, 0),
                item("x", true, 0),
            ],
            total: 5000,
            links: 0,
        };
        assert_eq!(estimate(&listing, 4096), (3 + 1 + 3) * 4096);
    }

    #[test]
    fn the_cluster_size_comes_from_the_volume() {
        let cluster = cluster_size(&std::env::temp_dir());
        assert!(cluster.is_power_of_two() && cluster >= 512, "{cluster}");
        let made = TempDir::new("cluster");
        assert_eq!(cluster_size(&made.0), cluster);
    }

    #[test]
    fn unpacks_a_7z_archive_whatever_its_name() {
        let dir = TempDir::new("unzip-job");
        let mut writer = sevenz_rust2::ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
        let entry = sevenz_rust2::ArchiveEntry::new_file("inside/notes.txt");
        writer
            .push_archive_entry(entry, Some(&b"seven"[..]))
            .unwrap();
        // Named .zip, but it is a 7z archive.
        let archive = dir.0.join("Notes.zip");
        fs::write(&archive, writer.finish().unwrap().into_inner()).unwrap();

        let (end, _) = unpack(&archive, &AtomicBool::new(false));
        let JobEnd::Finished { output, .. } = end else {
            panic!("{end:?}");
        };
        assert_eq!(output, dir.0.join("Notes"));
        assert_eq!(fs::read(output.join("inside/notes.txt")).unwrap(), b"seven");
    }

    #[test]
    fn a_7z_name_without_the_signature_is_a_damaged_7z_archive() {
        let dir = TempDir::new("unzip-job");
        for (name, bytes) in [
            ("zipped.7z", zip_of(&[("a.txt", b"a")])),
            ("text.7Z", b"not an archive".to_vec()),
            ("short.7z", b"7z".to_vec()),
        ] {
            let archive = dir.0.join(name);
            fs::write(&archive, bytes).unwrap();
            let (end, _) = unpack(&archive, &AtomicBool::new(false));
            assert!(
                matches!(&end, JobEnd::Failed { message, .. } if message == "This file is damaged or is not a 7z archive."),
                "{name}: {end:?}"
            );
        }
        assert_eq!(names(&dir.0), ["short.7z", "text.7Z", "zipped.7z"]);
    }
}
