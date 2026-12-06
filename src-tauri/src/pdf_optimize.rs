//! Makes a PDF smaller without changing what its pages show (#22).
//!
//! The pinned qpdf rewrites the file losslessly:
//!
//! ```text
//! qpdf --no-warn --object-streams=generate --compress-streams=y --recompress-flate
//!      --compression-level=9 <source> <temporary file>
//! ```
//!
//! That packs objects into compressed object streams, drops objects nothing refers to,
//! compresses streams left uncompressed and recompresses Flate streams at the highest
//! level. Images and fonts are not re-encoded, so every page renders as before.
//!
//! A job first reads the source's page count and asks qpdf whether the file is encrypted
//! or digitally signed. Both are left as they are: rewriting would invalidate a signature
//! and would have to re-encrypt. The rewritten file must hold as many pages as the source.
//! It is kept only if it is smaller, as `<stem> optimized.pdf` next to the source, or the
//! first free name after it. Otherwise it is removed and the job reports no saving. The
//! source is only read.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::convert_job::{self, CancelWatch, JobEnd, JobUpdate};
use crate::engine_process::{self, Limits};
use crate::free_space;
use crate::media_split;
use crate::output_file::{PublishError, ReservedOutput};
use crate::pdf_engine::PdfEngine;
use crate::pdf_info::{self, PdfError};

/// Rewriting renders nothing, so even a very large document finishes well within this.
const OPTIMIZE_LIMITS: Limits = Limits {
    timeout: Duration::from_secs(30 * 60),
    max_stdout: 64 * 1024,
    max_stderr: 256 * 1024,
};

/// The form-field report lists every field, so a very large form takes some room.
const CHECK_LIMITS: Limits = Limits {
    timeout: Duration::from_secs(2 * 60),
    max_stdout: 32 * 1024 * 1024,
    max_stderr: 256 * 1024,
};

/// Why a PDF is left as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kept {
    Signed,
    Encrypted,
}

impl Kept {
    fn message(self) -> &'static str {
        match self {
            Self::Signed => {
                "This PDF is digitally signed. Optimizing it would invalidate the signature, so it was left as it is."
            }
            Self::Encrypted => {
                "This PDF is encrypted. Convertit does not rewrite encrypted PDFs, so it was left as it is."
            }
        }
    }
}

/// Asks qpdf for the file's form fields and encryption.
pub fn check_args(source: &Path) -> Result<Vec<OsString>, PdfError> {
    Ok(vec![
        "--no-warn".into(),
        "--json=2".into(),
        "--json-key=acroform".into(),
        "--json-key=encrypt".into(),
        pdf_info::engine_path(source)?.into_os_string(),
    ])
}

/// Reads qpdf's report from [`check_args`]: whether the file is encrypted, or has a
/// signature field that holds a signature. `None` if the report cannot be read.
pub fn kept_by(report: &[u8]) -> Option<Option<Kept>> {
    let json: serde_json::Value = serde_json::from_slice(report).ok()?;
    if json["encrypt"]["encrypted"].as_bool()? {
        return Some(Some(Kept::Encrypted));
    }
    let fields = json["acroform"]["fields"].as_array()?;
    let signed = fields
        .iter()
        .any(|field| field["fieldtype"] == "/Sig" && !field["value"].is_null());
    Some(signed.then_some(Kept::Signed))
}

/// The qpdf command that rewrites `source` into `output`.
pub fn optimize_args(source: &Path, output: &Path) -> Result<Vec<OsString>, PdfError> {
    Ok(vec![
        "--no-warn".into(),
        "--object-streams=generate".into(),
        "--compress-streams=y".into(),
        "--recompress-flate".into(),
        "--compression-level=9".into(),
        pdf_info::engine_path(source)?.into_os_string(),
        pdf_info::engine_path(output)?.into_os_string(),
    ])
}

/// What a job that made no smaller file says.
pub fn no_saving(before: u64, after: u64) -> String {
    format!(
        "Optimizing would not make this PDF smaller ({} before, {} after), so it was left as it is.",
        free_space::size(before),
        free_space::size(after)
    )
}

