//! The Rename workspace's native side: its own file selection, the preview (#11), and
//! applying and undoing batches through the journal (#13).
//!
//! Chosen paths stay in Rust; the webview gets names and preview rows only. Previewing reads
//! each source folder's listing to find name collisions, and never writes anything. Applying
//! builds the preview again from the same rules and files, so the page never names a path.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use tauri::Manager;
use tauri_plugin_dialog::DialogExt;

use crate::inputs;
use crate::rename_apply::{self, JournalStore, PlannedRename, Recovered};
use crate::rename_preview::{
    self, CaseChange, FolderListing, NumberPosition, Numbering, RowStatus, Rule, SourceFile,
};

/// Most rules one preview accepts.
pub const MAX_RULES: usize = 20;
/// Longest text a rule field accepts, in characters.
pub const MAX_RULE_TEXT: usize = 255;
/// Widest zero padding for numbers.
pub const MAX_PAD_WIDTH: usize = 9;
/// Most names read from one folder listing. A folder with more is reported, not truncated.
pub const MAX_FOLDER_ENTRIES: usize = 100_000;

/// Files chosen for Rename. Separate from Convert's selection.
#[derive(Default)]
pub struct RenameSelection {
    paths: Mutex<Vec<PathBuf>>,
    picking: AtomicBool,
}

/// Clears the picking flag however the dialog command ends.
struct Picking<'a>(&'a AtomicBool);

impl Drop for Picking<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl RenameSelection {
    pub fn replace(&self, paths: Vec<PathBuf>) -> Result<(), String> {
        *self
            .paths
            .lock()
            .map_err(|_| "The Rename selection could not be updated.".to_string())? = paths;
        Ok(())
    }

    pub fn snapshot(&self) -> Result<Vec<PathBuf>, String> {
        self.paths
            .lock()
            .map(|paths| paths.clone())
            .map_err(|_| "The Rename selection could not be read.".to_string())
    }

    /// Follows the files to their new paths, unless another pick replaced them meanwhile.
    fn follow(&self, moved: &[(PathBuf, PathBuf)]) {
        if let Ok(mut paths) = self.paths.lock() {
            for path in paths.iter_mut() {
                if let Some((_, to)) = moved.iter().find(|(from, _)| from == path) {
                    *path = to.clone();
                }
            }
        }
    }
}

/// The rename journal, opened and recovered once at startup.
pub struct RenameJournal {
    store: JournalStore,
    /// Held while a batch is applied or undone, so two never overlap.
    busy: Mutex<()>,
    /// What startup recovery did, told to the page once.
    recovery: Mutex<Option<String>>,
}

impl RenameJournal {
    /// Opens the journal folder and settles any batch a crash interrupted. Runs before the
    /// window can rename anything.
    pub fn open(dir: PathBuf) -> Self {
        let store = JournalStore::new(dir);
        let report = rename_apply::recover(&store);
        Self {
            store,
            busy: Mutex::new(()),
            recovery: Mutex::new(recovery_text(&report)),
        }
    }
}

/// How many problem lines a message lists before summing up the rest.
const LISTED_PROBLEMS: usize = 3;

fn recovery_text(report: &[Recovered]) -> Option<String> {
    if report.is_empty() {
        return None;
    }
    let problems: Vec<&str> = report
        .iter()
        .flat_map(|batch| batch.problems.iter().map(String::as_str))
        .collect();
    if problems.is_empty() {
        return Some(
            "A rename was interrupted last time. Every file has its old name again.".into(),
        );
    }
    let more = problems.len().saturating_sub(LISTED_PROBLEMS);
    let mut text = format!(
        "A rename was interrupted last time and could not be fully put back. {}",
        problems[..problems.len().min(LISTED_PROBLEMS)].join(" ")
    );
    if more > 0 {
        text.push_str(&format!(" And {more} more."));
    }
    Some(text)
}

