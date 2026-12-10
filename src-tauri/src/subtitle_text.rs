//! Reads an external `.srt` or `.ass` file as text, whatever its encoding (#132,
//! docs/architecture/subtitles.md section 5).
//!
//! The engine is built without iconv, so FFmpeg cannot convert encodings itself. Convertit
//! decodes the file here and hands FFmpeg a UTF-8 copy.

// The burn-in job uses this module in a later PR.
#![cfg_attr(not(test), allow(dead_code))]

use std::fmt;

/// Larger files are refused; real subtitle files are well under 1 MB.
pub const MAX_SUBTITLE_BYTES: usize = 10 * 1024 * 1024;

/// The Windows code pages offered besides Windows' own (Windows-1250 to Windows-1258).
pub const CODE_PAGES: std::ops::RangeInclusive<u32> = 1250..=1258;

/// How a file's text was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf16Le,
    Utf16Be,
    /// A Windows code page, such as 1256 for Arabic.
    CodePage(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    TooLarge,
    /// The bytes are not valid text in this encoding.
    Undecodable(Encoding),
    /// NUL bytes, as in UTF-16, but as many at even offsets as at odd ones.
    UnclearByteOrder,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => f.write_str("This subtitle file is larger than 10 MB."),
            Self::Undecodable(Encoding::CodePage(page)) => write!(
                f,
                "This subtitle file is not text in Windows-{page}. Choose its encoding."
            ),
            Self::Undecodable(_) | Self::UnclearByteOrder => {
                f.write_str("This subtitle file is not readable text.")
            }
        }
    }
}

impl std::error::Error for DecodeError {}

/// Decodes a subtitle file's bytes: a byte-order mark first, then UTF-16 told by its NUL
/// bytes, then UTF-8, and otherwise `code_page`. The text returned has no byte-order mark.
pub fn decode(bytes: &[u8], code_page: u32) -> Result<(String, Encoding), DecodeError> {
    if bytes.len() > MAX_SUBTITLE_BYTES {
        return Err(DecodeError::TooLarge);
    }
    if let Some(rest) = bytes.strip_prefix(b"\xEF\xBB\xBF") {
        return utf8(rest);
    }
    if let Some(rest) = bytes.strip_prefix(b"\xFF\xFE") {
        return utf16(rest, Encoding::Utf16Le);
    }
    if let Some(rest) = bytes.strip_prefix(b"\xFE\xFF") {
        return utf16(rest, Encoding::Utf16Be);
    }
    if bytes.contains(&0) {
        // Each ASCII character, and the timing lines are all ASCII, puts its NUL byte at an
        // odd offset in UTF-16LE and at an even one in UTF-16BE.
        let (even, odd) = bytes.iter().enumerate().filter(|&(_, &b)| b == 0).fold(
            (0usize, 0usize),
            |(even, odd), (i, _)| {
                if i % 2 == 0 {
                    (even + 1, odd)
                } else {
                    (even, odd + 1)
                }
            },
        );
        return match odd.cmp(&even) {
            std::cmp::Ordering::Greater => utf16(bytes, Encoding::Utf16Le),
            std::cmp::Ordering::Less => utf16(bytes, Encoding::Utf16Be),
            std::cmp::Ordering::Equal => Err(DecodeError::UnclearByteOrder),
        };
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok((text.to_string(), Encoding::Utf8));
    }
    let encoding = Encoding::CodePage(code_page);
    code_page_text(bytes, code_page)
        .map(|text| (text, encoding))
        .ok_or(DecodeError::Undecodable(encoding))
}

fn utf8(bytes: &[u8]) -> Result<(String, Encoding), DecodeError> {
    std::str::from_utf8(bytes)
        .map(|text| (text.to_string(), Encoding::Utf8))
        .map_err(|_| DecodeError::Undecodable(Encoding::Utf8))
}

fn utf16(bytes: &[u8], encoding: Encoding) -> Result<(String, Encoding), DecodeError> {
    let (pairs, []) = bytes.as_chunks::<2>() else {
        return Err(DecodeError::Undecodable(encoding));
    };
    let units: Vec<u16> = pairs
        .iter()
        .map(|&pair| match encoding {
            Encoding::Utf16Be => u16::from_be_bytes(pair),
            _ => u16::from_le_bytes(pair),
        })
        .collect();
    // An unpaired surrogate fails here, as it would for a wrong byte order.
    let text = String::from_utf16(&units).map_err(|_| DecodeError::Undecodable(encoding))?;
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(&text).to_string();
    if text.contains('\0') {
        return Err(DecodeError::Undecodable(encoding));
    }
    Ok((text, encoding))
}

/// Windows' own ANSI code page, such as 1256 on Arabic Windows: the default choice.
#[cfg(windows)]
pub fn ansi_code_page() -> u32 {
    // SAFETY: GetACP takes no arguments and only reads a system setting.
    unsafe { windows_sys::Win32::Globalization::GetACP() }
}

#[cfg(not(windows))]
pub fn ansi_code_page() -> u32 {
    1252
}

