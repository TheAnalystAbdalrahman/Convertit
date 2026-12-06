//! Merges whole PDFs, in the chosen order, into one new PDF next to the first (#21).
//!
//! Every source's page count is read first, so an encrypted, damaged or non-PDF file is
//! refused by name before anything is written. qpdf then copies the pages of every source,
//! in order, into a reserved temporary file:
//!
//! ```text
//! qpdf --no-warn --empty --pages <source>... -- <temporary file>
//! ```
//!
//! qpdf may warn about every page of a file it repairs, which for a long document is far more
//! than Convertit keeps of its output, so warnings are not printed. A merge that had warnings
//! still exits with 3, as a success.
//!
//! The result must hold exactly as many pages as the sources together, read back with qpdf,
//! before it is published under a free name. A failure or cancellation removes the
//! temporary file. Sources are only read, and the same file may be listed more than once.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::convert_job::{self, CancelWatch, JobEnd, JobUpdate};
use crate::engine_process::{self, Limits};
use crate::free_space;
use crate::media_join::{JoinError, MAX_JOIN_FILES};
use crate::output_file::{PublishError, ReservedOutput};
use crate::pdf_engine::PdfEngine;
use crate::pdf_info::{self, PdfError};

/// Merging copies pages without rendering them; even very large files finish well within
/// this. stdout stays empty, and qpdf's warnings are short.
const MERGE_LIMITS: Limits = Limits {
    timeout: Duration::from_secs(30 * 60),
    max_stdout: 64 * 1024,
    max_stderr: 256 * 1024,
};

/// The fixed argument vector for merging `sources`, in order, into `output`. Every path is
/// a plain local drive path (see [`pdf_info::engine_path`]), so none can be read as an
/// option, an argument file or a page range.
pub fn merge_args(sources: &[PathBuf], output: &Path) -> Result<Vec<OsString>, PdfError> {
    let mut args: Vec<OsString> = vec!["--no-warn".into(), "--empty".into(), "--pages".into()];
    for source in sources {
        args.push(pdf_info::engine_path(source)?.into_os_string());
    }
    args.push("--".into());
    args.push(pdf_info::engine_path(output)?.into_os_string());
    Ok(args)
}