/// Rewrites `source` into a smaller PDF next to it. `reserved` is told about the temporary
/// output before qpdf writes to it, so a crash leaves it recorded for cleanup.
pub fn run(
    qpdf: &PdfEngine,
    source: &Path,
    cancel: &AtomicBool,
    reserved: &mut dyn FnMut(&ReservedOutput) -> Result<(), String>,
    report: &mut dyn FnMut(JobUpdate),
) -> JobEnd {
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
    let pages = match pdf_info::page_count_watched(qpdf, source, &mut CancelWatch(cancel)) {
        Ok(info) => info.pages,
        Err(error) => return stop(error.to_string()),
    };
    let args = match check_args(source) {
        Ok(args) => args,
        Err(error) => return stop(error.to_string()),
    };
    let checked = engine_process::run_engine_watched(
        &qpdf.qpdf(),
        &args,
        &CHECK_LIMITS,
        &mut CancelWatch(cancel),
    );
    let kept = match checked {
        Ok(output) if matches!(output.status.code(), Some(0 | 3)) => kept_by(&output.stdout),
        _ => None,
    };
    match kept {
        Some(None) => {}
        Some(Some(kept)) => {
            return JobEnd::Skipped {
                message: kept.message().into(),
                cleaned: true,
            };
        }
        None => return stop("The PDF could not be checked for a signature.".into()),
    }
    let Some(dir) = source.parent() else {
        return stop("The file has no folder.".into());
    };
    let before = match fs::metadata(source) {
        Ok(metadata) => metadata.len(),
        Err(_) => return stop("The file could not be read.".into()),
    };
    // The rewritten file is checked against the source before it is kept.
    if let Err(message) = free_space::check(dir, Some(before)) {
        return stop(message);
    }
    if cancelled() {
        return JobEnd::Cancelled { cleaned: true };
    }
    let not_created = |error: PublishError| {
        format!("The optimized PDF could not be created next to the file. {error}")
    };
    let mut reservation = match ReservedOutput::create(dir) {
        Ok(reservation) => reservation,
        Err(error) => return stop(not_created(error)),
    };
    if let Err(message) = reserved(&reservation) {
        return convert_job::discard(reservation, cancel, message);
    }
    if let Err(error) = reservation.keep() {
        return convert_job::discard(reservation, cancel, not_created(error));
    }
    let reserved = reservation;
    let args = match optimize_args(source, reserved.temp_path()) {
        Ok(args) => args,
        Err(error) => return convert_job::discard(reserved, cancel, error.to_string()),
    };

    report(JobUpdate::Optimizing);
    let run = engine_process::run_engine_watched(
        &qpdf.qpdf(),
        &args,
        &OPTIMIZE_LIMITS,
        &mut CancelWatch(cancel),
    );
    match run {
        // 3: done, with warnings about a file qpdf repaired as it read it.
        Ok(output) if matches!(output.status.code(), Some(0 | 3)) => {}
        Ok(_) => {
            return convert_job::discard(
                reserved,
                cancel,
                "The PDF engine could not optimize this PDF.".into(),
            );
        }
        Err(error) => {
            return convert_job::discard(reserved, cancel, PdfError::Run(error).to_string());
        }
    }
    if cancelled() {
        return convert_job::discard(reserved, cancel, String::new());
    }

    report(JobUpdate::Validating);
    let checked =
        pdf_info::page_count_watched(qpdf, reserved.temp_path(), &mut CancelWatch(cancel));
    let message = match checked {
        Ok(info) if info.pages == pages => None,
        Ok(info) => Some(format!(
            "The optimized PDF has {} pages instead of {pages}, so it was not kept.",
            info.pages
        )),
        Err(error) => Some(format!("The optimized PDF could not be checked. {error}")),
    };
    if let Some(message) = message {
        return convert_job::discard(reserved, cancel, message);
    }
    let after = match fs::metadata(reserved.temp_path()) {
        Ok(metadata) => metadata.len(),
        Err(_) => {
            let message = "The optimized PDF could not be checked.".into();
            return convert_job::discard(reserved, cancel, message);
        }
    };
    if cancelled() {
        return convert_job::discard(reserved, cancel, String::new());
    }
    if after >= before {
        let cleaned = reserved.discard().is_ok();
        return JobEnd::Skipped {
            message: no_saving(before, after),
            cleaned,
        };
    }
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    // Planned from a name in another folder, so the planner does not skip the name as the
    // source's own.
    let named = PathBuf::from("optimized").join(media_split::named_part(&stem, "optimized", "pdf"));
    convert_job::publish_planned(reserved, dir, &named, "pdf")
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::pdf_info::test_pdf::{self, TempDir, pages_of};

    #[test]
    fn signed_and_encrypted_reports_are_kept_as_they_are() {
        let report = |encrypted: bool, fields: &str| {
            format!(
                r#"{{"version":2,"acroform":{{"fields":[{fields}],"hasacroform":true}},"encrypt":{{"encrypted":{encrypted}}}}}"#
            )
        };
        let signed = r#"{"fieldtype":"/Sig","value":"5 0 R"}"#;
        let empty = r#"{"fieldtype":"/Sig","value":null}"#;
        let text = r#"{"fieldtype":"/Tx","value":"u:hello"}"#;
        assert_eq!(kept_by(report(false, "").as_bytes()), Some(None));
        assert_eq!(
            kept_by(report(false, &format!("{text},{signed}")).as_bytes()),
            Some(Some(Kept::Signed))
        );
        // An empty signature field holds nothing a rewrite could invalidate.
        assert_eq!(
            kept_by(report(false, &format!("{empty},{text}")).as_bytes()),
            Some(None)
        );
        assert_eq!(
            kept_by(report(true, signed).as_bytes()),
            Some(Some(Kept::Encrypted))
        );
        assert_eq!(kept_by(b"{}"), None);
        assert_eq!(kept_by(b"not json"), None);
        assert_eq!(kept_by(br#"{"encrypt":{"encrypted":false}}"#), None);
    }

    #[test]
    fn the_engine_is_asked_for_a_lossless_rewrite() {
        let args =
            optimize_args(Path::new(r"C:\docs\a.pdf"), Path::new(r"C:\docs\.c-1.part")).unwrap();
        let expected: Vec<OsString> = [
            "--no-warn",
            "--object-streams=generate",
            "--compress-streams=y",
            "--recompress-flate",
            "--compression-level=9",
            r"C:\docs\a.pdf",
            r"C:\docs\.c-1.part",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        assert_eq!(args, expected);
        assert_eq!(
            check_args(Path::new(r"C:\docs\a.pdf")).unwrap(),
            [
                "--no-warn",
                "--json=2",
                "--json-key=acroform",
                "--json-key=encrypt",
                r"C:\docs\a.pdf"
            ]
            .map(OsString::from)
        );
        assert_eq!(
            no_saving(1024, 2048),
            "Optimizing would not make this PDF smaller (1 KB before, 2 KB after), so it was left as it is."
        );
    }

    fn optimize(engine: &PdfEngine, source: &Path) -> (JobEnd, Vec<JobUpdate>) {
        let mut updates = Vec::new();
        let end = run(
            engine,
            source,
            &AtomicBool::new(false),
            &mut |_| Ok(()),
            &mut |update| updates.push(update),
        );
        (end, updates)
    }

    /// Each page's decoded content, in page order, read with qpdf's JSON.
    fn contents_of(engine: &PdfEngine, path: &Path) -> Vec<Vec<String>> {
        let args: Vec<OsString> = vec![
            "--json=2".into(),
            "--json-key=pages".into(),
            "--json-key=qpdf".into(),
            "--json-stream-data=inline".into(),
            "--decode-level=generalized".into(),
            pdf_info::engine_path(path).unwrap().into(),
        ];
        let limits = Limits {
            timeout: Duration::from_secs(30),
            max_stdout: 64 * 1024 * 1024,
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
                page["contents"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|stream| {
                        let key = format!("obj:{}", stream.as_str().unwrap());
                        objects[&key]["stream"]["data"]
                            .as_str()
                            .unwrap()
                            .to_string()
                    })
                    .collect()
            })
            .collect()
    }

    /// Runs qpdf with `args`, for building test files.
    fn qpdf(engine: &PdfEngine, args: &[OsString]) {
        let limits = Limits {
            timeout: Duration::from_secs(30),
            max_stdout: 1024 * 1024,
            max_stderr: 1024 * 1024,
        };
        let output = engine_process::run_engine(&engine.qpdf(), args, &limits).unwrap();
        assert!(matches!(output.status.code(), Some(0 | 3)), "{output:?}");
    }

    #[test]
    fn real_engine_makes_a_smaller_pdf_that_shows_the_same_pages() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("optimize");
        let source = temp.0.join("report ü.pdf");
        fs::write(
            &source,
            test_pdf::with_text(&[(300, 0), (301, 90), (302, 0)]),
        )
        .unwrap();
        let original = fs::read(&source).unwrap();

        let (end, updates) = optimize(&engine, &source);
        let JobEnd::Finished { output, larger } = end else {
            panic!("{end:?}")
        };
        assert_eq!(output, temp.0.join("report ü optimized.pdf"));
        assert!(!larger);
        assert_eq!(updates, vec![JobUpdate::Optimizing, JobUpdate::Validating]);
        assert!(fs::metadata(&output).unwrap().len() < original.len() as u64);
        assert_eq!(pages_of(&engine, &output), pages_of(&engine, &source));
        let contents = contents_of(&engine, &output);
        assert_eq!(contents, contents_of(&engine, &source));
        assert_eq!(contents.len(), 3);
        assert_eq!(fs::read(&source).unwrap(), original);

        // Optimizing the result again saves nothing, so no file is added.
        let (end, _) = optimize(&engine, &output);
        let JobEnd::Skipped { message, cleaned } = end else {
            panic!("{end:?}")
        };
        assert!(cleaned);
        assert!(
            message.starts_with("Optimizing would not make this PDF smaller"),
            "{message}"
        );
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 2);
    }

    #[test]
    fn real_engine_leaves_signed_and_encrypted_pdfs_as_they_are() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("optimize-kept");
        let signed = temp.0.join("signed.pdf");
        fs::write(&signed, test_pdf::signed(true)).unwrap();
        let unsigned = temp.0.join("unsigned.pdf");
        fs::write(&unsigned, test_pdf::signed(false)).unwrap();
        let open = temp.0.join("plain.pdf");
        fs::write(&open, test_pdf::with_text(&[(300, 0)])).unwrap();
        let locked = temp.0.join("locked.pdf");
        let protected = temp.0.join("protected.pdf");
        for (user, path) in [("", &locked), ("secret", &protected)] {
            let (input, output) = (
                pdf_info::engine_path(&open).unwrap(),
                pdf_info::engine_path(path).unwrap(),
            );
            let args = ["--encrypt", user, "owner", "256", "--"].map(OsString::from);
            qpdf(
                &engine,
                &[&args[..], &[input.into(), output.into()]].concat(),
            );
        }
        let before: Vec<_> = [&signed, &locked, &protected]
            .map(|path| fs::read(path).unwrap())
            .into();

        let (end, updates) = optimize(&engine, &signed);
        assert_eq!(
            end,
            JobEnd::Skipped {
                message: Kept::Signed.message().into(),
                cleaned: true
            }
        );
        assert!(updates.is_empty());
        let (end, _) = optimize(&engine, &locked);
        assert_eq!(
            end,
            JobEnd::Skipped {
                message: Kept::Encrypted.message().into(),
                cleaned: true
            }
        );
        let (end, _) = optimize(&engine, &protected);
        let JobEnd::Failed {
            message,
            cleaned: true,
        } = end
        else {
            panic!("{end:?}")
        };
        assert_eq!(message, PdfError::PasswordRequired.to_string());
        // An empty signature field does not stop a rewrite.
        let (end, updates) = optimize(&engine, &unsigned);
        assert_ne!(
            end,
            JobEnd::Skipped {
                message: Kept::Signed.message().into(),
                cleaned: true
            }
        );
        assert_eq!(updates, vec![JobUpdate::Optimizing, JobUpdate::Validating]);

        let after: Vec<_> = [&signed, &locked, &protected]
            .map(|path| fs::read(path).unwrap())
            .into();
        assert_eq!(after, before);
    }
}