/// Decodes `bytes` in a Windows code page; `None` when a byte is not defined in it.
#[cfg(windows)]
fn code_page_text(bytes: &[u8], code_page: u32) -> Option<String> {
    use windows_sys::Win32::Globalization::{MB_ERR_INVALID_CHARS, MultiByteToWideChar};
    if bytes.is_empty() {
        return Some(String::new());
    }
    let length = i32::try_from(bytes.len()).ok()?;
    // SAFETY: the input pointer and length describe `bytes`; a null output asks for the
    // length needed.
    let needed = unsafe {
        MultiByteToWideChar(
            code_page,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            length,
            std::ptr::null_mut(),
            0,
        )
    };
    if needed <= 0 {
        return None;
    }
    let mut wide = vec![0u16; usize::try_from(needed).ok()?];
    // SAFETY: `wide` holds exactly `needed` units, as the first call asked for.
    let written = unsafe {
        MultiByteToWideChar(
            code_page,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            length,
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
fn code_page_text(_bytes: &[u8], _code_page: u32) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUE: &str = "1\r\n00:00:01,000 --> 00:00:02,500\r\nمرحبا بالعالم\r\n\r\n";

    fn utf16le(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    fn utf16be(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_be_bytes).collect()
    }

    #[test]
    fn byte_order_marks_decide_first() {
        let mut utf8_bom = b"\xEF\xBB\xBF".to_vec();
        utf8_bom.extend_from_slice(CUE.as_bytes());
        assert_eq!(decode(&utf8_bom, 1252), Ok((CUE.into(), Encoding::Utf8)));
        let le = [b"\xFF\xFE".as_slice(), &utf16le(CUE)].concat();
        assert_eq!(decode(&le, 1252), Ok((CUE.into(), Encoding::Utf16Le)));
        let be = [b"\xFE\xFF".as_slice(), &utf16be(CUE)].concat();
        assert_eq!(decode(&be, 1252), Ok((CUE.into(), Encoding::Utf16Be)));
        // A mark followed by bytes that are not that encoding is refused, not guessed.
        assert_eq!(
            decode(b"\xEF\xBB\xBFcaf\xE9", 1252),
            Err(DecodeError::Undecodable(Encoding::Utf8))
        );
        assert_eq!(
            decode(b"\xFF\xFEa", 1252),
            Err(DecodeError::Undecodable(Encoding::Utf16Le))
        );
    }

    #[test]
    fn utf16_without_a_mark_is_told_by_its_nul_bytes() {
        assert_eq!(
            decode(&utf16le(CUE), 1252),
            Ok((CUE.into(), Encoding::Utf16Le))
        );
        assert_eq!(
            decode(&utf16be(CUE), 1252),
            Ok((CUE.into(), Encoding::Utf16Be))
        );
        // Characters with a zero byte of their own (U+3000, U+4E00, an emoji's second half)
        // are outnumbered by the timing line.
        let cjk = "1\r\n00:00:01,000 --> 00:00:02,000\r\n\u{4E00}\u{3000}\u{1F600}\r\n";
        assert_eq!(
            decode(&utf16le(cjk), 1252),
            Ok((cjk.into(), Encoding::Utf16Le))
        );
        assert_eq!(
            decode(&utf16be(cjk), 1252),
            Ok((cjk.into(), Encoding::Utf16Be))
        );
        // As many NUL bytes on each side: no byte order can be told.
        assert_eq!(
            decode(b"\0a\0\0b\0", 1252),
            Err(DecodeError::UnclearByteOrder)
        );
        // An odd length, or an unpaired surrogate, is not UTF-16.
        assert_eq!(
            decode(b"a\0b\0c", 1252),
            Err(DecodeError::Undecodable(Encoding::Utf16Le))
        );
        assert_eq!(
            decode(&[b'a', 0, b'b', 0, 0x00, 0xD8, b'c', 0], 1252),
            Err(DecodeError::Undecodable(Encoding::Utf16Le))
        );
    }

    #[test]
    fn utf8_without_a_mark_is_kept() {
        assert_eq!(
            decode(CUE.as_bytes(), 1256),
            Ok((CUE.into(), Encoding::Utf8))
        );
        assert_eq!(decode(b"", 1256), Ok((String::new(), Encoding::Utf8)));
    }

    #[cfg(windows)]
    #[test]
    fn other_bytes_are_read_in_the_chosen_code_page() {
        // "مرحبا" in Windows-1256.
        let arabic = b"1\r\n00:00:01,000 --> 00:00:02,000\r\n\xE3\xD1\xCD\xC8\xC7\r\n";
        let (text, encoding) = decode(arabic, 1256).unwrap();
        assert_eq!(encoding, Encoding::CodePage(1256));
        assert!(text.ends_with("مرحبا\r\n"), "{text:?}");
        // The same bytes in Windows-1252 are Latin letters: the choice decides.
        let (latin, _) = decode(arabic, 1252).unwrap();
        assert!(latin.ends_with("ãÑÍÈÇ\r\n"), "{latin:?}");
        // Windows-125x define every byte; a multi-byte code page can still fail, as on a
        // Shift-JIS lead byte with nothing after it.
        assert_eq!(
            decode(b"caf\x82", 932),
            Err(DecodeError::Undecodable(Encoding::CodePage(932)))
        );
        assert!(ansi_code_page() > 0);
    }

    #[test]
    fn large_files_are_refused() {
        assert!(CODE_PAGES.contains(&1256) && !CODE_PAGES.contains(&65001));
        let big = vec![b'a'; MAX_SUBTITLE_BYTES + 1];
        assert_eq!(decode(&big, 1252), Err(DecodeError::TooLarge));
        assert_eq!(
            DecodeError::Undecodable(Encoding::CodePage(1256)).to_string(),
            "This subtitle file is not text in Windows-1256. Choose its encoding."
        );
    }
}
