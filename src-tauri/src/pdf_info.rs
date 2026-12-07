//! Reads a PDF's page count with the verified qpdf engine (#9).
//!
//! qpdf runs through the bounded runner in `engine_process`, with a fixed argument vector:
//! `--show-npages` and the file's absolute path. Stdin is closed, and the run has a time
//! limit and output caps. Nothing here writes anything; qpdf only reads the file.
//!
//! # How a result is classified
//!
//! - Exit 0: the page count qpdf printed.
//! - Exit 3: qpdf succeeded with warnings, as when it rebuilt a damaged cross-reference
//!   table. The page count is kept and marked as repaired.
//! - Exit 2: an error, told apart by the last message qpdf printed: a password is needed,
//!   the file uses encryption qpdf does not support, the file could not be opened, or it is
//!   not a PDF at all. Anything else is a damaged PDF.
//! - Any other exit, or output that is not a page count, is an engine failure.
//!
//! The wording matched here is that of the pinned qpdf version. A test runs the real engine
//! against generated files for each class when `CONVERTIT_PDF_ENGINE_DIR` is set.
//!
//! # Paths
//!
//! qpdf opens files by their plain path, without Windows' long-path support: it cannot open a
//! verbatim path (`\\?\C:\...`), and fails on any path of 260 characters or more. Verbatim
//! drive paths are therefore passed in their plain form, and a path that is still too long is
//! refused with its own error before qpdf runs.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::Duration;

use serde::Serialize;

use crate::engine_locator;
use crate::engine_process::{self, Limits, NoWatch, RunError, Watch};
use crate::pdf_engine::PdfEngine;

/// How long reading one page count may take. qpdf counts 20,000 pages in well under a second.
pub const PAGE_COUNT_TIMEOUT: Duration = Duration::from_secs(30);
const LIMITS: Limits = Limits {
    timeout: PAGE_COUNT_TIMEOUT,
    max_stdout: 64,
    max_stderr: 64 * 1024,
};

/// qpdf fails on a path this long or longer, in UTF-16 units (Windows' `MAX_PATH`).
const MAX_ENGINE_PATH: usize = 260;

/// What qpdf reported about a readable PDF.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfInfo {
    pub pages: u32,
    /// qpdf had to repair the file, such as a damaged cross-reference table, to read it.
    pub repaired: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PdfError {
    /// The path is not an absolute path on a local drive.
    NotLocal,
    /// The path is too long for qpdf to open.
    PathTooLong,
    /// A name in the path would mean something else without the verbatim prefix: it ends in
    /// a dot or a space, or it is a device name such as `NUL`.
    UnsupportedName,
    /// The PDF needs a password to open.
    PasswordRequired,
    /// The PDF uses a security handler or encryption revision qpdf does not support.
    UnsupportedEncryption,
    /// The file could not be opened, for example because it no longer exists.
    Unreadable,
    /// The file has no PDF header and qpdf could not recover anything.
    NotPdf,
    /// The file is a PDF, but qpdf could not read it, even with repairs.
    Damaged,
    /// qpdf exited with a status it does not document, or printed no page count.
    EngineFailed(Option<i32>),
    /// qpdf could not be run, or did not finish in time.
    Run(RunError),
}

impl fmt::Display for PdfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotLocal => f.write_str("Only files on a local drive can be read."),
            Self::PathTooLong => f.write_str(
                "This file's path is too long for the PDF engine. Move it to a folder with a shorter path.",
            ),
            Self::UnsupportedName => f.write_str(
                "The PDF engine cannot open this file because its name, or a folder's name, ends in a dot or a space, holds a character Windows does not allow, or is reserved by Windows. Rename it and try again.",
            ),
            Self::PasswordRequired => {
                f.write_str("This PDF is protected by a password, so Convertit cannot open it.")
            }
            Self::UnsupportedEncryption => {
                f.write_str("This PDF uses a kind of encryption Convertit cannot open.")
            }
            Self::Unreadable => f.write_str(
                "This file could not be opened. It may have been moved, deleted or locked.",
            ),
            Self::NotPdf => f.write_str("This file is not a PDF."),
            Self::Damaged => f.write_str("This PDF is damaged and could not be read."),
            Self::EngineFailed(_) => f.write_str("The PDF engine failed to read this file."),
            Self::Run(RunError::TimedOut) => {
                f.write_str("The PDF engine took too long and was stopped.")
            }
            Self::Run(RunError::Spawn(io::ErrorKind::NotFound)) => {
                f.write_str("The PDF engine is missing.")
            }
            Self::Run(RunError::OutputTooLarge) => {
                f.write_str("The PDF engine returned too much output and was stopped.")
            }
            Self::Run(_) => f.write_str("The PDF engine could not be run."),
        }
    }
}