/// A rule as the page sends it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum RuleInput {
    #[serde(rename_all = "camelCase")]
    Replace {
        find: String,
        replace: String,
        case_sensitive: bool,
    },
    Prefix {
        text: String,
    },
    Suffix {
        text: String,
    },
    #[serde(rename_all = "camelCase")]
    Number {
        start: u64,
        step: u64,
        pad_width: usize,
        at_end: bool,
        separator: String,
    },
    Case {
        change: CaseInput,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CaseInput {
    Lower,
    Upper,
    Title,
}

/// Checks the page's rules and converts them. Bounds every field before any rule runs.
pub fn to_rules(input: &[RuleInput]) -> Result<Vec<Rule>, String> {
    if input.len() > MAX_RULES {
        return Err(format!("Use at most {MAX_RULES} rules."));
    }
    let text = |value: &String| -> Result<String, String> {
        if value.chars().count() > MAX_RULE_TEXT {
            Err(format!(
                "Rule text can be at most {MAX_RULE_TEXT} characters."
            ))
        } else {
            Ok(value.clone())
        }
    };
    input
        .iter()
        .map(|rule| {
            Ok(match rule {
                RuleInput::Replace {
                    find,
                    replace,
                    case_sensitive,
                } => Rule::Replace {
                    find: text(find)?,
                    replace: text(replace)?,
                    case_sensitive: *case_sensitive,
                },
                RuleInput::Prefix { text: value } => Rule::Prefix(text(value)?),
                RuleInput::Suffix { text: value } => Rule::Suffix(text(value)?),
                RuleInput::Number {
                    start,
                    step,
                    pad_width,
                    at_end,
                    separator,
                } => {
                    if *pad_width > MAX_PAD_WIDTH {
                        return Err(format!("Pad numbers to at most {MAX_PAD_WIDTH} digits."));
                    }
                    Rule::Number(Numbering {
                        start: *start,
                        step: *step,
                        pad_width: *pad_width,
                        position: if *at_end {
                            NumberPosition::Suffix
                        } else {
                            NumberPosition::Prefix
                        },
                        separator: text(separator)?,
                    })
                }
                RuleInput::Case { change } => Rule::Case(match change {
                    CaseInput::Lower => CaseChange::Lower,
                    CaseInput::Upper => CaseChange::Upper,
                    CaseInput::Title => CaseChange::Title,
                }),
            })
        })
        .collect()
}

/// One preview row for the page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RowOutput {
    pub original: String,
    pub proposed: String,
    /// `unchanged`, `ready`, `staged`, `conflict` or `invalid`.
    pub status: &'static str,
    /// Why a row is staged, in conflict or invalid.
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewOutput {
    pub rows: Vec<RowOutput>,
    /// No row blocks Apply and at least one row changes.
    pub can_apply: bool,
    /// Folders that could not be listed; their collisions with outside files are unknown.
    pub unlisted_folders: usize,
}

fn row_output(row: rename_preview::RowPreview) -> RowOutput {
    let (status, reason) = match row.status {
        RowStatus::Unchanged => ("unchanged", None),
        RowStatus::Ready => ("ready", None),
        RowStatus::NeedsStagedRename => (
            "staged",
            Some("Renamed in two steps (swap, cycle or case-only change)".to_string()),
        ),
        RowStatus::Conflict { reason } => ("conflict", Some(reason.to_string())),
        RowStatus::Invalid { reason } => ("invalid", Some(reason.to_string())),
    };
    RowOutput {
        original: row.original,
        proposed: row.proposed,
        status,
        reason,
    }
}

/// Lists one folder's names, without following links or reading files. `None` if the folder
/// cannot be listed or holds more than [`MAX_FOLDER_ENTRIES`] entries.
fn list_folder(folder: &Path) -> Option<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(folder).ok()? {
        let entry = entry.ok()?;
        if names.len() == MAX_FOLDER_ENTRIES {
            return None;
        }
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    Some(names)
}

/// Builds the preview for `paths`. Blocking: it lists each source folder once.
pub fn preview_paths(rules: &[Rule], paths: &[PathBuf]) -> PreviewOutput {
    let mut sources = Vec::with_capacity(paths.len());
    let mut folders: BTreeMap<PathBuf, String> = BTreeMap::new();
    for path in paths {
        let folder = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let folder_text = folder.to_string_lossy().into_owned();
        folders.entry(folder).or_insert_with(|| folder_text.clone());
        sources.push(SourceFile {
            folder: folder_text,
            name: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
        });
    }
    let mut unlisted_folders = 0;
    let listings: Vec<FolderListing> = folders
        .into_iter()
        .filter_map(|(folder, text)| match list_folder(&folder) {
            Some(names) => Some(FolderListing {
                folder: text,
                names,
            }),
            None => {
                unlisted_folders += 1;
                None
            }
        })
        .collect();
    let rows = rename_preview::preview(rules, &sources, &listings);
    let can_apply = rename_preview::can_apply(&rows)
        && unlisted_folders == 0
        && rows
            .iter()
            .any(|row| !matches!(row.status, RowStatus::Unchanged));
    PreviewOutput {
        rows: rows.into_iter().map(row_output).collect(),
        can_apply,
        unlisted_folders,
    }
}

/// What the Rename file dialog returned.
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RenamePick {
    Chosen {
        count: usize,
        skipped: Option<String>,
    },
    Cancelled,
}

/// Classifies picked paths with the shared local-file policy; any file type is accepted.
///
/// `not_paths` counts dialog results that were not local paths at all; they are reported as
/// not on a local drive, also when nothing else could be used.
pub fn accept_picked(picked: &[PathBuf], not_paths: usize) -> Result<inputs::Accepted, String> {
    let mut accepted = inputs::classify_any_file(picked).map_err(str::to_string)?;
    accepted.skipped.not_local += not_paths;
    if accepted.paths.is_empty() {
        let summary = accepted.skipped.summary();
        return Err(summary.map_or_else(
            || "No files were chosen.".to_string(),
            |summary| format!("No files could be used. {summary}."),
        ));
    }
    Ok(accepted)
}

const MAIN_WINDOW: &str = "main";
const BUSY_RENAMING: &str = "A rename or undo is already running.";

/// The renames the preview approves for `paths`, or why none can run.
fn planned(rules: &[Rule], paths: &[PathBuf]) -> Result<Vec<PlannedRename>, String> {
    let preview = preview_paths(rules, paths);
    if !preview.can_apply {
        return Err("The preview no longer allows renaming. Check it again.".into());
    }
    Ok(paths
        .iter()
        .zip(preview.rows)
        .filter(|(_, row)| row.status != "unchanged")
        .map(|(path, row)| PlannedRename {
            folder: path.parent().map(Path::to_path_buf).unwrap_or_default(),
            from: row.original,
            to: row.proposed,
        })
        .collect())
}

/// Checks the batch again and applies it. Returns how many files were renamed and where
/// they went.
fn apply_paths(
    store: &JournalStore,
    rules: &[Rule],
    paths: &[PathBuf],
) -> Result<(usize, Vec<(PathBuf, PathBuf)>), String> {
    let batch = planned(rules, paths)?;
    let applied = rename_apply::apply(store, &batch).map_err(|error| error.to_string())?;
    let moved = batch
        .iter()
        .map(|item| (item.folder.join(&item.from), item.folder.join(&item.to)))
        .collect();
    Ok((applied.renamed, moved))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenameStatus {
    /// How many files the batch that can be undone renamed.
    pub undo: Option<usize>,
    /// What startup recovery did; given once.
    pub recovery: Option<String>,
}

/// Whether a batch can be undone, and what startup recovery did.
#[tauri::command]
pub fn rename_status(
    window: tauri::WebviewWindow,
    journal: tauri::State<'_, RenameJournal>,
) -> Result<RenameStatus, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Rename is only available in the main window.".into());
    }
    let recovery = journal
        .recovery
        .lock()
        .ok()
        .and_then(|mut recovery| recovery.take());
    Ok(RenameStatus {
        undo: rename_apply::undoable(&journal.store).map(|batch| batch.renamed),
        recovery,
    })
}

