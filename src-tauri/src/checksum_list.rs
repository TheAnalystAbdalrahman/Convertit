//! Reads SHA-256 checksum files (#136), such as those `sha256sum` and many download pages
//! publish: `<hash>  name`, `<hash> *name`, or the BSD form `SHA256 (name) = <hash>`.
//! Windows and Unix line endings, a UTF-8 byte order mark, blank lines and `#` comments are
//! accepted. Hashes are compared without regard to case.

use std::fs;
use std::path::{Path, PathBuf};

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
    if let Some(rest) = line.strip_prefix("SHA256 (") {
        let (name, sha256) = rest.rsplit_once(") = ")?;
        let sha256 = sha256.trim();
        return (is_sha256(sha256) && !name.is_empty()).then(|| Entry {
            sha256: sha256.to_ascii_lowercase(),
            name: name.to_string(),
        });
    }
    let (escaped, line) = match line.strip_prefix('\\') {
        Some(rest) => (true, rest),
        None => (false, line),
    };
    let sha256 = line.get(..64).filter(|hash| is_sha256(hash))?;
    // Two spaces for text mode, space and `*` for binary mode; some tools write one space.
    let rest = line[64..].strip_prefix(' ')?;
    let name = rest
        .strip_prefix(' ')
        .or_else(|| rest.strip_prefix('*'))
        .unwrap_or(rest);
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
        // `lines` leaves the `\r` of a Windows line ending in place.
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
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
/// with `/` or `\` between folders.
pub fn resolve(folder: &Path, name: &str) -> PathBuf {
    let name = name.replace('/', "\\");
    let path = Path::new(&name);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        folder.join(path)
    }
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

/// Reads and parses the checksum file at `path`, which has already passed the local-file
/// policy and the OneDrive check.
pub fn read(path: &Path) -> Result<Parsed, String> {
    let size = fs::symlink_metadata(path)
        .map_err(|_| "The checksum file could not be read.")?
        .len();
    if size > MAX_LIST_BYTES {
        return Err("This file is too large to be a checksum file.".into());
    }
    let bytes = fs::read(path).map_err(|_| "The checksum file could not be read.")?;
    let text = String::from_utf8(bytes)
        .map_err(|_| "This is not a checksum file: it is not plain UTF-8 text.")?;
    Ok(parse(&text))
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
        assert_eq!(display_name("sub/a.iso"), "sub/a.iso");
        assert_eq!(display_name(r"D:\other\b.iso"), "b.iso");
        assert_eq!(display_name("/home/me/c.iso"), "c.iso");
    }
}
