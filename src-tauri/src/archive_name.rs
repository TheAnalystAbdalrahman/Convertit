//! The names an archive may hold, by Windows' rules (#135).
//!
//! An archive made here, or unpacked here, must unpack on Windows to exactly what it
//! lists. So each part of a name must be one Windows can hold as written, and two names
//! must not be ones Windows treats as the same.

/// Says why Windows could not hold `part` as one file or folder name, if it could not.
pub(crate) fn check_part(part: &str) -> Result<(), &'static str> {
    if part.contains(':') {
        return Err("names a drive or a stream (\":\")");
    }
    if part
        .chars()
        .any(|c| c < ' ' || matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
    {
        return Err("holds characters Windows does not allow in names");
    }
    if part.ends_with(['.', ' ']) {
        return Err("ends with a dot or a space, which Windows drops");
    }
    if part.encode_utf16().count() > 255 {
        return Err("has a name longer than Windows allows");
    }
    if reserved(part) {
        return Err("uses a name Windows keeps for devices");
    }
    Ok(())
}

/// Whether Windows keeps `part` for a device, with or without an extension.
fn reserved(part: &str) -> bool {
    let stem = part
        .split('.')
        .next()
        .unwrap_or(part)
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let mut chars = stem.chars();
    let prefix: String = chars.by_ref().take(3).collect();
    let digit = chars.next();
    (prefix == "COM" || prefix == "LPT")
        && matches!(digit, Some('0'..='9' | '¹' | '²' | '³'))
        && chars.next().is_none()
}

/// The key Windows compares a name by: each UTF-16 unit put in upper case by the system's
/// own table, as NTFS looks names up, one unit for one unit. So U+1F80 becomes U+1F88,
/// while `ß`, `ς`, dotless `ı` and long `ſ` stay themselves: NTFS keeps `ς.txt` and
/// `σ.txt`, or `ı.txt` and `I.txt`, as two files.
#[cfg(windows)]
pub(crate) fn fold(name: &str) -> String {
    use windows_sys::Wdk::System::SystemServices::RtlUpcaseUnicodeChar;
    let units: Vec<u16> = name
        .encode_utf16()
        // SAFETY: RtlUpcaseUnicodeChar only maps the value.
        .map(|unit| unsafe { RtlUpcaseUnicodeChar(unit) })
        .collect();
    // Surrogates map to themselves, so pairs stay whole.
    String::from_utf16_lossy(&units)
}

/// The key Windows compares a name by, as near as Unicode's single upper-case forms give.
#[cfg(not(windows))]
pub(crate) fn fold(name: &str) -> String {
    name.chars()
        .map(|c| {
            let mut upper = c.to_uppercase();
            match (upper.next(), upper.next()) {
                (Some(one), None) => one,
                _ => c,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_names_and_dropped_endings_are_refused() {
        for part in [
            "CON",
            "con.txt",
            "Nul.tar.gz",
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
            "q?.txt",
            "a:b",
            "bell\u{7}",
        ] {
            assert!(check_part(part).is_err(), "{part}");
        }
        assert!(check_part(&"x".repeat(256)).is_err());
        for part in [
            "CONSOLE.txt",
            "com10",
            "nul_x",
            "LPT",
            ".hidden",
            "x".repeat(255).as_str(),
        ] {
            assert_eq!(check_part(part), Ok(()), "{part}");
        }
    }

    #[test]
    fn names_fold_as_windows_compares_them() {
        assert_eq!(fold("Read.txt"), fold("READ.TXT"));
        assert_eq!(fold("Été"), fold("éTÉ"));
        // Rust's upper case of these is two characters; Windows' is one, the same for both.
        assert_eq!(fold("\u{1F80}"), fold("\u{1F88}"));
        assert_eq!(fold("😀a"), fold("😀A"));
        // ß has no single upper-case form, so it stays itself, as on NTFS.
        assert_ne!(fold("ß"), fold("SS"));
    }

    /// `fold` agrees with the file system itself on which names are one file.
    #[cfg(windows)]
    #[test]
    fn names_fold_as_ntfs_finds_them() {
        let dir = std::env::temp_dir().join(format!("convertit-fold-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        for (one, other) in [
            ("a", "A"),
            ("é", "É"),
            ("\u{1F80}", "\u{1F88}"),
            ("σ", "ς"),
            ("ß", "SS"),
            ("ı", "I"),
            ("ſ", "S"),
            ("ǅ", "Ǆ"),
            ("ﬀ", "FF"),
        ] {
            let first = dir.join(format!("{one}.txt"));
            std::fs::write(&first, "x").unwrap();
            let second = std::fs::File::create_new(dir.join(format!("{other}.txt")));
            let same_file =
                matches!(&second, Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists);
            assert_eq!(
                fold(&format!("{one}.txt")) == fold(&format!("{other}.txt")),
                same_file,
                "{one} and {other}"
            );
            drop(second);
            for name in [one, other] {
                let _ = std::fs::remove_file(dir.join(format!("{name}.txt")));
            }
        }
        std::fs::remove_dir(&dir).unwrap();
    }
}