/// Checks the preview of `rules` again and renames the chosen files. Only names change.
#[tauri::command]
pub async fn apply_renames(
    window: tauri::WebviewWindow,
    rules: Vec<RuleInput>,
) -> Result<usize, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Rename is only available in the main window.".into());
    }
    let rules = to_rules(&rules)?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let journal = app.state::<RenameJournal>();
        let _busy = journal.busy.try_lock().map_err(|_| BUSY_RENAMING)?;
        let selection = app.state::<RenameSelection>();
        let (renamed, moved) = apply_paths(&journal.store, &rules, &selection.snapshot()?)?;
        selection.follow(&moved);
        Ok(renamed)
    })
    .await
    .map_err(|_| "The rename could not be run.".to_string())?
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoOutput {
    pub restored: usize,
    /// One line per file that kept its new name, and why.
    pub skipped: Vec<String>,
}

/// Gives the files of the last batch their old names back, where that is still safe.
#[tauri::command]
pub async fn undo_renames(window: tauri::WebviewWindow) -> Result<UndoOutput, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Rename is only available in the main window.".into());
    }
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let journal = app.state::<RenameJournal>();
        let _busy = journal.busy.try_lock().map_err(|_| BUSY_RENAMING)?;
        let batch = rename_apply::undoable(&journal.store).ok_or("There is no rename to undo.")?;
        let report = rename_apply::undo(&journal.store, &batch.batch)?;
        app.state::<RenameSelection>().follow(&report.moved);
        Ok(UndoOutput {
            restored: report.restored,
            skipped: report.skipped,
        })
    })
    .await
    .map_err(|_| "The undo could not be run.".to_string())?
}

