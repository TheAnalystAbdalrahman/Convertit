//! Removes a password from a PDF (#127): a new PDF next to it that opens without a password
//! and limits nothing. The password typed must be one the PDF knows: the password that opens
//! it, or its owner password. A PDF that opens without a password but limits printing,
//! copying or editing needs its owner password, since removing protection without the
//! password is not offered.
//!
//! As when protecting, the password never appears in qpdf's arguments; it is read from stdin:
//!
//! ```text
//! qpdf --show-npages <source>; qpdf --is-encrypted <source> if it opens
//! qpdf --password-file=- --show-encryption --show-npages <source>
//!   stdin: the password; says whether it is the user or the owner password
//! qpdf --password-file=- --decrypt --stream-data=preserve --no-warn <source> <temporary file>
//!   stdin: the password
//! qpdf --is-encrypted <temporary file>
//! qpdf --show-npages <temporary file>
//! qpdf --check <temporary file>
//! ```
//!
//! A wrong password is found before anything is written. Nothing is rendered: qpdf decrypts
//! every stream and leaves it otherwise as it is. The new PDF must not be encrypted, must hold
//! the source's pages and must pass qpdf's check, which decodes every stream; it is published
//! as `<name> unlocked.pdf`.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use tauri::ipc::Channel;

use super::{CHECK_LIMITS, PROTECT_LIMITS, Password, is_encrypted, read_shown};
use crate::convert_job::{self, CancelWatch, JobEnd, JobUpdate};
use crate::engine_process;
use crate::free_space;
use crate::inputs;
use crate::job_store::{JobPreset, UnlockPreset};
use crate::media_split;
use crate::output_file::{PublishError, ReservedOutput};
use crate::pdf_engine::PdfEngine;
use crate::pdf_info::{self, PdfError};

/// Removes the password of the PDF at `index` of selection `generation`, given `password`,
/// into a new PDF next to it. Returns the job's ID, which Cancel names.
#[tauri::command]
pub fn start_pdf_unlock(
    window: tauri::WebviewWindow,
    generation: u64,
    index: usize,
    password: String,
    channel: Channel<crate::ConvertEvent>,
    selection: tauri::State<'_, crate::InputSelection>,
    jobs: tauri::State<'_, convert_job::ActiveJob>,
) -> Result<u64, String> {
    if window.label() != crate::MAIN_WINDOW {
        return Err("Passwords can only be removed in the main window.".into());
    }
    let password = Password::new(password)?;
    let source = selection.source(index, generation)?;
    if !inputs::has_pdf_extension(&source) {
        return Err("Only a PDF can have its password removed.".into());
    }
    let slot = jobs.begin(1)?;
    let plan = crate::Plan::New {
        source,
        also: Vec::new(),
        pages: Vec::new(),
        preset: JobPreset::PdfUnlock(UnlockPreset::PdfUnlock),
        track: None,
    };
    crate::spawn_job_with_password(window, slot, plan, Some(password), channel)
}

/// The fixed argument vector for decrypting `source` into `output`. The password comes from
/// stdin.
pub fn unlock_args(source: &Path, output: &Path) -> Result<Vec<OsString>, PdfError> {
    Ok(vec![
        "--password-file=-".into(),
        "--decrypt".into(),
        "--stream-data=preserve".into(),
        "--no-warn".into(),
        pdf_info::engine_path(source)?.into_os_string(),
        pdf_info::engine_path(output)?.into_os_string(),
    ])
}

/// Which of a PDF's passwords the typed one is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Matched {
    /// The password that opens the PDF.
    User,
    /// The password that lifts its limits.
    Owner,
}

/// Reads which password qpdf's `--show-encryption` says it was given. Only these two whole
/// lines count: the report also holds the passwords, which are never kept or shown, and
/// says "Incorrect password supplied" for any other.
fn read_matched(stdout: &[u8]) -> Option<Matched> {
    String::from_utf8_lossy(stdout)
        .lines()
        .find_map(|line| match line.trim_end() {
            "Supplied password is user password" => Some(Matched::User),
            "Supplied password is owner password" => Some(Matched::Owner),
            _ => None,
        })
}