impl std::error::Error for PdfError {}

/// Windows' reserved device names, without the `COM`/`LPT` ones that [`is_device_name`]
/// checks by pattern.
const DEVICE_NAMES: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];

/// Whether `stem`, a name without its extension, names a device in a plain path.
fn is_device_name(stem: &str) -> bool {
    let upper = stem.to_uppercase();
    if DEVICE_NAMES.contains(&upper.as_str()) {
        return true;
    }
    ["COM", "LPT"].iter().any(|port| {
        upper.strip_prefix(port).is_some_and(|rest| {
            let mut chars = rest.chars();
            matches!(
                (chars.next(), chars.next()),
                (Some('0'..='9' | '¹' | '²' | '³'), None)
            )
        })
    })
}

/// Whether a plain path still names `name` itself. Windows strips trailing dots and spaces
/// from plain path components and reads device names, with or without an extension, as
/// devices; a verbatim path does neither. Such a name is refused rather than changed. So is a
/// name holding a character Windows does not allow in names, such as `/`, which a verbatim
/// component keeps but a plain path reads as a separator.
fn keeps_its_meaning(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ');
    let forbidden =
        |c: char| c < ' ' || matches!(c, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*');
    !name.ends_with(['.', ' ']) && !name.contains(forbidden) && !is_device_name(stem)
}

/// The form of `path` qpdf can open: a local drive path, verbatim prefix removed, shorter
/// than [`MAX_ENGINE_PATH`]. It starts with a drive letter, never with `-` or `@`, so qpdf
/// cannot read it as an option or an argument file. It names the same file as `path`: names
/// that a plain path would change are refused.
pub fn engine_path(path: &Path) -> Result<PathBuf, PdfError> {
    if !engine_locator::is_local_drive_path(path) {
        return Err(PdfError::NotLocal);
    }
    let mut plain = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                    plain.push(format!("{}:\\", char::from(letter)));
                }
                _ => return Err(PdfError::NotLocal),
            },
            Component::RootDir => {}
            Component::Normal(name) if keeps_its_meaning(name) => plain.push(name),
            Component::Normal(_) => return Err(PdfError::UnsupportedName),
            _ => return Err(PdfError::NotLocal),
        }
    }
    if plain.as_os_str().encode_wide().count() >= MAX_ENGINE_PATH {
        return Err(PdfError::PathTooLong);
    }
    Ok(plain)
}

/// The fixed argument vector for reading `path`'s page count.
pub fn page_count_args(path: &Path) -> Result<Vec<OsString>, PdfError> {
    Ok(vec![
        "--show-npages".into(),
        engine_path(path)?.into_os_string(),
    ])
}

/// Reads `path`'s page count with `engine`.
pub fn page_count(engine: &PdfEngine, path: &Path) -> Result<PdfInfo, PdfError> {
    page_count_watched(engine, path, &mut NoWatch)
}

/// [`page_count`], stopped early when `watch` says the job was cancelled.
pub fn page_count_watched(
    engine: &PdfEngine,
    path: &Path,
    watch: &mut dyn Watch,
) -> Result<PdfInfo, PdfError> {
    let args = page_count_args(path)?;
    let output = engine_process::run_engine_watched(&engine.qpdf(), &args, &LIMITS, watch)
        .map_err(PdfError::Run)?;
    classify(output.status.code(), &output.stdout, &output.stderr)
}

