//! Protects a PDF with a password (#127): a new PDF next to it that needs the password to
//! open, encrypted with AES-256 (qpdf's 256-bit encryption, revision 6), and nothing weaker.
//! Removing a password the user knows is in [`unlock`].
//!
//! The password never appears in qpdf's arguments. qpdf reads the encryption options,
//! password included, from stdin through its `@-` argument file, one option per line, and
//! reads the password to check the new PDF through `--password-file=-`:
//!
//! ```text
//! qpdf --no-warn --stream-data=preserve @- <source> <temporary file>
//!   stdin: --encrypt / --user-password=… / --owner-password=… / --bits=256 / [refusals] / --
//! qpdf --requires-password <temporary file>
//! qpdf --password-file=- --show-encryption --show-npages <temporary file>
//! qpdf --password-file=- --check <temporary file>
//!   stdin, for both: the password
//! ```
//!
//! Nothing is rendered: qpdf encrypts every stream as it is, neither decoding nor
//! recompressing it. Printing, copying and editing can each be refused; the owner password,
//! which would lift those refusals, is 256 bits from the operating system's cryptographic
//! random number generator, used once and never kept. A password is one
//! line of 1 to 127 bytes, the longest that qpdf both writes and reads back: it may hold
//! spaces, anywhere, and any letters, but not line breaks or other control characters. The
//! password is kept only in memory for the run: it is not recorded in job history, so a job
//! retried from history asks for it again, and it is never part of a message.
//!
//! A PDF that is already encrypted, even one that opens without a password, is refused:
//! protecting it again would drop its owner's restrictions. The new PDF must need the
//! password to open, open with it, hold the source's pages, use AES-256 for its streams,
//! strings and embedded files, allow what was chosen, and pass qpdf's check, which decodes
//! every stream, so damaged content copied as it is never reaches a published file; it is
//! published as
//! `<stem> protected.pdf`, or the first free name after it. The source is only read.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;

use crate::convert_job::{self, CancelWatch, JobEnd, JobUpdate};
use crate::engine_process::{self, Limits};
use crate::free_space;
use crate::inputs;
use crate::job_store::{JobPreset, PdfProtectPreset};
use crate::media_split;
use crate::output_file::{PublishError, ReservedOutput};
use crate::pdf_engine::PdfEngine;
use crate::pdf_info::{self, PdfError};

pub mod unlock;

/// The longest password, in UTF-8 bytes. AES-256 PDFs use at most 127 bytes of a password,
/// and qpdf writes a longer one into a PDF that neither it nor its first 127 bytes opens.
pub const MAX_PASSWORD_LEN: usize = 127;

/// Encrypting renders nothing, so even a very long document finishes well within this.
const PROTECT_LIMITS: Limits = Limits {
    timeout: Duration::from_secs(30 * 60),
    max_stdout: 64 * 1024,
    max_stderr: 256 * 1024,
};

/// For the checks, which read the file's structure, not its content.
const CHECK_LIMITS: Limits = Limits {
    timeout: Duration::from_secs(5 * 60),
    max_stdout: 64 * 1024,
    max_stderr: 256 * 1024,
};

/// A password the user typed, checked to be one that qpdf writes and reads back. It is
/// neither printed nor stored: its `Debug` hides it, and it has no `Display` or `Serialize`.
#[derive(Clone, PartialEq, Eq)]
pub struct Password(String);

impl Password {
    pub fn new(text: String) -> Result<Self, String> {
        if text.is_empty() {
            return Err("Type a password.".into());
        }
        if text.chars().any(char::is_control) {
            return Err(
                "A password cannot hold line breaks, tabs or other control characters.".into(),
            );
        }
        if text.len() > MAX_PASSWORD_LEN {
            return Err(format!(
                "This password is too long. A PDF password can be up to {MAX_PASSWORD_LEN} \
                 bytes: {MAX_PASSWORD_LEN} English letters, or about 60 Arabic ones."
            ));
        }
        Ok(Self(text))
    }