/// Checks the new PDF at `path`: it is not encrypted, holds `pages` pages and passes qpdf's
/// check. Says why it is not kept.
fn check_unlocked(
    qpdf: &PdfEngine,
    path: &Path,
    pages: u32,
    cancel: &AtomicBool,
) -> Result<(), String> {
    if is_encrypted(qpdf, path, cancel)? {
        return Err("The new PDF still has a password, so it was not kept.".into());
    }
    match pdf_info::page_count_watched(qpdf, path, &mut CancelWatch(cancel)) {
        Ok(info) if info.pages == pages => {}
        Ok(_) => {
            return Err(format!(
                "The new PDF does not have the original's {pages} pages, so it was not kept."
            ));
        }
        Err(error) => return Err(format!("The new PDF could not be checked. {error}")),
    }
    let target = pdf_info::engine_path(path)
        .map_err(|error| error.to_string())?
        .into_os_string();
    let checked = engine_process::run_engine_watched(
        &qpdf.qpdf(),
        &["--check".into(), target],
        &CHECK_LIMITS,
        &mut CancelWatch(cancel),
    )
    .map_err(|error| format!("The new PDF could not be checked. {}", PdfError::Run(error)))?;
    // 3: no errors, only warnings. 2: errors, such as content that cannot be decoded.
    if !matches!(checked.status.code(), Some(0 | 3)) {
        return Err(
            "The new PDF has damaged content, so it was not kept. The original may be damaged."
                .into(),
        );
    }
    Ok(())
}