/// Turns qpdf's exit code and output into a result. See the module documentation.
pub fn classify(code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> Result<PdfInfo, PdfError> {
    let pages = || {
        std::str::from_utf8(stdout)
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
            .ok_or(PdfError::EngineFailed(code))
    };
    match code {
        Some(0) => Ok(PdfInfo {
            pages: pages()?,
            repaired: false,
        }),
        Some(3) => Ok(PdfInfo {
            pages: pages()?,
            repaired: true,
        }),
        Some(2) => Err(classify_error(&String::from_utf8_lossy(stderr))),
        other => Err(PdfError::EngineFailed(other)),
    }
}

/// Splits one qpdf message line, `<tag>: <where>: <message>`, into where and message. Where
/// is the file's path, sometimes followed by a context such as `(encryption dictionary,
/// offset 266)`. A Windows path cannot hold `": "`, so the first one after the tag ends it,
/// and a file name never reaches the message, whatever it is called.
fn message_of<'a>(line: &'a str, tag: &str) -> Option<(&'a str, &'a str)> {
    line.trim_end().strip_prefix(tag)?.split_once(": ")
}

/// Classifies qpdf's error output for exit 2 by its last message, and by any warning that
/// the file has no PDF header.
fn classify_error(stderr: &str) -> PdfError {
    let last = stderr.lines().rev().find(|line| !line.trim().is_empty());
    let Some((place, message)) = last.and_then(|line| message_of(line, "qpdf: ")) else {
        return PdfError::EngineFailed(Some(2));
    };
    if place.starts_with("open ") {
        return PdfError::Unreadable;
    }
    if message == "invalid password" {
        return PdfError::PasswordRequired;
    }
    // "unsupported encryption filter", "Unsupported /R or /V in encryption dictionary; ..."
    // and "unknown encryption filter for streams (...)". A dictionary that is merely
    // incomplete, "some encryption dictionary parameters are missing ...", is damage.
    let lower = message.to_ascii_lowercase();
    if (lower.starts_with("unsupported ") && lower.contains("encryption"))
        || lower.starts_with("unknown encryption filter")
    {
        return PdfError::UnsupportedEncryption;
    }
    let no_header = stderr.lines().any(|line| {
        message_of(line, "WARNING: ").is_some_and(|(_, message)| message == "can't find PDF header")
    });
    if no_header {
        PdfError::NotPdf
    } else {
        PdfError::Damaged
    }
}

/// Small PDFs for tests, built byte by byte.
#[cfg(test)]
pub mod test_pdf {
    use std::ffi::OsString;
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use crate::engine_process::{self, Limits};
    use crate::pdf_engine::{self, PdfEngine};

    /// A fresh directory created exclusively by this test run, its name holding `tag` and
    /// non-ASCII letters; removed on drop.
    pub struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new(tag: &str) -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let base = std::env::temp_dir();
            loop {
                let n = NEXT.fetch_add(1, Ordering::Relaxed);
                let dir = base.join(format!(
                    "convertit-pdf-{tag}-test-{}-{n}-ü 音",
                    std::process::id()
                ));
                match fs::create_dir(&dir) {
                    Ok(()) => return Self(dir),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("temp dir: {error}"),
                }
            }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// The verified development engine, when `CONVERTIT_PDF_ENGINE_DIR` is set.
    pub fn engine() -> Option<PdfEngine> {
        let Some(dir) = std::env::var_os(pdf_engine::PDF_ENGINE_DIR_VAR).filter(|v| !v.is_empty())
        else {
            eprintln!("skipped: {} is not set", pdf_engine::PDF_ENGINE_DIR_VAR);
            return None;
        };
        let candidates = pdf_engine::candidate_dirs(|| None, Some(dir)).unwrap();
        let (version, pins) = pdf_engine::pins().unwrap();
        Some(pdf_engine::locate_in(&candidates, &version, &pins).unwrap())
    }

