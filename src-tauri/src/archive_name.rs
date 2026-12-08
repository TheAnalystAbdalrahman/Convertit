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

/// The key Windows compares a name by: each character in upper case, as NTFS's table does
/// for characters with a single upper-case form. `σ` and `ς` both become `Σ`.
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
        assert_eq!(fold("σ.txt"), fold("ς.txt"));
        assert_eq!(fold("Été"), fold("éTÉ"));
        // ß has no single upper-case form, so it stays itself, as on NTFS.
        assert_ne!(fold("ß"), fold("SS"));
    }
}