fn name_of(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Merges `sources` into one PDF next to the first. `reserved` is told about the
/// temporary output before qpdf writes to it, so a crash leaves it recorded for cleanup.
pub fn run(
    qpdf: &PdfEngine,
    sources: &[PathBuf],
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
    if sources.len() < 2 {
        return stop(JoinError::TooFew.to_string());
    }
    if sources.len() > MAX_JOIN_FILES {
        return stop(JoinError::TooMany.to_string());
    }
    let first = &sources[0];
    let mut expected: u64 = 0;
    for source in sources {
        if cancelled() {
            return JobEnd::Cancelled { cleaned: true };
        }
        match pdf_info::page_count_watched(qpdf, source, &mut CancelWatch(cancel)) {
            Ok(info) => expected += u64::from(info.pages),
            Err(error) => return stop(format!("{}: {error}", name_of(source))),
        }
    }
    let Some(dir) = first.parent() else {
        return stop("The first file has no folder.".into());
    };
    // The merged file holds the pages of every source: about as large as all of them.
    let needed = sources.iter().try_fold(0u64, |total, source| {
        fs::metadata(source)
            .ok()
            .map(|metadata| total.saturating_add(metadata.len()))
    });
    if let Err(message) = free_space::check(dir, needed) {
        return stop(message);
    }
    if cancelled() {
        return JobEnd::Cancelled { cleaned: true };
    }
    let not_created = |error: PublishError| {
        format!("The merged file could not be created next to the first file. {error}")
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
    let args = match merge_args(sources, reserved.temp_path()) {
        Ok(args) => args,
        Err(error) => return convert_job::discard(reserved, cancel, error.to_string()),
    };

    report(JobUpdate::Merging);
    let run = engine_process::run_engine_watched(
        &qpdf.qpdf(),
        &args,
        &MERGE_LIMITS,
        &mut CancelWatch(cancel),
    );
    match run {
        // 3: done, with warnings about files qpdf repaired as it read them.
        Ok(output) if matches!(output.status.code(), Some(0 | 3)) => {}
        Ok(_) => {
            return convert_job::discard(
                reserved,
                cancel,
                "The PDF engine could not merge these files.".into(),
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
        Ok(info) if u64::from(info.pages) == expected => None,
        Ok(info) => Some(format!(
            "The merged PDF has {} pages instead of {expected}, so it was not kept.",
            info.pages
        )),
        Err(error) => Some(format!("The merged PDF could not be checked. {error}")),
    };
    if let Some(message) = message {
        return convert_job::discard(reserved, cancel, message);
    }
    if cancelled() {
        return convert_job::discard(reserved, cancel, String::new());
    }
    convert_job::publish_joined(reserved, first, "pdf")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf_info::test_pdf::{self, TempDir};
    use std::sync::atomic::AtomicBool;

    #[test]
    fn arguments_are_fixed_and_paths_plain() {
        let sources = [
            PathBuf::from(r"C:\docs\-a @1.pdf"),
            PathBuf::from(r"\\?\D:\b ü.pdf"),
            PathBuf::from(r"C:\docs\-a @1.pdf"),
        ];
        let args = merge_args(&sources, Path::new(r"\\?\C:\docs\.convertit-1-2.part")).unwrap();
        let expected: Vec<OsString> = [
            "--no-warn",
            "--empty",
            "--pages",
            r"C:\docs\-a @1.pdf",
            r"D:\b ü.pdf",
            r"C:\docs\-a @1.pdf",
            "--",
            r"C:\docs\.convertit-1-2.part",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        assert_eq!(args, expected);
        assert_eq!(
            merge_args(
                &[PathBuf::from(r"\\server\share\a.pdf")],
                Path::new(r"C:\o.part")
            ),
            Err(PdfError::NotLocal)
        );
        assert_eq!(
            merge_args(&sources, Path::new(r"\\?\C:\docs\out.part.")),
            Err(PdfError::UnsupportedName)
        );
    }

    /// Each page's width and rotation in `path`, in page order, read with qpdf's JSON.
    fn pages_of(engine: &PdfEngine, path: &Path) -> Vec<(f64, i64)> {
        let args: Vec<OsString> = vec![
            "--json".into(),
            "--json-key=pages".into(),
            "--json-key=qpdf".into(),
            pdf_info::engine_path(path).unwrap().into(),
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

    fn merge(
        engine: &PdfEngine,
        sources: &[PathBuf],
        cancel: &AtomicBool,
    ) -> (JobEnd, Vec<JobUpdate>) {
        let mut updates = Vec::new();
        let end = run(engine, sources, cancel, &mut |_| Ok(()), &mut |update| {
            updates.push(update)
        });
        (end, updates)
    }

    fn leftovers(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".part"))
            .collect()
    }

    #[test]
    fn real_engine_merges_pages_in_order_next_to_the_first() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("merge");
        let write = |name: &str, bytes: &[u8]| {
            let path = temp.0.join(name);
            fs::write(&path, bytes).unwrap();
            path
        };
        let a = write("a ü 音.pdf", &test_pdf::sized(&[(201, 0), (202, 90)]));
        let b = write("b.pdf", &test_pdf::sized(&[(301, 0)]));
        let repaired = write("repaired.pdf", &test_pdf::build(2, false));
        let before: Vec<Vec<u8>> = [&a, &b, &repaired]
            .iter()
            .map(|p| fs::read(p).unwrap())
            .collect();

        let sources = vec![b.clone(), a.clone(), repaired.clone(), b.clone()];
        let (end, updates) = merge(&engine, &sources, &AtomicBool::new(false));
        let JobEnd::Finished {
            output,
            larger: false,
        } = end
        else {
            panic!("{end:?}")
        };
        assert_eq!(output, temp.0.join("b joined.pdf"));
        assert_eq!(updates, vec![JobUpdate::Merging, JobUpdate::Validating]);
        assert_eq!(
            pages_of(&engine, &output),
            vec![
                (301.0, 0),
                (201.0, 0),
                (202.0, 90),
                (200.0, 0),
                (200.0, 0),
                (301.0, 0)
            ]
        );
        // Sources are untouched, and a second merge takes the next free name.
        let after: Vec<Vec<u8>> = [&a, &b, &repaired]
            .iter()
            .map(|p| fs::read(p).unwrap())
            .collect();
        assert_eq!(before, after);
        let (end, _) = merge(&engine, &sources[..2], &AtomicBool::new(false));
        let JobEnd::Finished { output, .. } = end else {
            panic!("{end:?}")
        };
        assert_eq!(output, temp.0.join("b joined (1).pdf"));
        assert!(leftovers(&temp.0).is_empty());
    }

    #[test]
    fn real_engine_refuses_unreadable_sources_before_writing() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("merge-refused");
        let good = temp.0.join("good.pdf");
        fs::write(&good, test_pdf::build(1, true)).unwrap();
        let not_pdf = temp.0.join("notes.pdf");
        fs::write(&not_pdf, b"not a pdf\n".repeat(20)).unwrap();
        let locked = temp.0.join("locked.pdf");
        fs::write(
            &locked,
            test_pdf::with_encryption("<< /Filter /FooSecurity /V 1 /R 2 /Length 40 >>"),
        )
        .unwrap();
        for (bad, message) in [
            (&not_pdf, "notes.pdf: This file is not a PDF."),
            (
                &locked,
                "locked.pdf: This PDF uses a kind of encryption Convertit cannot open.",
            ),
        ] {
            let (end, updates) = merge(
                &engine,
                &[good.clone(), bad.clone()],
                &AtomicBool::new(false),
            );
            assert_eq!(
                end,
                JobEnd::Failed {
                    message: message.into(),
                    cleaned: true
                }
            );
            assert!(updates.is_empty());
        }
        let (end, _) = merge(
            &engine,
            std::slice::from_ref(&good),
            &AtomicBool::new(false),
        );
        assert!(matches!(end, JobEnd::Failed { .. }), "{end:?}");
        let names: Vec<_> = fs::read_dir(&temp.0)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 3, "{names:?}");
    }

    #[test]
    fn real_engine_cancelled_merge_leaves_nothing() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("merge-cancel");
        let big = temp.0.join("big.pdf");
        fs::write(&big, test_pdf::build(20_000, true)).unwrap();
        // 80,000 pages: several seconds of qpdf work, with every page warned about.
        let sources = vec![big.clone(); 4];
        let cancel = AtomicBool::new(false);
        let (started, merging) = std::sync::mpsc::channel();
        let began = std::time::Instant::now();
        let end = std::thread::scope(|scope| {
            // Cancels half a second after qpdf was started, while it is still running.
            let cancel = &cancel;
            scope.spawn(move || {
                if merging.recv().is_ok() {
                    std::thread::sleep(Duration::from_millis(500));
                    cancel.store(true, Ordering::SeqCst);
                }
            });
            let end = run(&engine, &sources, cancel, &mut |_| Ok(()), &mut |update| {
                if update == JobUpdate::Merging {
                    let _ = started.send(());
                }
            });
            drop(started);
            end
        });
        assert_eq!(end, JobEnd::Cancelled { cleaned: true });
        assert!(cancel.load(Ordering::SeqCst), "cancelled before qpdf ran");
        // qpdf was stopped, not waited for.
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "{:?}",
            began.elapsed()
        );
        assert!(leftovers(&temp.0).is_empty());
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 1);
    }

    #[test]
    fn real_engine_merges_files_with_many_warnings() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("merge-warnings");
        let big = temp.0.join("big.pdf");
        // qpdf warns about each of these pages; together far more than its output cap.
        fs::write(&big, test_pdf::build(20_000, true)).unwrap();
        let (end, _) = merge(
            &engine,
            &[big.clone(), big.clone()],
            &AtomicBool::new(false),
        );
        let JobEnd::Finished { output, .. } = end else {
            panic!("{end:?}")
        };
        assert_eq!(
            pdf_info::page_count(&engine, &output).unwrap().pages,
            40_000
        );
    }
}