    /// Each page's width and rotation in `path`, in page order, read with qpdf's JSON.
    pub fn pages_of(engine: &PdfEngine, path: &Path) -> Vec<(f64, i64)> {
        let args: Vec<OsString> = vec![
            "--json".into(),
            "--json-key=pages".into(),
            "--json-key=qpdf".into(),
            super::engine_path(path).unwrap().into(),
        ];
        let limits = Limits {
            timeout: Duration::from_secs(30),
            max_stdout: 16 * 1024 * 1024,
            max_stderr: 1024 * 1024,
        };
        let output = engine_process::run_engine(&engine.qpdf(), &args, &limits).unwrap();
        assert!(matches!(output.status.code(), Some(0 | 3)), "{output:?}");
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let objects = &json["qpdf"][1];
        json["pages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|page| {
                let key = format!("obj:{}", page["object"].as_str().unwrap());
                let value = &objects[&key]["value"];
                let width = value["/MediaBox"][2].as_f64().unwrap();
                (width, value["/Rotate"].as_i64().unwrap_or(0))
            })
            .collect()
    }

    /// A PDF with `pages` empty pages. Without `xref`, the cross-reference table is left out,
    /// so a reader must rebuild it.
    pub fn build(pages: usize, xref: bool) -> Vec<u8> {
        assemble(&page_objects(&vec![(200, 0); pages]), xref, "")
    }

    /// A PDF with one page per `(width, rotation)`, so tests can tell pages apart.
    pub fn sized(pages: &[(u32, u32)]) -> Vec<u8> {
        assemble(&page_objects(pages), true, "")
    }

    /// A one-page PDF whose trailer names `encrypt` as its encryption dictionary.
    pub fn with_encryption(encrypt: &str) -> Vec<u8> {
        let mut objects = page_objects(&[(200, 0)]);
        objects.push(encrypt.to_string());
        let trailer = format!(
            "/Encrypt {} 0 R /ID [<00112233445566778899aabbccddeeff> <00112233445566778899aabbccddeeff>]",
            objects.len()
        );
        assemble(&objects, true, &trailer)
    }

    fn page_objects(pages: &[(u32, u32)]) -> Vec<String> {
        let mut objects = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string()];
        let kids: Vec<String> = (0..pages.len()).map(|i| format!("{} 0 R", 3 + i)).collect();
        objects.push(format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            pages.len()
        ));
        for (width, rotation) in pages {
            objects.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} 200] /Rotate {rotation} /Resources << >> >>"
            ));
        }
        objects
    }

    /// A PDF with one page per `(width, rotation)`, each drawing many lines of text from an
    /// uncompressed content stream, so a lossless rewrite has something to compress.
    pub fn with_text(pages: &[(u32, u32)]) -> Vec<u8> {
        let mut objects = page_objects(pages);
        let font = objects.len() + pages.len() + 1;
        for (index, page) in objects.iter_mut().skip(2).enumerate() {
            let contents = 3 + pages.len() + index;
            *page = page.replace(
                "/Resources << >>",
                &format!("/Resources << /Font << /F1 {font} 0 R >> >> /Contents {contents} 0 R"),
            );
        }
        for index in 0..pages.len() {
            let text: String = (0..150)
                .map(|line| {
                    format!(
                        "BT /F1 9 Tf 10 {} Td (Page {} line {line}: the same words again) Tj ET\n",
                        10 + line,
                        index + 1
                    )
                })
                .collect();
            objects.push(format!(
                "<< /Length {} >>\nstream\n{text}endstream",
                text.len()
            ));
        }
        objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
        assemble(&objects, true, "")
    }

    /// A one-page PDF with a signature field, holding a signature when `signed`, and shown
    /// on the page as a widget when `widget`.
    pub fn signed(signed: bool, widget: bool) -> Vec<u8> {
        let value = if signed { " /V 5 0 R" } else { "" };
        let annots = if widget { " /Annots [4 0 R]" } else { "" };
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] /SigFlags 3 >> >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << >>{annots} >>"
            ),
            format!(
                "<< /Type /Annot /Subtype /Widget /FT /Sig /T (Signature1) /Rect [0 0 0 0] /P 3 0 R{value} >>"
            ),
        ];
        if signed {
            objects.push("<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached /ByteRange [0 0 0 0] /Contents <00> >>".into());
        }
        assemble(&objects, true, "")
    }

    /// A PDF holding `objects`, numbered from 1; the first must be the catalog.
    pub fn of_objects(objects: &[String]) -> Vec<u8> {
        assemble(objects, true, "")
    }

    fn assemble(objects: &[String], xref: bool, trailer: &str) -> Vec<u8> {
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (index, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", index + 1).as_bytes());
        }
        let start = out.len();
        if xref {
            out.extend_from_slice(
                format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
            );
            for offset in offsets {
                out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
            }
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R {trailer} >>\nstartxref\n{start}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::test_pdf::TempDir;
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    #[test]
    fn arguments_are_fixed_and_need_a_local_drive_path() {
        let path = Path::new(r"C:\docs\-report @1.pdf");
        assert_eq!(
            page_count_args(path).unwrap(),
            vec![OsString::from("--show-npages"), path.as_os_str().to_owned()]
        );
        for bad in [
            "-report.pdf",
            r"C:report.pdf",
            r"\\server\share\a.pdf",
            r"\\?\UNC\server\share\a.pdf",
            r"C:\docs\..\a.pdf",
        ] {
            assert_eq!(
                page_count_args(Path::new(bad)),
                Err(PdfError::NotLocal),
                "{bad}"
            );
        }
    }

    #[test]
    fn verbatim_paths_are_passed_plain_and_long_ones_refused() {
        assert_eq!(
            engine_path(Path::new(r"\\?\D:\Docs ü\a.pdf")),
            Ok(PathBuf::from(r"D:\Docs ü\a.pdf"))
        );
        // 3 + 250 + 6 = 259 units: the longest path qpdf opens.
        let longest = format!(r"C:\{}\a.pdf", "d".repeat(250));
        assert_eq!(
            engine_path(Path::new(&longest)),
            Ok(PathBuf::from(&longest))
        );
        let too_long = format!(r"\\?\C:\{}\a.pdf", "d".repeat(252));
        assert_eq!(
            engine_path(Path::new(&too_long)),
            Err(PdfError::PathTooLong)
        );
    }

    #[test]
    fn names_a_plain_path_would_change_are_refused() {
        for bad in [
            r"\\?\C:\docs\report.pdf.",
            r"\\?\C:\docs\report.pdf ",
            r"\\?\C:\docs.\report.pdf",
            r"\\?\C:\docs \report.pdf",
            r"\\?\C:\docs\NUL",
            r"\\?\C:\docs\nul.pdf",
            r"\\?\C:\docs\Con .pdf",
            r"\\?\C:\aux\report.pdf",
            r"\\?\C:\docs\com1.pdf",
            r"\\?\C:\docs\LPT9.pdf",
            r"\\?\C:\docs\com¹.pdf",
            r"\\?\C:\docs\conout$.pdf",
            r"\\?\C:\docs/three.pdf",
            r"\\?\C:\docs\a/../b.pdf",
            r"\\?\C:\docs\a?.pdf",
            r"\\?\C:\docs\a*.pdf",
            r"\\?\C:\docs\a|b.pdf",
            r"\\?\C:\docs\a<b>.pdf",
            "\\\\?\\C:\\docs\\a\"b.pdf",
            "\\\\?\\C:\\docs\\tab\there.pdf",
        ] {
            assert_eq!(
                engine_path(Path::new(bad)),
                Err(PdfError::UnsupportedName),
                "{bad}"
            );
        }
        for good in [
            r"C:\docs\.hidden.pdf",
            r"C:\docs\console.pdf",
            r"C:\docs\com10.pdf",
            r"C:\docs\lpt.pdf",
            r"C:\docs\a. b.pdf",
            r"C:\docs\nulled\x.pdf",
        ] {
            assert_eq!(
                engine_path(Path::new(good)),
                Ok(PathBuf::from(good)),
                "{good}"
            );
        }
    }

    #[test]
    fn page_counts_and_repairs_are_read() {
        assert_eq!(
            classify(Some(0), b"12\r\n", b""),
            Ok(PdfInfo {
                pages: 12,
                repaired: false
            })
        );
        let warnings =
            b"WARNING: C:\\a.pdf: file is damaged\nqpdf: operation succeeded with warnings\n";
        assert_eq!(
            classify(Some(3), b"2\n", warnings),
            Ok(PdfInfo {
                pages: 2,
                repaired: true
            })
        );
    }

    #[test]
    fn missing_or_odd_output_is_an_engine_failure() {
        for (code, stdout) in [
            (Some(0), &b""[..]),
            (Some(0), b"two"),
            (Some(0), b"-1"),
            (Some(3), b""),
            (Some(1), b"3"),
            (None, b"3"),
        ] {
            assert_eq!(
                classify(code, stdout, b""),
                Err(PdfError::EngineFailed(code)),
                "{code:?} {stdout:?}"
            );
        }
        assert_eq!(
            classify(Some(2), b"", b""),
            Err(PdfError::EngineFailed(Some(2)))
        );
    }

    #[test]
    fn errors_are_told_apart_by_the_message_after_the_path() {
        let cases: [(&str, PdfError); 11] = [
            (
                "qpdf: C:\\a.pdf (encryption dictionary, offset 266): unsupported encryption filter\n",
                PdfError::UnsupportedEncryption,
            ),
            (
                "qpdf: C:\\a.pdf (encryption dictionary, offset 285): Unsupported /R or /V in encryption dictionary; R = 9 (max 6), V = 9 (max 5)\n",
                PdfError::UnsupportedEncryption,
            ),
            (
                "qpdf: C:\\a.pdf: unknown encryption filter for streams (\"/FooCF\")\n",
                PdfError::UnsupportedEncryption,
            ),
            (
                "qpdf: C:\\a.pdf (encryption dictionary, offset 242): some encryption dictionary parameters are missing or the wrong type\n",
                PdfError::Damaged,
            ),
            (
                "qpdf: C:\\a.pdf: invalid password\n",
                PdfError::PasswordRequired,
            ),
            (
                "qpdf: open C:\\gone.pdf: No such file or directory\n",
                PdfError::Unreadable,
            ),
            (
                "WARNING: C:\\a.pdf: can't find PDF header\nWARNING: C:\\a.pdf: file is damaged\nqpdf: C:\\a.pdf: unable to find trailer dictionary while recovering damaged file\n",
                PdfError::NotPdf,
            ),
            (
                "WARNING: C:\\a.pdf: file is damaged\nqpdf: C:\\a.pdf: root of pages tree has no /Kids array\n",
                PdfError::Damaged,
            ),
            // A path that looks like a message stays part of the path.
            (
                "WARNING: C:\\open invalid password\\encryption.pdf: file is damaged\nqpdf: C:\\open invalid password\\encryption.pdf: root of pages tree has no /Kids array\n",
                PdfError::Damaged,
            ),
            ("something unexpected\n", PdfError::EngineFailed(Some(2))),
            ("qpdf: no colon here\n", PdfError::EngineFailed(Some(2))),
        ];
        for (stderr, expected) in cases {
            assert_eq!(
                classify(Some(2), b"", stderr.as_bytes()),
                Err(expected),
                "{stderr}"
            );
        }
    }

    #[test]
    fn messages_name_the_problem() {
        assert_eq!(
            PdfError::PasswordRequired.to_string(),
            "This PDF is protected by a password, so Convertit cannot open it."
        );
        assert_eq!(
            PdfError::Run(RunError::TimedOut).to_string(),
            "The PDF engine took too long and was stopped."
        );
        assert_eq!(
            PdfError::Run(RunError::Wait(io::ErrorKind::Other)).to_string(),
            "The PDF engine could not be run."
        );
    }

    #[test]
    fn generated_pdfs_are_well_formed() {
        let pdf = test_pdf::build(2, true);
        let text = String::from_utf8(pdf).unwrap();
        assert!(text.starts_with("%PDF-1.7\n"));
        assert!(text.contains("/Count 2"));
        let start: usize = text
            .rsplit("startxref\n")
            .next()
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert!(text[start..].starts_with("xref\n0 5\n"));
    }

    /// Encrypts `source` into `target` with qpdf, using AES-256.
    fn encrypt(engine: &PdfEngine, source: &Path, target: &Path, user_password: &str) {
        let args: Vec<OsString> = vec![
            "--encrypt".into(),
            format!("--user-password={user_password}").into(),
            "--owner-password=owner".into(),
            "--bits=256".into(),
            "--".into(),
            source.into(),
            target.into(),
        ];
        let limits = Limits {
            timeout: Duration::from_secs(30),
            max_stdout: 4096,
            max_stderr: 4096,
        };
        let output = engine_process::run_engine(&engine.qpdf(), &args, &limits).unwrap();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
    }

    /// Runs the real engine on generated files, one per class.
    #[test]
    fn real_engine_reads_and_classifies_generated_files() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("info");
        let write = |name: &str, bytes: &[u8]| {
            let path = temp.0.join(name);
            fs::write(&path, bytes).unwrap();
            path
        };
        let three = write("three ü 音.pdf", &test_pdf::build(3, true));
        let no_xref = write("no-xref.pdf", &test_pdf::build(2, false));
        let not_pdf = write("invalid password.pdf", &b"not a pdf\n".repeat(20));
        let empty = write("empty.pdf", b"");
        let full = test_pdf::build(3, true);
        let truncated = write("truncated.pdf", &full[..60]);
        let big = write("big.pdf", &test_pdf::build(20_000, true));
        let locked = temp.0.join("locked.pdf");
        encrypt(&engine, &three, &locked, "user");
        let owner_only = temp.0.join("owner-only.pdf");
        encrypt(&engine, &three, &owner_only, "");
        let gone = temp.0.join("gone.pdf");
        let handler = write(
            "handler.pdf",
            &test_pdf::with_encryption("<< /Filter /FooSecurity /V 1 /R 2 /Length 40 >>"),
        );
        let revision = write(
            "revision.pdf",
            &test_pdf::with_encryption(
                "<< /Filter /Standard /V 9 /R 9 /Length 40 /O <00> /U <00> /P -4 >>",
            ),
        );
        let incomplete = write(
            "incomplete.pdf",
            &test_pdf::with_encryption("<< /Filter /Standard >>"),
        );
        let verbatim = PathBuf::from(format!(r"\\?\{}", three.display()));

        let read = |path: &Path| page_count(&engine, path);
        let clean = |pages| {
            Ok(PdfInfo {
                pages,
                repaired: false,
            })
        };
        assert_eq!(read(&three), clean(3));
        assert_eq!(read(&verbatim), clean(3));
        assert_eq!(read(&handler), Err(PdfError::UnsupportedEncryption));
        assert_eq!(read(&revision), Err(PdfError::UnsupportedEncryption));
        assert_eq!(read(&incomplete), Err(PdfError::Damaged));
        assert_eq!(
            read(&no_xref),
            Ok(PdfInfo {
                pages: 2,
                repaired: true
            })
        );
        assert_eq!(read(&big), clean(20_000));
        assert_eq!(read(&owner_only), clean(3));
        assert_eq!(read(&locked), Err(PdfError::PasswordRequired));
        assert_eq!(read(&not_pdf), Err(PdfError::NotPdf));
        assert_eq!(read(&empty), Err(PdfError::NotPdf));
        assert_eq!(read(&truncated), Err(PdfError::Damaged));
        assert_eq!(read(&gone), Err(PdfError::Unreadable));
    }
}