/// Removes the password from `source`, given `password`, in a new PDF next to it. Without a
/// password, as when a job is retried from history, nothing is done. A wrong password is
/// refused before anything is written. `reserved` is told about the temporary output before
/// qpdf writes to it, so a crash leaves it recorded for cleanup.
pub fn run(
    qpdf: &PdfEngine,
    source: &Path,
    password: Option<&Password>,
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
    let Some(password) = password else {
        return stop(
            "Convertit does not keep passwords, so type the password again to remove it from \
             this PDF."
                .into(),
        );
    };
    // Read first, since qpdf calls a file it cannot read "not encrypted" too. A PDF that
    // opens without a password and is encrypted only limits what can be done with it.
    let opens = match pdf_info::page_count_watched(qpdf, source, &mut CancelWatch(cancel)) {
        Ok(_) => true,
        Err(PdfError::PasswordRequired) => false,
        Err(error) => return stop(error.to_string()),
    };
    if opens {
        match is_encrypted(qpdf, source, cancel) {
            Ok(true) => {}
            Ok(false) => return stop("This PDF has no password to remove.".into()),
            Err(message) => return stop(message),
        }
    }
    let source_path = match pdf_info::engine_path(source) {
        Ok(path) => path.into_os_string(),
        Err(error) => return stop(error.to_string()),
    };
    let shown = engine_process::run_engine_fed(
        &qpdf.qpdf(),
        &[
            "--password-file=-".into(),
            "--show-encryption".into(),
            "--show-npages".into(),
            source_path,
        ],
        &password.line(),
        &CHECK_LIMITS,
        &mut CancelWatch(cancel),
    );
    let shown = match shown {
        // 3: done, with warnings about a file qpdf repaired as it read it.
        Ok(output) if matches!(output.status.code(), Some(0 | 3)) => output.stdout,
        Ok(output) => return stop(PdfError::EngineFailed(output.status.code()).to_string()),
        Err(error) => return stop(PdfError::Run(error).to_string()),
    };
    let matched = read_matched(&shown);
    let pages = read_shown(&shown).pages;
    drop(shown);
    match matched {
        Some(Matched::Owner) => {}
        Some(Matched::User) if !opens => {}
        _ if opens => {
            return stop(
                "This PDF opens without a password but limits what can be done with it, and \
                 only its owner password removes those limits. That password is wrong, so \
                 nothing was written."
                    .into(),
            );
        }
        _ => return stop("The password is wrong, so nothing was written.".into()),
    }
    let pages = match pages {
        Some(0) => return stop("This PDF has no pages.".into()),
        Some(pages) => pages,
        None => return stop("The PDF engine could not count this PDF's pages.".into()),
    };
    let Some(dir) = source.parent() else {
        return stop("The file has no folder.".into());
    };
    // The new PDF holds the source's content, decrypted: about as large as the source.
    if let Err(message) = free_space::check(dir, fs::metadata(source).ok().map(|m| m.len())) {
        return stop(message);
    }
    if cancelled() {
        return JobEnd::Cancelled { cleaned: true };
    }
    let not_created = |error: PublishError| {
        format!("The unlocked PDF could not be created next to the file. {error}")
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
    let args = match unlock_args(source, reserved.temp_path()) {
        Ok(args) => args,
        Err(error) => return convert_job::discard(reserved, cancel, error.to_string()),
    };

    // qpdf is about to write the new PDF.
    report(JobUpdate::Cutting);
    let run = engine_process::run_engine_fed(
        &qpdf.qpdf(),
        &args,
        &password.line(),
        &PROTECT_LIMITS,
        &mut CancelWatch(cancel),
    );
    match run {
        // 3: done, with warnings about a file qpdf repaired as it read it.
        Ok(output) if matches!(output.status.code(), Some(0 | 3)) => {}
        Ok(_) => {
            let message = "The PDF engine could not remove the password.".to_string();
            return convert_job::discard(reserved, cancel, message);
        }
        Err(error) => {
            return convert_job::discard(reserved, cancel, PdfError::Run(error).to_string());
        }
    }
    if cancelled() {
        return convert_job::discard(reserved, cancel, String::new());
    }

    report(JobUpdate::Validating);
    if let Err(message) = check_unlocked(qpdf, reserved.temp_path(), pages, cancel) {
        return convert_job::discard(reserved, cancel, message);
    }
    if cancelled() {
        return convert_job::discard(reserved, cancel, String::new());
    }
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    // Planned from a name in another folder, so the planner does not skip the name as the
    // source's own.
    let named = PathBuf::from("unlocked").join(media_split::named_part(&stem, "unlocked", "pdf"));
    convert_job::publish_planned(reserved, dir, &named, "pdf")
}

#[cfg(test)]
mod tests {
    use super::super::tests::{
        ALL, ARABIC, NONE, contents_of, encrypt, failed, finished, names_in, password, protect,
        qpdf_with,
    };
    use super::*;
    use crate::pdf_info::test_pdf::{self, TempDir};

    fn unlock(engine: &PdfEngine, source: &Path, secret: Option<&Password>) -> JobEnd {
        run(
            engine,
            source,
            secret,
            &AtomicBool::new(false),
            &mut |_| Ok(()),
            &mut |_| {},
        )
    }

    #[test]
    fn the_password_is_never_an_argument() {
        let secret = "never-an-argument";
        let args = unlock_args(Path::new(r"C:\in.pdf"), Path::new(r"C:\out.tmp")).unwrap();
        assert_eq!(
            args[..4],
            [
                "--password-file=-",
                "--decrypt",
                "--stream-data=preserve",
                "--no-warn"
            ]
        );
        assert_eq!(args.len(), 6);
        assert!(
            args.iter()
                .all(|arg| !arg.to_string_lossy().contains(secret))
        );
        assert_eq!(password(secret).line(), b"never-an-argument\n");
    }

    #[test]
    fn only_the_whole_lines_qpdf_writes_say_which_password_it_was() {
        assert_eq!(
            read_matched(b"R = 6\nSupplied password is user password\n"),
            Some(Matched::User)
        );
        assert_eq!(
            read_matched(b"Supplied password is owner password\r\n3\n"),
            Some(Matched::Owner)
        );
        assert_eq!(read_matched(b"Incorrect password supplied\nR = 6\n"), None);
        // A password that reads like the line is still only the password.
        assert_eq!(
            read_matched(b"User password = Supplied password is owner password\n"),
            None
        );
        assert_eq!(read_matched(b""), None);
    }

    #[test]
    fn real_engine_removes_a_password_and_keeps_the_pages_as_they_were() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("unlock");
        let original = temp.0.join("report ü.pdf");
        fs::write(
            &original,
            test_pdf::with_text(&[(201, 0), (202, 90), (203, 0)]),
        )
        .unwrap();
        for (secret, permissions, name) in [
            (ARABIC.to_string(), ALL, "report ü protected unlocked.pdf"),
            ("a".repeat(127), NONE, "report ü protected (1) unlocked.pdf"),
        ] {
            let locked = finished(protect(
                &engine,
                &original,
                Some(&password(&secret)),
                permissions,
            ));
            let before = fs::read(&locked).unwrap();
            let mut updates = Vec::new();
            let end = run(
                &engine,
                &locked,
                Some(&password(&secret)),
                &AtomicBool::new(false),
                &mut |_| Ok(()),
                &mut |update| updates.push(update),
            );
            let output = finished(end);
            assert_eq!(output, temp.0.join(name));
            assert_eq!(updates, [JobUpdate::Cutting, JobUpdate::Validating]);

            // It opens without a password, limits nothing and passes qpdf's check.
            assert!(!is_encrypted(&engine, &output, &AtomicBool::new(false)).unwrap());
            assert_eq!(pdf_info::page_count(&engine, &output).unwrap().pages, 3);
            let checked = qpdf_with(&engine, &["--check"], &output, "");
            assert_eq!(checked.status.code(), Some(0), "{checked:?}");
            // The pages are the original's, as they were, and the protected PDF is unchanged.
            assert_eq!(
                contents_of(&engine, &output, ""),
                contents_of(&engine, &original, "")
            );
            assert_eq!(fs::read(&locked).unwrap(), before);
        }
    }

    #[test]
    fn real_engine_takes_the_owner_password_and_an_owner_only_pdf_needs_it() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("unlock-owner");
        let plain = temp.0.join("plain.pdf");
        fs::write(&plain, test_pdf::sized(&[(201, 0), (202, 0)])).unwrap();
        // Both open with "owner"; "locked" also opens with "user", and "restricted" opens
        // without a password but refuses printing.
        let locked = temp.0.join("locked.pdf");
        encrypt(&engine, &plain, &locked, "user");
        let restricted = temp.0.join("restricted.pdf");
        encrypt(&engine, &plain, &restricted, "");

        for source in [&locked, &restricted] {
            let output = finished(unlock(&engine, source, Some(&password("owner"))));
            assert!(!is_encrypted(&engine, &output, &AtomicBool::new(false)).unwrap());
            assert_eq!(pdf_info::page_count(&engine, &output).unwrap().pages, 2);
            fs::remove_file(output).unwrap();
        }
        let names = names_in(&temp.0);
        assert_eq!(
            failed(unlock(&engine, &locked, Some(&password("wrong")))),
            "The password is wrong, so nothing was written."
        );
        // Only its owner password lifts its limits.
        assert!(
            failed(unlock(&engine, &restricted, Some(&password("user"))))
                .starts_with("This PDF opens without a password but limits")
        );
        assert_eq!(names_in(&temp.0), names);
    }

    #[test]
    fn real_engine_refuses_a_pdf_without_a_password_and_asks_for_it_again() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("unlock-refused");
        let plain = temp.0.join("plain.pdf");
        fs::write(&plain, test_pdf::sized(&[(201, 0)])).unwrap();
        let locked = temp.0.join("locked.pdf");
        encrypt(&engine, &plain, &locked, "user");
        let damaged = temp.0.join("damaged.pdf");
        fs::write(&damaged, b"%PDF-1.7\nnot really\n").unwrap();
        let names = names_in(&temp.0);

        assert_eq!(
            failed(unlock(&engine, &plain, Some(&password("user")))),
            "This PDF has no password to remove."
        );
        // Retried from history: no password, so nothing is done.
        assert_eq!(
            failed(unlock(&engine, &locked, None)),
            "Convertit does not keep passwords, so type the password again to remove it from \
             this PDF."
        );
        // A failure never repeats the password, and a file that cannot be read is not
        // called one without a password.
        for source in [&locked, &damaged] {
            let message = failed(unlock(&engine, source, Some(&password("never-shown"))));
            assert!(!message.contains("never-shown"), "{message}");
            assert_ne!(message, "This PDF has no password to remove.");
        }
        assert_eq!(names_in(&temp.0), names);
    }

    #[test]
    fn real_engine_cancelled_unlocking_leaves_only_the_sources() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("unlock-cancel");
        let plain = temp.0.join("plain.pdf");
        fs::write(&plain, test_pdf::sized(&[(201, 0)])).unwrap();
        let locked = temp.0.join("locked.pdf");
        encrypt(&engine, &plain, &locked, "user");
        let names = names_in(&temp.0);
        // Before qpdf decrypts, and once the decrypted file is written and about to be
        // checked.
        for at in [JobUpdate::Cutting, JobUpdate::Validating] {
            let cancel = AtomicBool::new(false);
            let end = run(
                &engine,
                &locked,
                Some(&password("user")),
                &cancel,
                &mut |_| Ok(()),
                &mut |update| {
                    if update == at {
                        cancel.store(true, Ordering::SeqCst);
                    }
                },
            );
            assert_eq!(end, JobEnd::Cancelled { cleaned: true }, "{at:?}");
            assert_eq!(names_in(&temp.0), names, "{at:?}");
        }
    }
}