    /// The password as qpdf's `--password-file=-` reads it: one line.
    fn line(&self) -> Vec<u8> {
        format!("{}\n", self.0).into_bytes()
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(hidden)")
    }
}

/// What someone who opens the new PDF with its password may do: stored as
/// `{"print":true,"copy":false,"edit":false}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Permissions {
    pub print: bool,
    /// Copying text and pictures; screen readers may always read the text.
    pub copy: bool,
    /// Changing pages, comments and form fields.
    pub edit: bool,
}

/// Protects the PDF at `index` of selection `generation` with `password`, allowing
/// `permissions`, in a new PDF next to it. Returns the job's ID, which Cancel names, like
/// `start_conversion`.
#[tauri::command]
// Tauri passes each command argument separately.
#[allow(clippy::too_many_arguments)]
pub fn start_pdf_protect(
    window: tauri::WebviewWindow,
    generation: u64,
    index: usize,
    password: String,
    permissions: Permissions,
    channel: Channel<crate::ConvertEvent>,
    selection: tauri::State<'_, crate::InputSelection>,
    jobs: tauri::State<'_, convert_job::ActiveJob>,
) -> Result<u64, String> {
    if window.label() != crate::MAIN_WINDOW {
        return Err("PDFs can only be protected in the main window.".into());
    }
    let password = Password::new(password)?;
    let source = selection.source(index, generation)?;
    if !inputs::has_pdf_extension(&source) {
        return Err("Only a PDF can be protected with a password.".into());
    }
    let slot = jobs.begin(1)?;
    let plan = crate::Plan::New {
        source,
        also: Vec::new(),
        pages: Vec::new(),
        preset: JobPreset::PdfProtect(PdfProtectPreset {
            pdf_protect: permissions,
        }),
        track: None,
    };
    crate::spawn_job_with_password(window, slot, plan, Some(password), channel)
}

/// The fixed argument vector for protecting `source` into `output`. The options, password
/// included, come from stdin: see [`protect_input`].
pub fn protect_args(source: &Path, output: &Path) -> Result<Vec<OsString>, PdfError> {
    Ok(vec![
        "--no-warn".into(),
        "--stream-data=preserve".into(),
        "@-".into(),
        pdf_info::engine_path(source)?.into_os_string(),
        pdf_info::engine_path(output)?.into_os_string(),
    ])
}

/// The encryption options qpdf reads from stdin, one per line: AES-256 with `password` to
/// open, `owner` to lift the refusals, and whatever `permissions` refuses.
fn protect_input(password: &Password, owner: &str, permissions: Permissions) -> Vec<u8> {
    let mut lines = vec![
        "--encrypt".to_string(),
        format!("--user-password={}", password.0),
        format!("--owner-password={owner}"),
        "--bits=256".into(),
    ];
    if !permissions.print {
        lines.push("--print=none".into());
    }
    if !permissions.copy {
        lines.push("--extract=n".into());
    }
    if !permissions.edit {
        lines.push("--modify=none".into());
    }
    lines.push("--".into());
    let mut input = lines.join("\n");
    input.push('\n');
    input.into_bytes()
}

