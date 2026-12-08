//! Checks and unpacks 7z archives (#135), by the same rules as Zip archives.
//!
//! [`list`] checks every entry before anything is written, with the name rules of
//! [`crate::unzip`]: one unsafe name refuses the whole archive. Password-protected
//! archives, compression methods Convertit does not include, archives whose decoder
//! would need more than [`MEMORY_LIMIT_KB`], and archives that claim to decode to more
//! than [`MAX_RATIO`] times what they hold are refused up front too. Links and "anti"
//! entries (which tell an updater to delete a file) are left out, never created or acted
//! on, and are read past in chunks so cancel is heard. [`extract`] then decodes the
//! archive once, in order, so solid archives unpack in one pass, and writes each checked
//! entry with the same writer as Zip archives. The decoder never gives an entry more than
//! its declared size and checks every CRC.

// The extract job uses this in the next change.
#![allow(dead_code)]

use std::collections::HashMap;
use std::io::{self, Read, Seek};
use std::path::Path;
use std::sync::atomic::AtomicBool;

use sevenz_rust2::{
    ArchiveEntry, ArchiveReader, Block, EncoderMethod, EntryDecision, Error, Password,
};

use crate::unzip::{
    Item, Listing, MAX_ENTRIES, PASSWORD, Stopped, Unpacker, check_cancel, claim, components,
    failed, refused,
};

/// The most memory a decoder may ask for, in KiB: 1 GiB, more than any 7-Zip preset uses.
const MEMORY_LIMIT_KB: usize = 1024 * 1024;
const DAMAGED: &str = "This file is damaged or is not a 7z archive.";
const DAMAGED_ARCHIVE: &str = "This archive is damaged, so it was not unpacked.";
/// The most an archive may decode to per byte it holds. 7-Zip's best LZMA and LZMA2
/// settings pack zeros about 7,050 to 1, so real archives stay below this, while one that
/// claims more is refused before any of it is decoded.
const MAX_RATIO: u64 = 10_000;
/// Room for small archives, whose fixed costs make their ratio meaningless.
const RATIO_SLACK: u64 = 1024 * 1024;
/// How much of an entry that is left out is read at a time, checking for cancel between.
const SKIP_CHUNK: usize = 64 * 1024;
/// The coders Convertit decodes: no compression, LZMA, LZMA2 and Deflate, and the filters
/// 7-Zip puts before them.
const SUPPORTED: &[&[u8]] = &[
    EncoderMethod::ID_COPY,
    EncoderMethod::ID_LZMA,
    EncoderMethod::ID_LZMA2,
    EncoderMethod::ID_DEFLATE,
    EncoderMethod::ID_DELTA,
    EncoderMethod::ID_BCJ_X86,
    EncoderMethod::ID_BCJ2,
    EncoderMethod::ID_BCJ_PPC,
    EncoderMethod::ID_BCJ_IA64,
    EncoderMethod::ID_BCJ_ARM,
    EncoderMethod::ID_BCJ_ARM64,
    EncoderMethod::ID_BCJ_ARM_THUMB,
    EncoderMethod::ID_BCJ_SPARC,
    EncoderMethod::ID_BCJ_RISCV,
];
/// Windows' attribute for a link or junction.
const REPARSE_POINT: u32 = 0x400;
/// 7-Zip's flag for a Unix mode kept in the high 16 bits of the attributes.
const UNIX_EXTENSION: u32 = 0x8000;
const S_IFMT: u32 = 0o170_000;
const S_IFLNK: u32 = 0o120_000;

/// Says what stopped reading the archive.
fn stopped(error: Error) -> Stopped {
    match error {
        Error::PasswordRequired | Error::MaybeBadPassword(_) => failed(PASSWORD),
        Error::UnsupportedCompressionMethod(name) if name.contains("AES") => failed(PASSWORD),
        Error::UnsupportedCompressionMethod(name) => failed(format!(
            "This archive uses a compression method Convertit cannot unpack ({name})."
        )),
        Error::MaxMemLimited { actaul_kb, .. } => failed(format!(
            "This archive needs {} MB of memory to unpack, more than Convertit allows.",
            actaul_kb / 1024
        )),
        Error::Io(error, _) | Error::FileOpen(error, _)
            if !matches!(
                error.kind(),
                io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
            ) =>
        {
            failed(format!("Could not read the archive: {error}"))
        }
        _ => failed(DAMAGED),
    }
}

