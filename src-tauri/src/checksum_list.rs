//! Reads SHA-256 checksum files (#136), such as those `sha256sum` and many download pages
//! publish: `<hash>  name`, `<hash> *name`, or the BSD form `SHA256 (name) = <hash>`.
//! Windows and Unix line endings, a UTF-8 byte order mark, blank lines and `#` comments are
//! accepted. Hashes are compared without regard to case.

use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// The largest checksum file read, so a wrong choice of file is refused quickly.
pub const MAX_LIST_BYTES: u64 = 4 << 20;

/// One listed file: its expected SHA-256 in lowercase hex, and its name as written.
#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    pub sha256: String,
    pub name: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Parsed {
    pub entries: Vec<Entry>,
    /// Lines that are neither blank, a comment nor a SHA-256 entry.
    pub unreadable: usize,
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// `sha256sum` writes a line that starts with `\` when the name holds a backslash or a line
/// break, and escapes those as `\\` and `\n`.
fn unescape(name: &str) -> Option<String> {
    let mut out = String::with_capacity(name.len());
    let mut chars = name.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            '\\' => out.push('\\'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            _ => return None,
        }
    }
    Some(out)
}

fn parse_line(line: &str) -> Option<Entry> {
    // The escape mark comes first in both forms, as `sha256sum` and `sha256sum --tag` write it.
    let (escaped, line) = match line.strip_prefix('\\') {
        Some(rest) => (true, rest),
        None => (false, line),
    };
    let (sha256, name) = if let Some(rest) = line.strip_prefix("SHA256 (") {
        let (name, sha256) = rest.trim_end().rsplit_once(") = ")?;
        (sha256.trim(), name)
    } else {
        let sha256 = line.get(..64)?;
        // Two spaces for text mode, space and `*` for binary mode; some tools write one space.
        let rest = line[64..].strip_prefix(' ')?;
        let name = rest
            .strip_prefix(' ')
            .or_else(|| rest.strip_prefix('*'))
            .unwrap_or(rest);
        (sha256, name)
    };
    if !is_sha256(sha256) {
        return None;
    }
    let name = if escaped {
        unescape(name)?
    } else {
        name.to_string()
    };
    (!name.is_empty()).then(|| Entry {
        sha256: sha256.to_ascii_lowercase(),
        name,
    })
}

/// Reads every entry of a checksum file's text.
pub fn parse(text: &str) -> Parsed {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut parsed = Parsed::default();
    for line in text.lines() {
        // `lines` leaves the `\r` of a Windows line ending in place. Spaces before the hash
        // go, but a name keeps every character it has.
        let line = line.strip_suffix('\r').unwrap_or(line).trim_start();
        if line.trim_end().is_empty() || line.starts_with('#') {
            continue;
        }
        match parse_line(line) {
            Some(entry) => parsed.entries.push(entry),
            None => parsed.unreadable += 1,
        }
    }
    parsed
}

/// Where a listed name points: relative names are relative to the checksum file's folder,
/// with `/` or `\` between folders. `.` and `..` are resolved by name, as Windows does, so
/// the result is a plain path that the local-drive policy can check.
pub fn resolve(folder: &Path, name: &str) -> PathBuf {
    let joined = folder.join(name.replace('/', "\\"));
    let mut plain = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::CurDir => {}
            // Never above the root: `C:\..` is `C:\`.
            Component::ParentDir => {
                if matches!(plain.components().next_back(), Some(Component::Normal(_))) {
                    plain.pop();
                }
            }
            other => plain.push(other),
        }
    }
    plain
}

/// What a page may show for a listed name: as written when relative, the file name alone
/// when the file names a full path.
pub fn display_name(name: &str) -> String {
    let unified = name.replace('/', "\\");
    let path = Path::new(&unified);
    if path.is_absolute() || path.has_root() {
        path.file_name().map_or_else(
            || name.to_string(),
            |file| file.to_string_lossy().into_owned(),
        )
    } else {
        name.to_string()
    }
}

/// Reads and parses an opened checksum file, at most [`MAX_LIST_BYTES`] of it.
pub fn read(file: impl Read) -> Result<Parsed, String> {
    let mut bytes = Vec::new();
    file.take(MAX_LIST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "The checksum file could not be read.")?;
    if bytes.len() as u64 > MAX_LIST_BYTES {
        return Err("This file is too large to be a checksum file.".into());
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| "This is not a checksum file: it is not plain UTF-8 text.")?;
    Ok(parse(&text))
}

/// How a checksum file names `path`: relative to `folder` when inside it, else in full,
/// with `/` between folders either way. `None` when the name is not valid Unicode, which
/// a Windows name can be and a UTF-8 checksum file cannot hold.
fn listed_name(folder: &Path, path: &Path) -> Option<String> {
    let shown = path.strip_prefix(folder).unwrap_or(path);
    Some(shown.to_str()?.replace('\\', "/"))
}