/// Opens the native dialog for Rename. Any file type is accepted; folders, links and files
/// that are not on a local drive are skipped. Cancelling keeps the previous selection.
#[tauri::command]
pub async fn choose_rename_files(
    window: tauri::WebviewWindow,
    selection: tauri::State<'_, RenameSelection>,
) -> Result<RenamePick, String> {
    if window.label() != MAIN_WINDOW {
        return Err("Rename is only available in the main window.".into());
    }
    if selection
        .picking
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return Err("The file dialog is already open.".into());
    }
    let _picking = Picking(&selection.picking);
    let parent = window.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        let picked = parent
            .dialog()
            .file()
            .set_parent(&parent)
            .set_title("Choose files to rename")
            .blocking_pick_files()
            .filter(|files| !files.is_empty())?;
        if let Err(message) = inputs::check_offered_count(picked.len()) {
            return Some(Err(message.to_string()));
        }
        let mut offered = Vec::with_capacity(picked.len());
        let mut not_files = 0;
        for file in picked {
            match file.into_path() {
                Ok(path) => offered.push(path),
                Err(_) => not_files += 1,
            }
        }
        Some(accept_picked(&offered, not_files))
    })
    .await
    .map_err(|_| "The file dialog could not be opened.".to_string())?;
    match picked {
        None => Ok(RenamePick::Cancelled),
        Some(Err(message)) => Err(message),
        Some(Ok(accepted)) => {
            let count = accepted.paths.len();
            let skipped = accepted.skipped.summary();
            selection.replace(accepted.paths)?;
            Ok(RenamePick::Chosen { count, skipped })
        }
    }
}