/// A fresh owner password: 32 bytes that `fill` draws, as hex, or `None` if it could not.
/// It is used once and never kept.
fn owner_password(fill: impl FnOnce(&mut [u8]) -> bool) -> Option<String> {
    let mut bytes = [0u8; 32];
    fill(&mut bytes).then(|| bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Fills `bytes` from the operating system's cryptographic random number generator.
#[cfg(windows)]
fn system_random(bytes: &mut [u8]) -> bool {
    use windows_sys::Win32::Security::Cryptography::{
        BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
    };
    let Ok(len) = u32::try_from(bytes.len()) else {
        return false;
    };
    // SAFETY: with a null algorithm handle, BCRYPT_USE_SYSTEM_PREFERRED_RNG draws from the
    // system's preferred generator. `bytes` is valid for writes of `len` bytes.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            len,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    // NT_SUCCESS: a status that is not negative.
    status >= 0
}

/// No cryptographic generator is wired up off Windows, where engines do not run either.
#[cfg(not(windows))]
fn system_random(_: &mut [u8]) -> bool {
    false
}

/// What qpdf's `--show-encryption --show-npages` says about a PDF opened with its password.
#[derive(Debug, Default, PartialEq, Eq)]
struct Shown {
    pages: Option<u32>,
    /// AES-256, revision 6, for streams, strings and embedded files.
    aes_256: bool,
    print: Option<bool>,
    copy: Option<bool>,
    edit: Option<bool>,
}

/// Reads qpdf's report. Only the lines named here are read; the report also holds the
/// password, which is never kept or shown.
fn read_shown(stdout: &[u8]) -> Shown {
    let text = String::from_utf8_lossy(stdout);
    let mut shown = Shown::default();
    let mut revision_6 = false;
    let mut aes = 0;
    for line in text.lines() {
        let line = line.trim_end();
        if !line.is_empty() && line.bytes().all(|b| b.is_ascii_digit()) {
            shown.pages = line.parse().ok();
            continue;
        }
        if line == "R = 6" {
            revision_6 = true;
            continue;
        }
        let Some((name, value)) = line.split_once(": ") else {
            continue;
        };
        let allowed = match value {
            "allowed" => Some(true),
            "not allowed" => Some(false),
            _ => None,
        };
        match name {
            "stream encryption method" | "string encryption method" | "file encryption method"
                if value == "AESv3" =>
            {
                aes += 1;
            }
            "print high resolution" => shown.print = allowed,
            "extract for any purpose" => shown.copy = allowed,
            "modify anything" => shown.edit = allowed,
            _ => {}
        }
    }
    shown.aes_256 = revision_6 && aes == 3;
    shown
}

/// Whether qpdf reads `path`, which opens, as encrypted.
fn is_encrypted(qpdf: &PdfEngine, path: &Path, cancel: &AtomicBool) -> Result<bool, String> {
    let args = vec![
        "--is-encrypted".into(),
        pdf_info::engine_path(path)
            .map_err(|error| error.to_string())?
            .into_os_string(),
    ];
    let output = engine_process::run_engine_watched(
        &qpdf.qpdf(),
        &args,
        &CHECK_LIMITS,
        &mut CancelWatch(cancel),
    )
    .map_err(|error| PdfError::Run(error).to_string())?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(2) => Ok(false),
        other => Err(PdfError::EngineFailed(other).to_string()),
    }
}

/// Checks the new PDF at `path`: it needs `password` to open, opens with it, holds `pages`
/// pages, uses AES-256, allows what `permissions` allows and passes qpdf's check. Says why
/// it is not kept. qpdf's reports hold the password, so none of them is ever repeated.
fn check_protected(
    qpdf: &PdfEngine,
    path: &Path,
    password: &Password,
    pages: u32,
    permissions: Permissions,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let target = pdf_info::engine_path(path)
        .map_err(|error| error.to_string())?
        .into_os_string();
    let not_checked = |error: engine_process::RunError| {
        format!("The new PDF could not be checked. {}", PdfError::Run(error))
    };
    let needs = engine_process::run_engine_watched(
        &qpdf.qpdf(),
        &["--requires-password".into(), target.clone()],
        &CHECK_LIMITS,
        &mut CancelWatch(cancel),
    )
    .map_err(not_checked)?;
    if needs.status.code() != Some(0) {
        return Err("The new PDF opens without the password, so it was not kept.".into());
    }
    let shown = engine_process::run_engine_fed(
        &qpdf.qpdf(),
        &[
            "--password-file=-".into(),
            "--show-encryption".into(),
            "--show-npages".into(),
            target.clone(),
        ],
        &password.line(),
        &CHECK_LIMITS,
        &mut CancelWatch(cancel),
    )
    .map_err(not_checked)?;
    // 3: done, with warnings about a file qpdf repaired as it read it.
    if !matches!(shown.status.code(), Some(0 | 3)) {
        return Err("The new PDF does not open with the password, so it was not kept.".into());
    }
    let shown = read_shown(&shown.stdout);
    if !shown.aes_256 {
        return Err("The new PDF is not encrypted with AES-256, so it was not kept.".into());
    }
    if shown.pages != Some(pages) {
        return Err(format!(
            "The new PDF does not have the original's {pages} pages, so it was not kept."
        ));
    }
    let allows = (shown.print, shown.copy, shown.edit);
    let chosen = (
        Some(permissions.print),
        Some(permissions.copy),
        Some(permissions.edit),
    );
    if allows != chosen {
        return Err("The new PDF does not allow what was chosen, so it was not kept.".into());
    }
    let checked = engine_process::run_engine_fed(
        &qpdf.qpdf(),
        &["--password-file=-".into(), "--check".into(), target],
        &password.line(),
        &CHECK_LIMITS,
        &mut CancelWatch(cancel),
    )
    .map_err(not_checked)?;
    // 3: no errors, only warnings, as for a file qpdf repaired as it read it. 2: errors, such
    // as content that cannot be decoded.
    if !matches!(checked.status.code(), Some(0 | 3)) {
        return Err(
            "The new PDF has damaged content, so it was not kept. The original may be damaged."
                .into(),
        );
    }
    Ok(())
}

/// Protects `source` with `password` in a new PDF next to it, allowing `permissions`.
/// Without a password, as when a job is retried from history, nothing is done. `reserved`
/// is told about the temporary output before qpdf writes to it, so a crash leaves it
/// recorded for cleanup.
pub fn run(
    qpdf: &PdfEngine,
    source: &Path,
    permissions: Permissions,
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
            "Convertit does not keep passwords, so type the password again to protect this PDF."
                .into(),
        );
    };
    let pages = match pdf_info::page_count_watched(qpdf, source, &mut CancelWatch(cancel)) {
        Ok(info) if info.pages == 0 => return stop("This PDF has no pages.".into()),
        Ok(info) => info.pages,
        Err(PdfError::PasswordRequired) => {
            return stop("This PDF already has a password.".into());
        }
        Err(error) => return stop(error.to_string()),
    };
    match is_encrypted(qpdf, source, cancel) {
        Ok(false) => {}
        Ok(true) => {
            return stop(
                "This PDF is already protected: it limits what can be done with it. Protecting \
                 it again would remove those limits."
                    .into(),
            );
        }
        Err(message) => return stop(message),
    }
    // Drawn before anything is written, so a failure leaves nothing behind.
    let Some(owner) = owner_password(system_random) else {
        return stop(
            "Convertit could not draw a random password from Windows, so nothing was written."
                .into(),
        );
    };
    let Some(dir) = source.parent() else {
        return stop("The file has no folder.".into());
    };
    // The new PDF holds the source's content, encrypted: about as large as the source.
    if let Err(message) = free_space::check(dir, fs::metadata(source).ok().map(|m| m.len())) {
        return stop(message);
    }
    if cancelled() {
        return JobEnd::Cancelled { cleaned: true };
    }
    let not_created = |error: PublishError| {
        format!("The protected PDF could not be created next to the file. {error}")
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
    let args = match protect_args(source, reserved.temp_path()) {
        Ok(args) => args,
        Err(error) => return convert_job::discard(reserved, cancel, error.to_string()),
    };
    let input = protect_input(password, &owner, permissions);
    drop(owner);

    // qpdf is about to write the new PDF.
    report(JobUpdate::Cutting);
    let run = engine_process::run_engine_fed(
        &qpdf.qpdf(),
        &args,
        &input,
        &PROTECT_LIMITS,
        &mut CancelWatch(cancel),
    );
    drop(input);
    match run {
        // 3: done, with warnings about a file qpdf repaired as it read it.
        Ok(output) if matches!(output.status.code(), Some(0 | 3)) => {}
        Ok(_) => {
            let message = "The PDF engine could not protect this PDF.".to_string();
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
    if let Err(message) = check_protected(
        qpdf,
        reserved.temp_path(),
        password,
        pages,
        permissions,
        cancel,
    ) {
        return convert_job::discard(reserved, cancel, message);
    }
    if cancelled() {
        return convert_job::discard(reserved, cancel, String::new());
    }
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    // Planned from a name in another folder, so the planner does not skip the name as the
    // source's own.
    let named = PathBuf::from("protected").join(media_split::named_part(&stem, "protected", "pdf"));
    convert_job::publish_planned(reserved, dir, &named, "pdf")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf_info::test_pdf::{self, TempDir, pages_of};

    pub(super) const ARABIC: &str = "\u{643}\u{644}\u{645}\u{629} \u{633}\u{631}";
    pub(super) const ALL: Permissions = Permissions {
        print: true,
        copy: true,
        edit: true,
    };
    pub(super) const NONE: Permissions = Permissions {
        print: false,
        copy: false,
        edit: false,
    };

    pub(super) fn password(text: &str) -> Password {
        Password::new(text.into()).unwrap()
    }

    #[test]
    fn a_password_is_one_line_of_1_to_127_bytes() {
        for good in [
            "a",
            " spaces around ",
            "a=b --user-password=x @-",
            ARABIC,
            &"a".repeat(127),
            // 63 Arabic letters are 126 bytes.
            &"\u{628}".repeat(63),
        ] {
            assert_eq!(Password::new(good.into()).unwrap().0, good);
        }
        assert_eq!(
            Password::new(String::new()).unwrap_err(),
            "Type a password."
        );
        for control in ["a\nb", "a\r", "\tab", "a\0", "a\u{7f}", "a\u{85}"] {
            assert_eq!(
                Password::new(control.into()).unwrap_err(),
                "A password cannot hold line breaks, tabs or other control characters.",
                "{control:?}"
            );
        }
        for long in ["a".repeat(128), "\u{628}".repeat(64)] {
            assert!(
                Password::new(long)
                    .unwrap_err()
                    .starts_with("This password is too long.")
            );
        }
    }

    #[test]
    fn a_password_is_never_printed() {
        let secret = password("hunter2 \u{645}");
        assert_eq!(format!("{secret:?}"), "Password(hidden)");
        assert_eq!(format!("{:?}", Some(&secret)), "Some(Password(hidden))");
    }

    #[test]
    fn permissions_are_stored_by_name_and_nothing_else_is_accepted() {
        let chosen = Permissions {
            print: true,
            copy: false,
            edit: false,
        };
        let text = serde_json::to_string(&chosen).unwrap();
        assert_eq!(text, r#"{"print":true,"copy":false,"edit":false}"#);
        assert_eq!(serde_json::from_str::<Permissions>(&text).unwrap(), chosen);
        for refused in [
            r#"{"print":true,"copy":true}"#,
            r#"{"print":true,"copy":true,"edit":true,"password":"x"}"#,
            r#"{"print":"yes","copy":true,"edit":true}"#,
            r#""all""#,
        ] {
            assert!(
                serde_json::from_str::<Permissions>(refused).is_err(),
                "{refused}"
            );
        }
    }

    /// The password and the owner password reach qpdf on stdin, never in its arguments.
    #[test]
    fn the_password_is_never_an_argument() {
        let secret = password("s3cret \u{645}");
        let args = protect_args(
            Path::new(r"C:\docs\report.pdf"),
            Path::new(r"C:\docs\report.tmp"),
        )
        .unwrap();
        assert_eq!(
            args,
            [
                "--no-warn",
                "--stream-data=preserve",
                "@-",
                r"C:\docs\report.pdf",
                r"C:\docs\report.tmp"
            ]
        );
        let owner = owner_password(system_random).unwrap();
        let input = protect_input(&secret, &owner, ALL);
        for arg in &args {
            let arg = arg.to_string_lossy();
            assert!(!arg.contains("s3cret") && !arg.contains(&owner), "{arg}");
        }
        assert_eq!(
            String::from_utf8(input).unwrap(),
            format!(
                "--encrypt\n--user-password=s3cret \u{645}\n--owner-password={owner}\n--bits=256\n--\n"
            )
        );
        let input = protect_input(&secret, "o", NONE);
        assert!(
            String::from_utf8(input)
                .unwrap()
                .ends_with("--bits=256\n--print=none\n--extract=n\n--modify=none\n--\n")
        );
    }

    #[test]
    fn an_owner_password_is_32_random_bytes_from_the_system_or_none() {
        let first = owner_password(system_random).unwrap();
        let second = owner_password(system_random).unwrap();
        assert_ne!(first, second);
        for owner in [&first, &second] {
            assert_eq!(owner.len(), 64);
            assert!(owner.bytes().all(|b| b.is_ascii_hexdigit()));
        }
        let counting = owner_password(|bytes| {
            for (byte, n) in bytes.iter_mut().zip(0u8..) {
                *byte = n;
            }
            true
        });
        assert_eq!(
            counting.unwrap(),
            "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"
        );
        // A generator that fails gives no password at all, not a weak one.
        assert_eq!(owner_password(|_| false), None);
    }

    #[test]
    fn only_the_lines_that_matter_are_read_from_the_report() {
        let report = "3\nR = 6\nP = -3392\nUser password = 42\nSupplied password is user password\n\
            extract for accessibility: allowed\nextract for any purpose: not allowed\n\
            print low resolution: not allowed\nprint high resolution: not allowed\n\
            modify anything: allowed\nstream encryption method: AESv3\n\
            string encryption method: AESv3\nfile encryption method: AESv3\n";
        assert_eq!(
            read_shown(report.as_bytes()),
            Shown {
                pages: Some(3),
                aes_256: true,
                print: Some(false),
                copy: Some(false),
                edit: Some(true),
            }
        );
        // Weaker encryption, or any part of it, is not AES-256.
        let weaker = report.replace("R = 6", "R = 4");
        assert!(!read_shown(weaker.as_bytes()).aes_256);
        let weaker = report.replace(
            "string encryption method: AESv3",
            "string encryption method: RC4",
        );
        assert!(!read_shown(weaker.as_bytes()).aes_256);
        assert_eq!(read_shown(b""), Shown::default());
    }

    pub(super) fn protect(
        engine: &PdfEngine,
        source: &Path,
        secret: Option<&Password>,
        permissions: Permissions,
    ) -> JobEnd {
        run(
            engine,
            source,
            permissions,
            secret,
            &AtomicBool::new(false),
            &mut |_| Ok(()),
            &mut |_| {},
        )
    }

    pub(super) fn finished(end: JobEnd) -> PathBuf {
        let JobEnd::Finished { output, .. } = end else {
            panic!("{end:?}")
        };
        output
    }

    pub(super) fn failed(end: JobEnd) -> String {
        let JobEnd::Failed { message, cleaned } = end else {
            panic!("{end:?}")
        };
        assert!(cleaned);
        message
    }

    const TEST_LIMITS: Limits = Limits {
        timeout: Duration::from_secs(60),
        max_stdout: 16 * 1024 * 1024,
        max_stderr: 1024 * 1024,
    };

    /// Runs qpdf with `args` on `path`, giving it `secret` as its password on stdin.
    pub(super) fn qpdf_with(
        engine: &PdfEngine,
        args: &[&str],
        path: &Path,
        secret: &str,
    ) -> engine_process::EngineOutput {
        let mut args: Vec<OsString> = args.iter().map(OsString::from).collect();
        args.insert(0, "--password-file=-".into());
        args.push(pdf_info::engine_path(path).unwrap().into());
        engine_process::run_engine_fed(
            &engine.qpdf(),
            &args,
            format!("{secret}\n").as_bytes(),
            &TEST_LIMITS,
            &mut engine_process::NoWatch,
        )
        .unwrap()
    }

    /// Each page's content stream, decoded, in page order, read with `secret`.
    pub(super) fn contents_of(engine: &PdfEngine, path: &Path, secret: &str) -> Vec<String> {
        let output = qpdf_with(
            engine,
            &[
                "--json",
                "--json-key=pages",
                "--json-key=qpdf",
                "--json-stream-data=inline",
                "--decode-level=all",
            ],
            path,
            secret,
        );
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let objects = &json["qpdf"][1];
        json["pages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|page| {
                let stream = page["contents"][0].as_str().unwrap();
                objects[format!("obj:{stream}")]["stream"]["data"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn real_engine_protects_with_aes_256_and_only_the_password_opens_it() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("protect");
        let source = temp.0.join("report ü.pdf");
        fs::write(
            &source,
            test_pdf::with_text(&[(201, 0), (202, 90), (203, 0)]),
        )
        .unwrap();
        let before = fs::read(&source).unwrap();

        let some = Permissions {
            print: true,
            copy: false,
            edit: true,
        };
        for (secret, permissions, name) in [
            (ARABIC.to_string(), ALL, "report ü protected.pdf"),
            ("a".repeat(127), NONE, "report ü protected (1).pdf"),
            (
                " =@- spaces ".to_string(),
                some,
                "report ü protected (2).pdf",
            ),
        ] {
            let mut updates = Vec::new();
            let end = run(
                &engine,
                &source,
                permissions,
                Some(&password(&secret)),
                &AtomicBool::new(false),
                &mut |_| Ok(()),
                &mut |update| updates.push(update),
            );
            let output = finished(end);
            assert_eq!(output, temp.0.join(name));
            assert_eq!(updates, [JobUpdate::Cutting, JobUpdate::Validating]);

            // It needs the password, and only the password opens it.
            assert_eq!(
                pdf_info::page_count(&engine, &output).unwrap_err(),
                PdfError::PasswordRequired
            );
            let wrong = qpdf_with(&engine, &["--show-npages"], &output, "wrong");
            assert_eq!(wrong.status.code(), Some(2));
            let checked = qpdf_with(&engine, &["--check"], &output, &secret);
            assert_eq!(checked.status.code(), Some(0), "{checked:?}");

            let shown = qpdf_with(
                &engine,
                &["--show-encryption", "--show-npages"],
                &output,
                &secret,
            );
            let shown = read_shown(&shown.stdout);
            assert!(shown.aes_256);
            assert_eq!(shown.pages, Some(3));
            assert_eq!(
                (shown.print, shown.copy, shown.edit),
                (
                    Some(permissions.print),
                    Some(permissions.copy),
                    Some(permissions.edit)
                )
            );
            // The pages are the source's, as they were.
            assert_eq!(
                contents_of(&engine, &output, &secret),
                contents_of(&engine, &source, "")
            );
        }
        assert_eq!(fs::read(&source).unwrap(), before);
        assert_eq!(pages_of(&engine, &source).len(), 3);
    }

    pub(super) fn encrypt(engine: &PdfEngine, source: &Path, target: &Path, user: &str) {
        let args: Vec<OsString> = vec![
            "--encrypt".into(),
            format!("--user-password={user}").into(),
            "--owner-password=owner".into(),
            "--bits=256".into(),
            "--print=none".into(),
            "--".into(),
            source.into(),
            target.into(),
        ];
        let output = engine_process::run_engine(&engine.qpdf(), &args, &TEST_LIMITS).unwrap();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
    }

    pub(super) fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn real_engine_refuses_a_pdf_that_is_already_encrypted_and_writes_nothing() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("protect-encrypted");
        let plain = temp.0.join("plain.pdf");
        fs::write(&plain, test_pdf::sized(&[(201, 0), (202, 0)])).unwrap();
        let locked = temp.0.join("locked.pdf");
        encrypt(&engine, &plain, &locked, "user");
        let restricted = temp.0.join("restricted.pdf");
        encrypt(&engine, &plain, &restricted, "");
        let names = names_in(&temp.0);
        let secret = password("new password");

        assert_eq!(
            failed(protect(&engine, &locked, Some(&secret), ALL)),
            "This PDF already has a password."
        );
        assert!(
            failed(protect(&engine, &restricted, Some(&secret), ALL))
                .starts_with("This PDF is already protected")
        );
        assert_eq!(names_in(&temp.0), names);
    }

    #[test]
    fn real_engine_asks_for_the_password_again_and_never_says_it() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("protect-refused");
        let source = temp.0.join("plain.pdf");
        fs::write(&source, test_pdf::sized(&[(201, 0)])).unwrap();
        let damaged = temp.0.join("damaged.pdf");
        fs::write(&damaged, b"%PDF-1.7\nnot really\n").unwrap();
        let names = names_in(&temp.0);

        // Retried from history: no password, so nothing is done.
        assert_eq!(
            failed(protect(&engine, &source, None, ALL)),
            "Convertit does not keep passwords, so type the password again to protect this PDF."
        );
        // A failure never repeats the password.
        let secret = password("never-shown");
        let message = failed(protect(&engine, &damaged, Some(&secret), ALL));
        assert!(!message.contains("never-shown"), "{message}");
        assert_eq!(names_in(&temp.0), names);
    }

    /// A page tree qpdf reads, around content that is not the Flate data it claims to be.
    fn with_damaged_content() -> Vec<u8> {
        let content = "this is not zlib data at all";
        test_pdf::of_objects(&[
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R >>".into(),
            format!(
                "<< /Length {} /Filter /FlateDecode >>\nstream\n{content}\nendstream",
                content.len()
            ),
        ])
    }

    #[test]
    fn real_engine_keeps_no_protected_copy_of_damaged_content() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("protect-damaged");
        let source = temp.0.join("damaged.pdf");
        fs::write(&source, with_damaged_content()).unwrap();
        // Its pages can be counted, so only the check finds the damage.
        assert_eq!(pdf_info::page_count(&engine, &source).unwrap().pages, 1);
        let names = names_in(&temp.0);
        let secret = password("kept-out-of-messages");
        let message = failed(protect(&engine, &source, Some(&secret), ALL));
        assert_eq!(
            message,
            "The new PDF has damaged content, so it was not kept. The original may be damaged."
        );
        assert_eq!(names_in(&temp.0), names);
    }

    #[test]
    fn real_engine_cancelled_protection_leaves_only_the_source() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("protect-cancel");
        let big = temp.0.join("big.pdf");
        fs::write(&big, test_pdf::build(20_000, true)).unwrap();
        let small = temp.0.join("small.pdf");
        fs::write(&small, test_pdf::sized(&[(201, 0)])).unwrap();
        let names = names_in(&temp.0);

        // While qpdf encrypts, its password already given: cancelled from another thread a
        // moment after it was started.
        let cancel = AtomicBool::new(false);
        let cutting = AtomicBool::new(false);
        let end = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !cutting.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                std::thread::sleep(Duration::from_millis(200));
                cancel.store(true, Ordering::SeqCst);
            });
            let end = run(
                &engine,
                &big,
                ALL,
                Some(&password("pw")),
                &cancel,
                &mut |_| Ok(()),
                &mut |update| {
                    if update == JobUpdate::Cutting {
                        cutting.store(true, Ordering::SeqCst);
                    }
                },
            );
            // Lets the canceller end even if the run ended before encrypting.
            cutting.store(true, Ordering::SeqCst);
            end
        });
        assert_eq!(end, JobEnd::Cancelled { cleaned: true });
        assert_eq!(names_in(&temp.0), names);

        // Once the encrypted file is written and is about to be checked.
        let cancel = AtomicBool::new(false);
        let end = run(
            &engine,
            &small,
            ALL,
            Some(&password("pw")),
            &cancel,
            &mut |_| Ok(()),
            &mut |update| {
                if update == JobUpdate::Validating {
                    cancel.store(true, Ordering::SeqCst);
                }
            },
        );
        assert_eq!(end, JobEnd::Cancelled { cleaned: true });
        assert_eq!(names_in(&temp.0), names);
    }
}