/// The text of a checksum file saved in `folder`, in the `sha256sum` form that [`parse`]
/// and other tools read: `<hash>  name`, one file per line. `None` if a name can't be
/// written exactly, so a list never names a file other than the one it was made from.
pub fn list_text<'a>(
    folder: &Path,
    files: impl IntoIterator<Item = (&'a Path, &'a str)>,
) -> Option<String> {
    let mut text = String::new();
    for (path, sha256) in files {
        let name = listed_name(folder, path)?;
        // `sha256sum` marks a name holding a backslash or line break, and escapes those.
        if name.contains(['\\', '\n', '\r']) {
            let escaped = name
                .replace('\\', "\\\\")
                .replace('\n', "\\n")
                .replace('\r', "\\r");
            text.push_str(&format!("\\{sha256}  {escaped}\n"));
        } else {
            text.push_str(&format!("{sha256}  {name}\n"));
        }
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    fn entry(sha256: &str, name: &str) -> Entry {
        Entry {
            sha256: sha256.into(),
            name: name.into(),
        }
    }

    #[test]
    fn reads_text_and_binary_lines_with_either_line_ending() {
        for newline in ["\n", "\r\n"] {
            let text = format!(
                "{ABC}  abc.txt{newline}{}  *empty file.bin{newline}{EMPTY} *sub/ü 音.txt{newline}",
                EMPTY.to_uppercase()
            );
            let parsed = parse(&text);
            assert_eq!(
                parsed.entries,
                [
                    entry(ABC, "abc.txt"),
                    entry(EMPTY, "*empty file.bin"),
                    entry(EMPTY, "sub/ü 音.txt"),
                ]
            );
            assert_eq!(parsed.unreadable, 0);
        }
    }

    /// `sha256sum --tag` on a name with a backslash.
    #[test]
    fn reads_escaped_bsd_lines() {
        let parsed = parse(&format!("\\SHA256 (sub\\\\abc.txt) = {ABC}\r\n"));
        assert_eq!(parsed.entries, [entry(ABC, r"sub\abc.txt")]);
        assert_eq!(parsed.unreadable, 0);
        assert_eq!(parse(&format!("\\SHA256 (bad\\q) = {ABC}\n")).unreadable, 1);
    }

    #[test]
    fn reads_the_bsd_form_a_bom_comments_and_surrounding_spaces() {
        let text = format!(
            "\u{feff}# made by a tool\r\n\r\n  SHA256 (a (1).txt) = {}  \r\n {ABC} one space.txt\n",
            ABC.to_uppercase()
        );
        assert_eq!(
            parse(&text).entries,
            [entry(ABC, "a (1).txt"), entry(ABC, "one space.txt")]
        );
    }

    #[test]
    fn a_name_keeps_characters_at_its_end() {
        let text = format!("{ABC}  report\u{a0}\r\n{ABC}  tab\t\n");
        assert_eq!(
            parse(&text).entries,
            [entry(ABC, "report\u{a0}"), entry(ABC, "tab\t")]
        );
    }

    #[test]
    fn a_file_larger_than_a_checksum_file_is_refused() {
        let big = vec![b'#'; MAX_LIST_BYTES as usize + 1];
        assert!(read(&big[..]).unwrap_err().contains("too large"));
        assert_eq!(read(&big[1..]).unwrap(), Parsed::default());
    }

    #[test]
    fn escaped_names_and_unreadable_lines() {
        let text = format!(
            "\\{ABC}  back\\\\slash\\nline\nMD5 (a) = 0cc175b9c0f1b6a831c399e269772661\n{}  short\n{ABC}\n{ABC}x  name\n\\{ABC}  bad\\q\n",
            &ABC[1..]
        );
        let parsed = parse(&text);
        assert_eq!(parsed.entries, [entry(ABC, "back\\slash\nline")]);
        assert_eq!(parsed.unreadable, 5);
    }

    #[cfg(windows)]
    #[test]
    fn a_saved_list_names_files_next_to_it_and_reads_back_the_same() {
        let folder = Path::new(r"C:\Downloads");
        let files = [
            (Path::new(r"C:\Downloads\abc.txt"), ABC),
            (Path::new(r"C:\Downloads\sub\ü 音.iso"), EMPTY),
            (Path::new(r"D:\elsewhere\b.bin"), ABC),
        ];
        let text = list_text(folder, files).unwrap();
        assert_eq!(
            text,
            format!("{ABC}  abc.txt\n{EMPTY}  sub/ü 音.iso\n{ABC}  D:/elsewhere/b.bin\n")
        );
        let parsed = parse(&text);
        assert_eq!(parsed.unreadable, 0);
        for ((path, sha256), entry) in files.iter().zip(&parsed.entries) {
            assert_eq!(resolve(folder, &entry.name), *path);
            assert_eq!(entry.sha256, *sha256);
        }
        // A line break in a name is escaped the way `sha256sum` does, and read back.
        let odd = Path::new("C:\\Downloads\\two\nlines.txt");
        let text = list_text(folder, [(odd, ABC)]).unwrap();
        assert_eq!(text, format!("\\{ABC}  two\\nlines.txt\n"));
        assert_eq!(resolve(folder, &parse(&text).entries[0].name), odd);
    }

    #[cfg(windows)]
    #[test]
    fn names_resolve_next_to_the_checksum_file_unless_absolute() {
        let folder = Path::new(r"C:\Downloads");
        assert_eq!(
            resolve(folder, "sub/a.iso"),
            PathBuf::from(r"C:\Downloads\sub\a.iso")
        );
        assert_eq!(
            resolve(folder, r"D:\other\b.iso"),
            PathBuf::from(r"D:\other\b.iso")
        );
        assert_eq!(resolve(folder, "C:/x/c.iso"), PathBuf::from(r"C:\x\c.iso"));
        assert_eq!(
            resolve(Path::new(r"C:\Downloads\sums"), r"..\image.iso"),
            PathBuf::from(r"C:\Downloads\image.iso")
        );
        assert_eq!(
            resolve(folder, "./a/../../../b.iso"),
            PathBuf::from(r"C:\b.iso")
        );
        // Kept as written, for the local-drive policy to refuse without touching the network.
        assert_eq!(
            resolve(folder, r"\\server\share\d.iso"),
            PathBuf::from(r"\\server\share\d.iso")
        );
        assert_eq!(display_name("sub/a.iso"), "sub/a.iso");
        assert_eq!(display_name(r"D:\other\b.iso"), "b.iso");
        assert_eq!(display_name("/home/me/c.iso"), "c.iso");
    }
}