/// Previews `rules` on the current Rename selection. Reads folder listings; writes nothing.
#[tauri::command]
pub async fn preview_renames(
    rules: Vec<RuleInput>,
    selection: tauri::State<'_, RenameSelection>,
) -> Result<PreviewOutput, String> {
    let rules = to_rules(&rules)?;
    let paths = selection.snapshot()?;
    tauri::async_runtime::spawn_blocking(move || preview_paths(&rules, &paths))
        .await
        .map_err(|_| "The preview could not be built.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            loop {
                let n = NEXT.fetch_add(1, Ordering::Relaxed);
                let dir = std::env::temp_dir().join(format!(
                    "convertit-rename-session-{}-{n}-ü",
                    std::process::id()
                ));
                match fs::create_dir(&dir) {
                    Ok(()) => return Self(dir),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("temp dir: {e}"),
                }
            }
        }

        fn file(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, name.as_bytes()).unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn parse(json: &str) -> Result<Vec<Rule>, String> {
        let input: Vec<RuleInput> = serde_json::from_str(json).map_err(|e| e.to_string())?;
        to_rules(&input)
    }

    #[test]
    fn page_rules_convert_to_engine_rules() {
        let rules = parse(
            r#"[{"kind":"replace","find":"IMG","replace":"Trip","caseSensitive":false},
                {"kind":"prefix","text":"2026 "},
                {"kind":"suffix","text":" final"},
                {"kind":"number","start":1,"step":1,"padWidth":3,"atEnd":true,"separator":"-"},
                {"kind":"case","change":"title"}]"#,
        )
        .unwrap();
        assert_eq!(rules.len(), 5);
        assert_eq!(rules[1], Rule::Prefix("2026 ".into()));
        assert!(matches!(
            &rules[3],
            Rule::Number(Numbering {
                pad_width: 3,
                position: NumberPosition::Suffix,
                ..
            })
        ));
        assert_eq!(rules[4], Rule::Case(CaseChange::Title));
    }

    #[test]
    fn oversized_or_unknown_rules_are_rejected() {
        let long = "x".repeat(MAX_RULE_TEXT + 1);
        assert!(parse(&format!(r#"[{{"kind":"prefix","text":"{long}"}}]"#)).is_err());
        assert!(
            parse(r#"[{"kind":"number","start":1,"step":1,"padWidth":10,"atEnd":false,"separator":""}]"#)
                .is_err()
        );
        let many = vec![r#"{"kind":"prefix","text":"a"}"#; MAX_RULES + 1].join(",");
        assert!(parse(&format!("[{many}]")).is_err());
        assert!(parse(r#"[{"kind":"regex","pattern":".*"}]"#).is_err());
        assert!(parse(r#"[{"kind":"prefix","text":"a","extra":1}]"#).is_err());
    }

    #[test]
    fn preview_reads_listings_and_never_writes() {
        let tmp = TempDir::new();
        let a = tmp.file("a.txt");
        let b = tmp.file("b.txt");
        tmp.file("new a.txt");
        let before: Vec<_> = fs::read_dir(&tmp.0)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();

        let rules = vec![Rule::Prefix("new ".into())];
        let out = preview_paths(&rules, &[a.clone(), b.clone()]);
        assert_eq!(out.unlisted_folders, 0);
        assert_eq!(out.rows[0].status, "conflict");
        assert!(out.rows[0].reason.is_some());
        assert_eq!(out.rows[1].status, "ready");
        assert_eq!(out.rows[1].proposed, "new b.txt");
        assert!(!out.can_apply);

        // Renaming `a.txt` alone to `b.txt` collides with the unselected `b.txt`.
        let swap = vec![Rule::Replace {
            find: "a".into(),
            replace: "b".into(),
            case_sensitive: true,
        }];
        let only_a = preview_paths(&swap, std::slice::from_ref(&a));
        assert_eq!(only_a.rows[0].status, "conflict");

        let after: Vec<_> = fs::read_dir(&tmp.0)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(before, after);
        assert_eq!(fs::read(&a).unwrap(), b"a.txt");
    }

    #[test]
    fn unchanged_batches_and_case_changes() {
        let tmp = TempDir::new();
        let a = tmp.file("clip.txt");
        let unchanged = preview_paths(&[], std::slice::from_ref(&a));
        assert_eq!(unchanged.rows[0].status, "unchanged");
        assert!(!unchanged.can_apply);
        let upper = preview_paths(&[Rule::Case(CaseChange::Upper)], &[a]);
        assert_eq!(upper.rows[0].status, "staged");
        assert_eq!(upper.rows[0].proposed, "CLIP.txt");
        assert!(upper.can_apply);
    }

    #[test]
    fn applying_follows_the_files_and_undo_brings_them_back() {
        let tmp = TempDir::new();
        let store = JournalStore::new(tmp.0.join("journal"));
        let paths = vec![tmp.file("a.txt"), tmp.file("b.txt")];
        let selection = RenameSelection::default();
        selection.replace(paths.clone()).unwrap();

        let (renamed, moved) = apply_paths(&store, &[Rule::Prefix("x-".into())], &paths).unwrap();
        assert_eq!(renamed, 2);
        selection.follow(&moved);
        let now = selection.snapshot().unwrap();
        let names: Vec<_> = now.iter().map(|path| path.file_name().unwrap()).collect();
        assert_eq!(names, ["x-a.txt", "x-b.txt"]);
        assert!(now.iter().all(|path| path.is_file()));
        assert!(paths.iter().all(|path| !path.exists()));

        let batch = rename_apply::undoable(&store).unwrap().batch;
        let report = rename_apply::undo(&store, &batch).unwrap();
        assert_eq!(report.restored, 2);
        selection.follow(&report.moved);
        assert_eq!(selection.snapshot().unwrap(), paths);
        assert!(paths.iter().all(|path| path.is_file()));
    }

    #[test]
    fn only_a_batch_the_preview_allows_is_applied() {
        let tmp = TempDir::new();
        let store = JournalStore::new(tmp.0.join("journal"));
        let paths = vec![tmp.file("a.txt"), tmp.file("b.txt")];
        let refused = |rules: &[Rule]| {
            let message = apply_paths(&store, rules, &paths).unwrap_err();
            assert!(message.contains("Check it again"), "{message}");
        };
        // Nothing changes.
        refused(&[]);
        // `b.txt` would take the name `a.txt` keeps.
        refused(&[Rule::Replace {
            find: "b".into(),
            replace: "a".into(),
            case_sensitive: true,
        }]);
        assert!(paths.iter().all(|path| path.is_file()));
        assert!(rename_apply::undoable(&store).is_none());
    }

    #[test]
    fn recovery_is_told_once_and_briefly() {
        assert_eq!(recovery_text(&[]), None);
        let clean = [Recovered {
            batch: "1".into(),
            problems: Vec::new(),
        }];
        assert!(recovery_text(&clean).unwrap().contains("old name again"));
        let stuck = [Recovered {
            batch: "1".into(),
            problems: (1..=5).map(|n| format!("Problem {n}.")).collect(),
        }];
        let text = recovery_text(&stuck).unwrap();
        assert!(text.contains("Problem 3."), "{text}");
        assert!(!text.contains("Problem 4."), "{text}");
        assert!(text.ends_with("And 2 more."), "{text}");
    }

    #[test]
    fn a_missing_folder_blocks_apply() {
        let tmp = TempDir::new();
        let gone = tmp.0.join("gone").join("x.txt");
        let out = preview_paths(&[Rule::Prefix("y".into())], &[gone]);
        assert_eq!(out.unlisted_folders, 1);
        assert!(!out.can_apply);
    }

    #[test]
    fn dialog_results_without_a_path_are_reported() {
        let tmp = TempDir::new();
        let only_bad = accept_picked(&[], 2).unwrap_err();
        assert_ne!(only_bad, "No files were chosen.");
        assert!(only_bad.contains('2'), "{only_bad}");

        let mixed = accept_picked(&[tmp.file("a.txt")], 1).unwrap();
        assert_eq!(mixed.paths.len(), 1);
        assert_eq!(mixed.skipped.not_local, 1);
        assert_eq!(accept_picked(&[], 0).unwrap_err(), "No files were chosen.");
    }

    #[test]
    fn five_hundred_files_preview_quickly() {
        let tmp = TempDir::new();
        let paths: Vec<_> = (0..500)
            .map(|i| tmp.file(&format!("IMG_{i:04}.jpg")))
            .collect();
        let rules = parse(
            r#"[{"kind":"replace","find":"IMG_","replace":"","caseSensitive":true},
                {"kind":"number","start":1,"step":1,"padWidth":3,"atEnd":false,"separator":" "}]"#,
        )
        .unwrap();
        let started = std::time::Instant::now();
        let out = preview_paths(&rules, &paths);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(out.rows.len(), 500);
        assert!(out.can_apply);
        assert_eq!(out.rows[0].proposed, "001 0000.jpg");
    }
}
