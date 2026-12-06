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
//! - Exit 2: an error, told apart by the last line qpdf printed: a password is needed, the
//!   file could not be opened, or it is not a PDF at all. Anything else is a damaged PDF.
//! - Any other exit, or output that is not a page count, is an engine failure.
//!
//! The wording matched here is that of the pinned qpdf version. A test runs the real engine
//! against generated files for each class when `CONVERTIT_PDF_ENGINE_DIR` is set.

// The PDF tools (#21, #22, #26) are the first callers. Until they land, only tests use this.
#![cfg_attr(not(test), allow(dead_code))]

use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::Path;
use std::time::Duration;

use serde::Serialize;

use crate::engine_process::{self, Limits, NoWatch, RunError};
use crate::pdf_engine::PdfEngine;

/// How long reading one page count may take. qpdf counts 20,000 pages in well under a second.
pub const PAGE_COUNT_TIMEOUT: Duration = Duration::from_secs(30);
const LIMITS: Limits = Limits {
    timeout: PAGE_COUNT_TIMEOUT,
    max_stdout: 64,
    max_stderr: 64 * 1024,
};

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
    /// Inputs must be absolute paths chosen on the native side.
    RelativeInput,
    /// The PDF needs a password to open.
    PasswordRequired,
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
            Self::RelativeInput => f.write_str("The file path is not absolute."),
            Self::PasswordRequired => {
                f.write_str("This PDF is protected by a password, so Convertit cannot open it.")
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

/// The fixed argument vector for reading `path`'s page count.
pub fn page_count_args(path: &Path) -> Result<Vec<OsString>, PdfError> {
    if !path.is_absolute() {
        return Err(PdfError::RelativeInput);
    }
    // An absolute Windows path starts with a drive letter or `\\`, never with `-`, so qpdf
    // cannot read it as an option.
    Ok(vec!["--show-npages".into(), path.as_os_str().to_owned()])
}

/// Reads `path`'s page count with `engine`.
pub fn page_count(engine: &PdfEngine, path: &Path) -> Result<PdfInfo, PdfError> {
    let args = page_count_args(path)?;
    let output = engine_process::run_engine_watched(&engine.qpdf(), &args, &LIMITS, &mut NoWatch)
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

/// Classifies qpdf's error output for exit 2. qpdf names the file in each message, so only
/// the start and end of a line are compared, never what lies between: a file may be called
/// "invalid password.pdf".
fn classify_error(stderr: &str) -> PdfError {
    let last = stderr.lines().rev().find(|line| !line.trim().is_empty());
    let Some(last) = last.map(str::trim_end) else {
        return PdfError::EngineFailed(Some(2));
    };
    if !last.starts_with("qpdf: ") {
        return PdfError::EngineFailed(Some(2));
    }
    if last.ends_with(": invalid password") {
        return PdfError::PasswordRequired;
    }
    if last.starts_with("qpdf: open ") {
        return PdfError::Unreadable;
    }
    let no_header = stderr.lines().any(|line| {
        line.starts_with("WARNING: ") && line.trim_end().ends_with(": can't find PDF header")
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
    /// A PDF with `pages` empty pages. Without `xref`, the cross-reference table is left out,
    /// so a reader must rebuild it.
    pub fn build(pages: usize, xref: bool) -> Vec<u8> {
        let mut objects = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string()];
        let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", 3 + i)).collect();
        objects.push(format!(
            "<< /Type /Pages /Kids [{}] /Count {pages} >>",
            kids.join(" ")
        ));
        for _ in 0..pages {
            objects.push(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << >> >>"
                    .to_string(),
            );
        }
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
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf_engine;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn arguments_are_fixed_and_need_an_absolute_path() {
        let path = Path::new(r"C:\docs\-report.pdf");
        assert_eq!(
            page_count_args(path).unwrap(),
            vec![OsString::from("--show-npages"), path.as_os_str().to_owned()]
        );
        assert_eq!(
            page_count_args(Path::new("-report.pdf")),
            Err(PdfError::RelativeInput)
        );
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
    fn errors_are_told_apart_by_how_lines_start_and_end() {
        let cases: [(&str, PdfError); 6] = [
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
            // A file name that looks like a message does not change the class.
            (
                "WARNING: C:\\invalid password: can't find PDF header.pdf: file is damaged\nqpdf: C:\\invalid password: x.pdf: unable to find trailer dictionary\n",
                PdfError::Damaged,
            ),
            ("something unexpected\n", PdfError::EngineFailed(Some(2))),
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

    /// A fresh directory created exclusively by this test run; removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let base = std::env::temp_dir();
            loop {
                let n = NEXT.fetch_add(1, Ordering::Relaxed);
                let dir = base.join(format!(
                    "convertit-pdf-info-test-{}-{n}-ü 音",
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
    fn engine() -> Option<PdfEngine> {
        let Some(dir) = std::env::var_os(pdf_engine::PDF_ENGINE_DIR_VAR).filter(|v| !v.is_empty())
        else {
            eprintln!("skipped: {} is not set", pdf_engine::PDF_ENGINE_DIR_VAR);
            return None;
        };
        let candidates = pdf_engine::candidate_dirs(|| None, Some(dir)).unwrap();
        let (version, pins) = pdf_engine::pins().unwrap();
        Some(pdf_engine::locate_in(&candidates, &version, &pins).unwrap())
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
        let Some(engine) = engine() else { return };
        let temp = TempDir::new();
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

        let read = |path: &Path| page_count(&engine, path);
        let clean = |pages| {
            Ok(PdfInfo {
                pages,
                repaired: false,
            })
        };
        assert_eq!(read(&three), clean(3));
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