/// Opens an archive and reads its list of entries, or says why it cannot be read.
pub fn open<R: Read + Seek>(reader: R) -> Result<ArchiveReader<R>, Stopped> {
    let mut reader =
        ArchiveReader::new_with_memory_limit(reader, Password::empty(), MEMORY_LIMIT_KB)
            .map_err(stopped)?;
    // The reader would otherwise decode LZMA2 on one thread per processor, and that decoder
    // reads everything up to the next dictionary reset into memory before giving any of it
    // out: one solid block, of whatever size its chunks expand to. On one thread it streams,
    // with only the dictionary, which MEMORY_LIMIT_KB bounds, held.
    reader.set_thread_count(1);
    Ok(reader)
}

/// Whether an entry is a link: a Windows reparse point, or a Unix symbolic link.
fn is_link(entry: &ArchiveEntry) -> bool {
    if !entry.has_windows_attributes {
        return false;
    }
    let attributes = entry.windows_attributes;
    attributes & REPARSE_POINT != 0
        || (attributes & UNIX_EXTENSION != 0 && (attributes >> 16) & S_IFMT == S_IFLNK)
}

/// Checks every entry of `reader`'s archive and lists what it unpacks to, or says why it
/// may not be unpacked. `held` is the archive file's length in bytes.
pub fn list<R: Read + Seek>(
    reader: &ArchiveReader<R>,
    held: u64,
    cancel: &AtomicBool,
) -> Result<Listing, Stopped> {
    let archive = reader.archive();
    if archive.files.len() > MAX_ENTRIES {
        return Err(failed(
            "This archive holds more than a million items, more than Convertit unpacks.",
        ));
    }
    for coder in archive.blocks.iter().flat_map(|block| &block.coders) {
        let id = coder.encoder_method_id();
        if id == EncoderMethod::ID_AES256_SHA256 {
            return Err(failed(PASSWORD));
        }
        if !SUPPORTED.contains(&id) {
            let name = EncoderMethod::by_id(id)
                .map_or_else(|| format!("{id:02X?}"), |method| method.name().to_owned());
            return Err(failed(format!(
                "This archive uses a compression method Convertit cannot unpack ({name})."
            )));
        }
    }
    check_ratio(&archive.blocks, archive.pack_sizes(), held, MAX_RATIO)?;
    let mut listing = Listing::default();
    let mut places = HashMap::new();
    for (index, entry) in archive.files.iter().enumerate() {
        check_cancel(cancel)?;
        if entry.is_anti_item {
            continue;
        }
        if is_link(entry) {
            listing.links += 1;
            continue;
        }
        let name = &entry.name;
        let (parts, marked) = components(name).map_err(|why| refused(name, why))?;
        let folder = marked || entry.is_directory;
        if folder && entry.has_stream {
            return Err(refused(name, "is damaged"));
        }
        let size = if folder { 0 } else { entry.size };
        claim(&mut places, &parts, folder, name)?;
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
    Ok(listing)
}

/// Refuses an archive that decodes to more than `max_ratio` times the bytes it holds: the
/// packed sizes its header declares, but never more than the `held` bytes the file really
/// has, so a header cannot claim packed data that is not there.
/// Each block counts with the largest stream any of its coders writes, so entries that are
/// left out (links, anti entries) count too: they are decoded to be read past.
fn check_ratio(
    blocks: &[Block],
    pack_sizes: &[u64],
    held: u64,
    max_ratio: u64,
) -> Result<(), Stopped> {
    // In u128, no sum of u64 sizes, nor any one times a u64 ratio, can overflow.
    let decoded: u128 = blocks
        .iter()
        .map(|block| {
            block
                .coders
                .iter()
                .map(|coder| u128::from(block.get_unpack_size_for_coder(coder)))
                .max()
                .unwrap_or(0)
        })
        .sum();
    let declared: u128 = pack_sizes.iter().map(|&size| u128::from(size)).sum();
    let packed = declared.min(u128::from(held));
    if decoded > packed * u128::from(max_ratio) + u128::from(RATIO_SLACK) {
        return Err(failed(
            "This archive claims to unpack to far more than it could hold, as damaged or \
             harmful archives do, so it was not unpacked.",
        ));
    }
    Ok(())
}

/// Reads an entry that is left out to its end, so its CRC is still checked, and stops as
/// soon as `cancel` is set.
fn skip(data: &mut dyn Read, buffer: &mut [u8], cancel: &AtomicBool) -> Result<(), Stopped> {
    loop {
        check_cancel(cancel)?;
        match data.read(buffer) {
            Ok(0) => return Ok(()),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Err(failed(DAMAGED_ARCHIVE)),
        }
    }
}

/// Unpacks `listing`'s items from `reader` into `target`, an empty folder, calling
/// `progress` with the bytes written so far. On an error or cancel, what was written
/// stays in `target` for the caller to remove.
pub fn extract<R: Read + Seek>(
    reader: &mut ArchiveReader<R>,
    listing: &Listing,
    target: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<(), Stopped> {
    let mut unpacker = Unpacker::new(target, cancel, progress);
    // Folders first, so empty ones are made too.
    for item in listing.items.iter().filter(|item| item.folder) {
        unpacker.folder(item)?;
    }
    let files: HashMap<usize, &Item> = listing
        .items
        .iter()
        .filter(|item| !item.folder)
        .map(|item| (item.index, item))
        .collect();
    // The decoder hands back references into the archive's own list of entries, so an
    // entry's place in that list gives its index.
    let entries = reader.archive().files.as_ptr() as usize;
    let count = reader.archive().files.len();
    let width = size_of::<ArchiveEntry>();
    let mut written = 0usize;
    let mut skipped = vec![0; SKIP_CHUNK];
    let mut outcome = Ok(());
    let decoded = reader.for_each_entries_with_decision(|entry, data| {
        let offset = (entry as *const ArchiveEntry as usize).wrapping_sub(entries);
        let index = offset / width;
        if !offset.is_multiple_of(width) || index >= count {
            outcome = Err(failed(DAMAGED));
            return Ok(EntryDecision::Stop);
        }
        // Folders, links and anti entries are read past here rather than by the decoder,
        // so their CRCs are still checked and cancel is heard while they are read.
        let Some(item) = files.get(&index) else {
            return Ok(match skip(data, &mut skipped, cancel) {
                Ok(()) => EntryDecision::Continue,
                Err(stop) => {
                    outcome = Err(stop);
                    EntryDecision::Stop
                }
            });
        };
        match unpacker.file(item, data) {
            Ok(()) => {
                written += 1;
                Ok(EntryDecision::Continue)
            }
            Err(stop) => {
                outcome = Err(stop);
                Ok(EntryDecision::Stop)
            }
        }
    });
    outcome?;
    decoded.map_err(|error| match stopped(error) {
        Stopped::Failed(message) if message == DAMAGED => failed(DAMAGED_ARCHIVE),
        other => other,
    })?;
    if written != files.len() {
        return Err(failed(DAMAGED_ARCHIVE));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Cursor;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;

    use sevenz_rust2::{ArchiveWriter, SourceReader};

    // Made with 7-Zip 22.01 from a one-byte a.txt: with a password (-pX), with the names
    // hidden too (-mhe=on), and with BZip2 and PPMd, which Convertit does not include.
    const ENCRYPTED: &str = concat!(
        "377abcaf271c00044198dd0c100000000000000062000000000000009f0ef5a1e951a650f6b92140066b1c06",
        "b2ed05450104060001091000070b0100022406f1070112530fb53601e46cb2d5d16bb41e574227aa7d212101",
        "0001000c050100080a0143beb7e800000501190100110d0061002e007400780074000000140a01005e0b2470",
        "b986dd0115060100200000000000",
    );
    const ENCRYPTED_NAMES: &str = concat!(
        "377abcaf271c000411507a0280000000000000002e0000000000000044103b62a976b4a7343901e43995f185",
        "d530ec4042571dd386508017772ce6ab363e0273ddda8fcac9e8f816114d0f2d49e8ed672261c2072a723641",
        "fd5289943a3001cc550aa6babe71a1306ccb7e602a61355fffed283e1df94c7e87f3d2377b756898544a193c",
        "dc476431894d7bc1aa1f6e197cff2e54ab03b83f489d1ff8f552c16717061001097000070b0100012406f107",
        "0112530fdf3a9e92e9b9c1e85d4a6e5c048604140c620a010eddaeb10000",
    );
    const BZIP2: &str = concat!(
        "377abcaf271c0004f7aeaafd250000000000000052000000000000006e8f2a60425a68393141592653591993",
        "9b6b00000001002000200021184682ee48a70a120332736d600104060001092500070b010001030402020c01",
        "00080a0143beb7e800000501190c000000000000000000000000110d0061002e007400780074000000140a01",
        "005e0b2470b986dd0115060100200000000000",
    );
    const PPMD: &str = concat!(
        "377abcaf271c00049836d43806000000000000005200000000000000c0a293c800609f609f00010406000109",
        "0600070b010001230304010506000001000c0100080a0143beb7e8000005011906000000000000110d006100",
        "2e007400780074000000140a01005e0b2470b986dd0115060100200000000000",
    );

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
            .collect()
    }

    fn folder(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("convertit-un7z-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A solid 7z of `entries`: each a name and its contents, or `None` for a folder.
    fn seven_z(entries: Vec<(ArchiveEntry, Option<&[u8]>)>) -> Vec<u8> {
        let mut writer = ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
        let (files, rest): (Vec<_>, Vec<_>) = entries.into_iter().partition(|(entry, data)| {
            data.is_some_and(|data| !data.is_empty()) && !entry.is_directory
        });
        for (entry, _) in rest {
            writer.push_archive_entry::<&[u8]>(entry, None).unwrap();
        }
        let (entries, readers): (Vec<_>, Vec<_>) = files
            .into_iter()
            .map(|(entry, data)| (entry, SourceReader::new(data.unwrap())))
            .unzip();
        if !entries.is_empty() {
            writer.push_archive_entries(entries, readers).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn file(name: &str) -> ArchiveEntry {
        ArchiveEntry::new_file(name)
    }

    fn listed(bytes: &[u8]) -> Result<Listing, Stopped> {
        list(
            &open(Cursor::new(bytes))?,
            bytes.len() as u64,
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
        let mut reader = open(Cursor::new(bytes))?;
        let listing = list(&reader, bytes.len() as u64, &AtomicBool::new(false))?;
        extract(
            &mut reader,
            &listing,
            target,
            &AtomicBool::new(false),
            &mut |_| {},
        )?;
        Ok(listing)
    }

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
    fn unpacks_a_solid_archive_with_folders_and_empty_files() {
        let big: Vec<u8> = (0..2_000_000u32).map(|i| (i * 31 % 253) as u8).collect();
        let bytes = seven_z(vec![
            (ArchiveEntry::new_directory("empty"), None),
            (file("папка/текст.txt"), Some(b"hello")),
            (file("big.bin"), Some(&big)),
            (file("a/zero.txt"), Some(b"")),
            (file("a/b/c.txt"), Some(b"c")),
        ]);
        let target = folder("solid");
        let listing = unpack(&bytes, &target).unwrap();
        assert_eq!(listing.total, 2_000_006);
        assert_eq!(
            tree(&target),
            vec![
                ("a".to_owned(), None),
                ("a/b".to_owned(), None),
                ("a/b/c.txt".to_owned(), Some(b"c".to_vec())),
                ("a/zero.txt".to_owned(), Some(Vec::new())),
                ("big.bin".to_owned(), Some(big)),
                ("empty".to_owned(), None),
                ("папка".to_owned(), None),
                ("папка/текст.txt".to_owned(), Some(b"hello".to_vec())),
            ]
        );
        fs::remove_dir_all(&target).unwrap();
    }

    #[test]
    fn refuses_unsafe_and_clashing_names() {
        for (name, why) in [
            ("../evil.txt", "points outside the folder"),
            ("a\\..\\..\\evil.txt", "points outside the folder"),
            ("C:\\evil.txt", "names a drive or a stream"),
            ("good.txt:hidden", "names a drive or a stream"),
            ("\\evil.txt", "is an absolute path"),
            ("aux.txt", "uses a name Windows keeps for devices"),
            ("dot.", "ends with a dot or a space"),
        ] {
            let message = refusal(&seven_z(vec![
                (file("fine.txt"), Some(b"x")),
                (file(name), Some(b"y")),
            ]));
            assert!(message.contains(why), "{name}: {message}");
        }
        let clash = seven_z(vec![
            (file("Read.txt"), Some(b"1")),
            (file("READ.TXT"), Some(b"2")),
        ]);
        assert!(refusal(&clash).contains("would unpack to the same place"));
        let twice = seven_z(vec![(file("same"), Some(b"1")), (file("same"), Some(b"2"))]);
        assert!(refusal(&twice).contains("would unpack to the same place"));
    }

    #[test]
    fn leaves_links_and_anti_entries_out() {
        let mut unix_link = file("link");
        unix_link.has_windows_attributes = true;
        unix_link.windows_attributes = UNIX_EXTENSION | (0o120_777 << 16);
        let mut junction = ArchiveEntry::new_directory("junction");
        junction.has_windows_attributes = true;
        junction.windows_attributes = 0x10 | REPARSE_POINT;
        let mut anti = file("deleted.txt");
        anti.is_anti_item = true;
        let bytes = seven_z(vec![
            (unix_link, Some(b"../../outside")),
            (junction, None),
            (anti, None),
            (file("link/inside.txt"), Some(b"real")),
        ]);
        let target = folder("links");
        let listing = unpack(&bytes, &target).unwrap();
        assert_eq!(listing.links, 2);
        assert_eq!(
            tree(&target),
            vec![
                ("link".to_owned(), None),
                ("link/inside.txt".to_owned(), Some(b"real".to_vec()))
            ]
        );
        assert!(
            !fs::symlink_metadata(target.join("link"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        fs::remove_dir_all(&target).unwrap();
    }

    #[test]
    fn says_a_password_is_needed() {
        assert_eq!(refusal(&hex(ENCRYPTED)), PASSWORD);
        assert!(
            matches!(open(Cursor::new(hex(ENCRYPTED_NAMES))), Err(Stopped::Failed(m)) if m == PASSWORD)
        );
    }

    #[test]
    fn refuses_methods_it_does_not_include_and_damage() {
        assert!(
            refusal(&hex(BZIP2)).contains("compression method Convertit cannot unpack (BZIP2)")
        );
        assert!(refusal(&hex(PPMD)).contains("compression method Convertit cannot unpack (PPMD)"));
        assert!(
            matches!(open(Cursor::new(b"not a 7z archive".to_vec())), Err(Stopped::Failed(m)) if m == DAMAGED)
        );

        // A changed byte in the packed data fails decoding or the CRC check.
        let data: Vec<u8> = (0..100_000u32).map(|i| (i * 13 % 241) as u8).collect();
        let mut bytes = seven_z(vec![(file("data.bin"), Some(&data))]);
        bytes[32 + 100] ^= 0x55;
        let target = folder("damaged");
        let result = unpack(&bytes, &target);
        assert!(
            matches!(&result, Err(Stopped::Failed(m)) if m.contains("damaged")),
            "{result:?}"
        );
        fs::remove_dir_all(&target).unwrap();
    }

    /// Everything decoded counts towards the ratio, links read past included.
    #[test]
    fn refuses_archives_that_decode_to_far_more_than_they_hold() {
        let zeros = vec![0u8; 4 * 1024 * 1024];
        let mut link = file("link");
        link.has_windows_attributes = true;
        link.windows_attributes = UNIX_EXTENSION | (0o120_777 << 16);
        let bytes = seven_z(vec![(link, Some(&zeros)), (file("a.txt"), Some(b"a"))]);
        let reader = open(Cursor::new(&bytes[..])).unwrap();
        let archive = reader.archive();
        let held = bytes.len() as u64;
        let refused = |result: Result<(), Stopped>| matches!(result, Err(Stopped::Failed(message)) if message.contains("far more than it could hold"));
        // Only one byte would be written, but 4 MiB would be decoded.
        assert!(refused(check_ratio(
            &archive.blocks,
            archive.pack_sizes(),
            held,
            10
        )));
        assert_eq!(
            check_ratio(&archive.blocks, archive.pack_sizes(), held, MAX_RATIO),
            Ok(())
        );
        // A header that claims more packed data than the file has gains nothing by it.
        assert!(refused(check_ratio(&archive.blocks, &[u64::MAX], held, 10)));
        assert!(refused(check_ratio(
            &archive.blocks,
            archive.pack_sizes(),
            100,
            MAX_RATIO
        )));
        // Sizes and a ratio at the u64 limit do not overflow.
        assert_eq!(
            check_ratio(&archive.blocks, &[u64::MAX, u64::MAX], u64::MAX, u64::MAX),
            Ok(())
        );
        let listing = list(&reader, bytes.len() as u64, &AtomicBool::new(false)).unwrap();
        assert_eq!((listing.total, listing.links), (1, 1));
    }

    /// LZMA2 is decoded as a stream, not a solid block at a time: megabytes of the block are
    /// written before damage near its end is reached. Decoding on several threads would
    /// read the whole block, which has no dictionary reset after its first chunk, into
    /// memory first, and fail before writing anything.
    #[test]
    fn decodes_lzma2_as_a_stream() {
        let mut seed = 1u32;
        let text: Vec<u8> = (0..4 * 1024 * 1024)
            .map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                b"abcdefgh"[(seed >> 24) as usize % 8]
            })
            .collect();
        let mut bytes = seven_z(vec![(file("a.txt"), Some(&text))]);
        let packed = open(Cursor::new(&bytes[..]))
            .unwrap()
            .archive()
            .pack_sizes()[0];
        bytes[32 + packed as usize - 100] ^= 0x55;
        let mut reader = open(Cursor::new(&bytes[..])).unwrap();
        let listing = list(&reader, bytes.len() as u64, &AtomicBool::new(false)).unwrap();
        let target = folder("stream");
        let mut done = 0;
        let result = extract(
            &mut reader,
            &listing,
            &target,
            &AtomicBool::new(false),
            &mut |now| done = now,
        );
        assert!(result.is_err());
        assert!(done >= 2 * 1024 * 1024, "{done}");
        fs::remove_dir_all(&target).unwrap();
    }

    /// Cancel is heard while an entry that is left out is read past.
    #[test]
    fn stops_on_cancel_while_reading_past_a_link() {
        let payload = vec![7u8; 1024 * 1024];
        let mut link = file("link");
        link.has_windows_attributes = true;
        link.windows_attributes = UNIX_EXTENSION | (0o120_777 << 16);
        let bytes = seven_z(vec![(link, Some(&payload))]);
        let mut reader = open(Cursor::new(&bytes[..])).unwrap();
        let listing = list(&reader, bytes.len() as u64, &AtomicBool::new(false)).unwrap();
        assert!(listing.items.is_empty());
        let target = folder("cancel-skip");
        let result = extract(
            &mut reader,
            &listing,
            &target,
            &AtomicBool::new(true),
            &mut |_| {},
        );
        assert_eq!(result.unwrap_err(), Stopped::Cancelled);
        fs::remove_dir_all(&target).unwrap();
    }

    #[test]
    fn stops_on_cancel() {
        let bytes = seven_z(vec![
            (file("a.txt"), Some(b"a")),
            (file("b.txt"), Some(b"b")),
        ]);
        let mut reader = open(Cursor::new(&bytes[..])).unwrap();
        assert_eq!(
            list(&reader, bytes.len() as u64, &AtomicBool::new(true)).unwrap_err(),
            Stopped::Cancelled
        );
        let listing = list(&reader, bytes.len() as u64, &AtomicBool::new(false)).unwrap();
        let target = folder("cancel");
        let result = extract(
            &mut reader,
            &listing,
            &target,
            &AtomicBool::new(true),
            &mut |_| {},
        );
        assert_eq!(result.unwrap_err(), Stopped::Cancelled);
        assert!(tree(&target).is_empty());
        fs::remove_dir_all(&target).unwrap();
    }
}
