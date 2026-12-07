//! Changes the pages of one PDF into a new PDF next to it (#128): for now, rotates the
//! chosen pages.
//!
//! Nothing is rendered: qpdf copies every stream byte for byte, neither decoding nor
//! recompressing it, and changes only each chosen page's `/Rotate` entry, adding the turn to
//! any rotation the page already has or inherits:
//!
//! ```text
//! qpdf --no-warn --stream-data=preserve --rotate=+90:<pages> <source> <temporary file>
//! ```
//!
//! The pages are typed as for merging (see `pdf_pages`) and checked against the source's
//! page count before anything is written. A page picked twice is turned once. The new PDF
//! must hold as many pages as the source; it is published as `<stem> rotated.pdf`, or the
//! first free name after it. The source is only read.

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
use crate::job_store::{JobPreset, PdfEditPreset};
use crate::media_split;
use crate::output_file::{PublishError, ReservedOutput};
use crate::pdf_engine::PdfEngine;
use crate::pdf_info::{self, PdfError};
use crate::pdf_pages::{self, PageSelection, SelectionError};

/// Changing page entries renders nothing, so even a very long document finishes well
/// within this.
const EDIT_LIMITS: Limits = Limits {
    timeout: Duration::from_secs(30 * 60),
    max_stdout: 64 * 1024,
    max_stderr: 256 * 1024,
};

/// A clockwise turn of a quarter, a half or three quarters, stored as its degrees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub enum Turn {
    Quarter,
    Half,
    ThreeQuarters,
}

impl Turn {
    pub fn degrees(self) -> u16 {
        match self {
            Self::Quarter => 90,
            Self::Half => 180,
            Self::ThreeQuarters => 270,
        }
    }
}

impl From<Turn> for u16 {
    fn from(turn: Turn) -> Self {
        turn.degrees()
    }
}

impl TryFrom<u16> for Turn {
    type Error = String;

    fn try_from(degrees: u16) -> Result<Self, Self::Error> {
        match degrees {
            90 => Ok(Self::Quarter),
            180 => Ok(Self::Half),
            270 => Ok(Self::ThreeQuarters),
            other => Err(format!(
                "Pages turn by 90, 180 or 270 degrees, not {other}."
            )),
        }
    }
}

/// What to do with the chosen pages: stored as `{"rotate":90}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PageEdit {
    Rotate(Turn),
}

impl PageEdit {
    /// What the new PDF's name adds to the source's stem.
    fn label(self) -> &'static str {
        match self {
            Self::Rotate(_) => "rotated",
        }
    }
}

impl fmt::Display for PageEdit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rotate(turn) => write!(f, "rotate {}°", turn.degrees()),
        }
    }
}

/// Makes `edit` to `pages`, as typed (blank: every page), of the PDF at `index` of selection
/// `generation`, in a new PDF next to it. Returns the job's ID, which Cancel names, like
/// `start_conversion`. The job checks the pages against the PDF before it writes anything.
#[tauri::command]
// Tauri passes each command argument separately.
#[allow(clippy::too_many_arguments)]
pub fn start_pdf_edit(
    window: tauri::WebviewWindow,
    generation: u64,
    index: usize,
    edit: PageEdit,
    pages: String,
    channel: Channel<crate::ConvertEvent>,
    selection: tauri::State<'_, crate::InputSelection>,
    jobs: tauri::State<'_, convert_job::ActiveJob>,
) -> Result<u64, String> {
    if window.label() != crate::MAIN_WINDOW {
        return Err("PDF pages can only be changed in the main window.".into());
    }
    let source = selection.source(index, generation)?;
    check_request(&source, &pages)?;
    let slot = jobs.begin(1)?;
    let plan = crate::Plan::New {
        source,
        also: Vec::new(),
        pages: vec![pages],
        preset: JobPreset::PdfEdit(PdfEditPreset { pdf_edit: edit }),
        track: None,
    };
    crate::spawn_job(window, slot, plan, channel)
}

/// What can be refused before a job is claimed: a file that is not a PDF, and a page list
/// too long to read.
fn check_request(source: &Path, pages: &str) -> Result<(), String> {
    if pages.len() > pdf_pages::MAX_SELECTION_LEN {
        return Err(SelectionError::TooLong.to_string());
    }
    if !inputs::has_pdf_extension(source) {
        return Err("Only a PDF's pages can be changed.".into());
    }
    Ok(())
}

/// The fixed argument vector for making `edit` to `pages` of `source` in `output`.
pub fn edit_args(
    source: &Path,
    edit: PageEdit,
    pages: &PageSelection,
    output: &Path,
) -> Result<Vec<OsString>, PdfError> {
    let change = match edit {
        PageEdit::Rotate(turn) => {
            format!(
                "--rotate=+{}:{}",
                turn.degrees(),
                pages.distinct().to_qpdf()
            )
        }
    };
    Ok(vec![
        "--no-warn".into(),
        "--stream-data=preserve".into(),
        change.into(),
        pdf_info::engine_path(source)?.into_os_string(),
        pdf_info::engine_path(output)?.into_os_string(),
    ])
}

/// Makes `edit` to the pages `pages` names, as typed, of `source`, in a new PDF next to it.
/// `reserved` is told about the temporary output before qpdf writes to it, so a crash
/// leaves it recorded for cleanup.
pub fn run(
    qpdf: &PdfEngine,
    source: &Path,
    edit: PageEdit,
    pages: &str,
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
    let count = match pdf_info::page_count_watched(qpdf, source, &mut CancelWatch(cancel)) {
        Ok(info) if info.pages == 0 => return stop("This PDF has no pages.".into()),
        Ok(info) => info.pages,
        Err(error) => return stop(error.to_string()),
    };
    let selection = match PageSelection::parse(pages, count) {
        Ok(selection) => selection,
        Err(error) => return stop(error.to_string()),
    };
    let Some(dir) = source.parent() else {
        return stop("The file has no folder.".into());
    };
    // The new PDF holds the source's pages: about as large as the source.
    if let Err(message) = free_space::check(dir, fs::metadata(source).ok().map(|m| m.len())) {
        return stop(message);
    }
    if cancelled() {
        return JobEnd::Cancelled { cleaned: true };
    }
    let not_created =
        |error: PublishError| format!("The new PDF could not be created next to the file. {error}");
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
    let args = match edit_args(source, edit, &selection, reserved.temp_path()) {
        Ok(args) => args,
        Err(error) => return convert_job::discard(reserved, cancel, error.to_string()),
    };

    // qpdf is about to write the new PDF.
    report(JobUpdate::Cutting);
    let run = engine_process::run_engine_watched(
        &qpdf.qpdf(),
        &args,
        &EDIT_LIMITS,
        &mut CancelWatch(cancel),
    );
    match run {
        // 3: done, with warnings about a file qpdf repaired as it read it.
        Ok(output) if matches!(output.status.code(), Some(0 | 3)) => {}
        Ok(_) => {
            let message = format!("The PDF engine could not {edit} these pages.");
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
    let checked =
        pdf_info::page_count_watched(qpdf, reserved.temp_path(), &mut CancelWatch(cancel));
    let message = match checked {
        Ok(info) if info.pages == count => None,
        Ok(info) => Some(format!(
            "The new PDF has {} pages instead of {count}, so it was not kept.",
            info.pages
        )),
        Err(error) => Some(format!("The new PDF could not be checked. {error}")),
    };
    if let Some(message) = message {
        return convert_job::discard(reserved, cancel, message);
    }
    if cancelled() {
        return convert_job::discard(reserved, cancel, String::new());
    }
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    // Planned from a name in another folder, so the planner does not skip the name as the
    // source's own.
    let named = PathBuf::from("pages").join(media_split::named_part(&stem, edit.label(), "pdf"));
    convert_job::publish_planned(reserved, dir, &named, "pdf")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf_info::test_pdf::{self, TempDir, pages_of};

    const QUARTER: PageEdit = PageEdit::Rotate(Turn::Quarter);

    #[test]
    fn turns_are_stored_as_degrees_and_nothing_else_is_accepted() {
        for (turn, degrees) in [
            (Turn::Quarter, 90),
            (Turn::Half, 180),
            (Turn::ThreeQuarters, 270),
        ] {
            let edit = PageEdit::Rotate(turn);
            let text = serde_json::to_string(&edit).unwrap();
            assert_eq!(text, format!(r#"{{"rotate":{degrees}}}"#));
            assert_eq!(serde_json::from_str::<PageEdit>(&text).unwrap(), edit);
        }
        for refused in [
            r#"{"rotate":0}"#,
            r#"{"rotate":45}"#,
            r#"{"rotate":360}"#,
            r#"{"rotate":-90}"#,
            r#"{"rotate":"90"}"#,
            r#""rotate""#,
            r#"{"turn":90}"#,
        ] {
            assert!(
                serde_json::from_str::<PageEdit>(refused).is_err(),
                "{refused}"
            );
        }
    }

    #[test]
    fn only_a_pdf_and_a_readable_page_list_are_accepted() {
        assert_eq!(check_request(Path::new(r"C:.PDF"), "1-3"), Ok(()));
        assert_eq!(
            check_request(Path::new(r"C:.docx"), "1"),
            Err("Only a PDF's pages can be changed.".into())
        );
        let long = "1,".repeat(pdf_pages::MAX_SELECTION_LEN);
        assert_eq!(
            check_request(Path::new(r"C:.pdf"), &long),
            Err("This page list is too long.".into())
        );
    }

    #[test]
    fn arguments_turn_each_chosen_page_once() {
        let pages = PageSelection::parse("5, 3-1,2", 9).unwrap();
        let args = edit_args(
            Path::new(r"\\?\C:\docs\-a.pdf"),
            PageEdit::Rotate(Turn::ThreeQuarters),
            &pages,
            Path::new(r"\\?\C:\docs\.convertit-1-2.part"),
        )
        .unwrap();
        let expected: Vec<OsString> = [
            "--no-warn",
            "--stream-data=preserve",
            "--rotate=+270:1-3,5",
            r"C:\docs\-a.pdf",
            r"C:\docs\.convertit-1-2.part",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        assert_eq!(args, expected);
        assert_eq!(
            edit_args(Path::new("a.pdf"), QUARTER, &pages, Path::new(r"C:\b")),
            Err(PdfError::NotLocal)
        );
    }

    fn edit(engine: &PdfEngine, source: &Path, edit: PageEdit, pages: &str) -> JobEnd {
        run(
            engine,
            source,
            edit,
            pages,
            &AtomicBool::new(false),
            &mut |_| Ok(()),
            &mut |_| {},
        )
    }

    /// Each page's content stream as stored, not decoded, in page order.
    fn contents_of(engine: &PdfEngine, path: &Path) -> Vec<String> {
        let args: Vec<OsString> = vec![
            "--json".into(),
            "--json-key=pages".into(),
            "--json-key=qpdf".into(),
            "--json-stream-data=inline".into(),
            "--decode-level=none".into(),
            pdf_info::engine_path(path).unwrap().into(),
        ];
        let limits = Limits {
            timeout: Duration::from_secs(30),
            max_stdout: 16 * 1024 * 1024,
            max_stderr: 1024 * 1024,
        };
        let output = engine_process::run_engine(&engine.qpdf(), &args, &limits).unwrap();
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
    fn real_engine_turns_only_the_chosen_pages_and_keeps_their_content() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("rotate");
        let source = temp.0.join("report ü.pdf");
        // Pages that already have a rotation, and mixed page sizes.
        let pages = [(201, 0), (202, 90), (203, 270), (204, 0), (205, 180)];
        fs::write(&source, test_pdf::with_text(&pages)).unwrap();
        let before = fs::read(&source).unwrap();

        let mut updates = Vec::new();
        let end = run(
            &engine,
            &source,
            QUARTER,
            "3-2, 5, 2",
            &AtomicBool::new(false),
            &mut |_| Ok(()),
            &mut |update| updates.push(update),
        );
        let JobEnd::Finished { output, .. } = end else {
            panic!("{end:?}")
        };
        assert_eq!(output, temp.0.join("report ü rotated.pdf"));
        assert_eq!(updates, [JobUpdate::Cutting, JobUpdate::Validating]);
        // Page 2, picked twice, turned once; 270 + 90 comes round to 0.
        assert_eq!(
            pages_of(&engine, &output),
            [
                (201.0, 0),
                (202.0, 180),
                (203.0, 0),
                (204.0, 0),
                (205.0, 270)
            ]
        );
        assert_eq!(contents_of(&engine, &output), contents_of(&engine, &source));

        // Every page by a half turn, into the next free name.
        let end = edit(&engine, &source, PageEdit::Rotate(Turn::Half), "");
        let JobEnd::Finished { output, .. } = end else {
            panic!("{end:?}")
        };
        assert_eq!(output, temp.0.join("report ü rotated (1).pdf"));
        assert_eq!(
            pages_of(&engine, &output),
            [
                (201.0, 180),
                (202.0, 270),
                (203.0, 90),
                (204.0, 180),
                (205.0, 0)
            ]
        );
        assert_eq!(fs::read(&source).unwrap(), before);
    }

    #[test]
    fn real_engine_adds_to_a_rotation_pages_inherit() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("rotate-inherited");
        let source = temp.0.join("a.pdf");
        // Every page inherits a quarter turn from the page tree. Without a cross-reference
        // table, the offsets need not match the edited text.
        let text = String::from_utf8(test_pdf::build(3, false))
            .unwrap()
            .replace("/Rotate 0 ", "")
            .replace("/Type /Pages ", "/Type /Pages /Rotate 90 ");
        fs::write(&source, text).unwrap();
        let end = edit(&engine, &source, QUARTER, "2");
        let JobEnd::Finished { output, .. } = end else {
            panic!("{end:?}")
        };
        // Page 2 has its own half turn; the others still inherit the tree's quarter turn.
        assert_eq!(
            pages_of(&engine, &output),
            [(200.0, 0), (200.0, 180), (200.0, 0)]
        );
        let args: Vec<OsString> = vec![
            "--json".into(),
            "--json-key=qpdf".into(),
            pdf_info::engine_path(&output).unwrap().into(),
        ];
        let limits = Limits {
            timeout: Duration::from_secs(30),
            max_stdout: 1024 * 1024,
            max_stderr: 64 * 1024,
        };
        let json = engine_process::run_engine(&engine.qpdf(), &args, &limits).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
        let tree = json["qpdf"][1]
            .as_object()
            .unwrap()
            .values()
            .find(|object| object["value"]["/Type"] == "/Pages")
            .unwrap();
        assert_eq!(tree["value"]["/Rotate"], 90);
    }

    #[test]
    fn real_engine_cancelled_rotation_of_a_large_pdf_leaves_only_the_source() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("rotate-cancel");
        let big = temp.0.join("big.pdf");
        // Rewriting 80,000 pages keeps qpdf busy for several seconds.
        fs::write(&big, test_pdf::build(80_000, true)).unwrap();
        let before = fs::read(&big).unwrap();
        let cancel = AtomicBool::new(false);
        let ended = AtomicBool::new(false);
        let cancelled_at = std::sync::Mutex::new(None);
        let end = std::thread::scope(|scope| {
            scope.spawn(|| {
                // Cancels only once qpdf has written part of the new PDF, so it is still
                // running when the cancel arrives.
                while !ended.load(Ordering::SeqCst) {
                    let writing = fs::read_dir(&temp.0).unwrap().any(|entry| {
                        let entry = entry.unwrap();
                        entry.file_name().to_string_lossy().ends_with(".part")
                            && entry.metadata().is_ok_and(|data| data.len() > 0)
                    });
                    if writing {
                        *cancelled_at.lock().unwrap() = Some(std::time::Instant::now());
                        cancel.store(true, Ordering::SeqCst);
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            let end = run(
                &engine,
                &big,
                QUARTER,
                "",
                &cancel,
                &mut |_| Ok(()),
                &mut |_| {},
            );
            ended.store(true, Ordering::SeqCst);
            end
        });
        let finished = std::time::Instant::now();
        assert_eq!(end, JobEnd::Cancelled { cleaned: true });
        // qpdf was stopped, not waited for.
        let cancelled_at = cancelled_at.into_inner().unwrap().expect("never cancelled");
        let stopping = finished.duration_since(cancelled_at);
        assert!(stopping < Duration::from_secs(5), "{stopping:?}");
        let left: Vec<_> = fs::read_dir(&temp.0)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(left, std::slice::from_ref(&big));
        assert_eq!(fs::read(&big).unwrap(), before);
    }

    #[test]
    fn real_engine_refuses_pages_it_cannot_find_before_writing_anything() {
        let Some(engine) = test_pdf::engine() else {
            return;
        };
        let temp = TempDir::new("rotate-refused");
        let source = temp.0.join("a.pdf");
        fs::write(&source, test_pdf::build(3, true)).unwrap();
        let locked = temp.0.join("locked.pdf");
        let args: Vec<OsString> = vec![
            "--encrypt".into(),
            "--user-password=user".into(),
            "--owner-password=owner".into(),
            "--bits=256".into(),
            "--".into(),
            source.clone().into(),
            locked.clone().into(),
        ];
        let limits = Limits {
            timeout: Duration::from_secs(30),
            max_stdout: 4096,
            max_stderr: 4096,
        };
        let output = engine_process::run_engine(&engine.qpdf(), &args, &limits).unwrap();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let failed = |message: &str| JobEnd::Failed {
            message: message.into(),
            cleaned: true,
        };
        for (pages, message) in [
            ("2-4", "There is no page 4: this PDF has 3 pages."),
            ("0", "Pages are counted from 1."),
            (
                "z",
                "Type pages as numbers and ranges separated by commas, such as 1-3, 5.",
            ),
        ] {
            assert_eq!(edit(&engine, &source, QUARTER, pages), failed(message));
        }
        assert_eq!(
            edit(&engine, &locked, QUARTER, "1"),
            failed("This PDF is protected by a password, so Convertit cannot open it.")
        );
        let mut left: Vec<_> = fs::read_dir(&temp.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        left.sort();
        assert_eq!(left, ["a.pdf", "locked.pdf"]);
    }
}
