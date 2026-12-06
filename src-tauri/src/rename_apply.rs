//! Applies a previewed rename batch, recovers interrupted batches and undoes applied ones
//! (#13).
//!
//! A batch is written to a journal before the first rename. Files then move in two phases
//! through unique temporary names in their own folder, so swaps, cycles and case-only
//! changes work. Every rename goes through a handle on the file and refuses to replace an
//! existing name. Each file is tracked by its volume and file ID, so recovery and undo act
//! only on files this batch renamed, wherever in the batch they were interrupted. Only names
//! change: no file is ever opened for writing.
//!
//! Recovery never guesses: a batch interrupted while applying is rolled back to the old
//! names, and an interrupted undo is rolled back to the new names, so the batch can be
//! undone again. A file that cannot be put back is left where it is and reported.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::rename_preview::fold_key;

const JOURNAL_VERSION: u32 = 1;
const JOURNAL_EXTENSION: &str = "json";
const ERROR_SHARING_VIOLATION: i32 = 32;

/// One file to rename inside its folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedRename {
    pub folder: PathBuf,
    pub from: String,
    pub to: String,
}

/// Which name a journal entry's file should end up under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    From,
    Temp,
    To,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Stage {
    /// Renames may be under way; recovery rolls them back.
    Applying,
    /// Every file has its new name; the batch can be undone.
    Applied,
    /// An undo may be under way; recovery rolls it back to the new names.
    Undoing,
    /// The undo finished: every file has its old name. Only the journal is left to delete.
    Undone,
}

/// What identifies a file, and what shows it was edited.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Identity {
    volume: u64,
    file_id: u128,
    size: u64,
    modified: u64,
}

impl Identity {
    fn same_file(&self, other: &Identity) -> bool {
        self.volume == other.volume && self.file_id == other.file_id
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    folder: String,
    from: String,
    temp: String,
    to: String,
    identity: Identity,
    /// Part of the undo that is running.
    #[serde(default)]
    undo: bool,
}

impl Entry {
    fn name(&self, side: Side) -> &str {
        match side {
            Side::From => &self.from,
            Side::Temp => &self.temp,
            Side::To => &self.to,
        }
    }

    fn path(&self, side: Side) -> PathBuf {
        Path::new(&self.folder).join(self.name(side))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Journal {
    version: u32,
    batch: String,
    stage: Stage,
    entries: Vec<Entry>,
    /// Set once every file of the running apply or undo has its temporary name and the
    /// files start getting their final names. Until then, recovery moves back only files
    /// found under their temporary names, the only names this batch can have given them.
    #[serde(default)]
    second_phase: bool,
}

/// Where journals live: one JSON file per batch.
#[derive(Debug, Clone)]
pub struct JournalStore {
    dir: PathBuf,
}

impl JournalStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn path(&self, batch: &str) -> PathBuf {
        self.dir.join(format!("{batch}.{JOURNAL_EXTENSION}"))
    }

    /// Writes the journal so that a crash leaves either the old or the new version.
    fn save(&self, journal: &Journal) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let path = self.path(&journal.batch);
        let staging = path.with_extension("tmp");
        let bytes = serde_json::to_vec_pretty(journal).map_err(io::Error::other)?;
        let mut file = File::create(&staging)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        // Replacing is fine here: both names belong to this journal.
        replace_durably(&staging, &path).inspect_err(|_| {
            let _ = fs::remove_file(&staging);
        })
    }

    fn remove(&self, batch: &str) -> io::Result<()> {
        match fs::remove_file(self.path(batch)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// Every readable journal, oldest first. Unreadable ones are reported, never deleted.
    fn load_all(&self) -> (Vec<Journal>, Vec<String>) {
        let mut journals = Vec::new();
        let mut unreadable = Vec::new();
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return (journals, unreadable);
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if path.extension() != Some(OsStr::new(JOURNAL_EXTENSION)) {
                continue;
            }
            match fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Journal>(&bytes).ok())
                .filter(|journal| journal.version == JOURNAL_VERSION)
            {
                Some(journal) => journals.push(journal),
                None => unreadable.push(entry.file_name().to_string_lossy().into_owned()),
            }
        }
        journals.sort_by(|a, b| a.batch.cmp(&b.batch));
        (journals, unreadable)
    }

    fn load(&self, batch: &str) -> Option<Journal> {
        let bytes = fs::read(self.path(batch)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }
}

/// Renames `from` over `to` and returns only once the rename is on disk, so a journal is
/// never newer on disk than the renames it records, even after a power loss.
#[cfg(windows)]
pub(crate) fn replace_durably(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    let wide = |path: &Path| -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    };
    let (from, to) = (wide(from), wide(to));
    // SAFETY: both buffers are NUL-terminated and outlive the call.
    let moved = unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if moved == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
pub(crate) fn replace_durably(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

/// Called before each step that changes disk. Tests return an error to simulate a crash at
/// that point: the operation then stops at once, as a crash would, without cleaning up.
type Hook<'a> = &'a mut dyn FnMut() -> io::Result<()>;

/// A simulated crash from the hook.
#[derive(Debug)]
struct Crashed;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyError {
    /// Something changed since the preview; nothing was renamed.
    Changed(String),
    /// A rename failed. `restored` says whether every file is back under its old name.
    Failed { message: String, restored: bool },
}

impl std::fmt::Display for ApplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Changed(message) => write!(f, "{message} Nothing was renamed."),
            Self::Failed {
                message,
                restored: true,
            } => write!(f, "{message} Every file has its old name again."),
            Self::Failed {
                message,
                restored: false,
            } => write!(
                f,
                "{message} Some files could not get their old names back; Convertit will \
                 try again when it next starts."
            ),
        }
    }
}

/// A batch that was applied and can be undone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub batch: String,
    pub renamed: usize,
}

/// Renames every file in `batch`. The batch must already be checked by the preview; it is
/// checked again here against the disk as it is now.
pub fn apply(store: &JournalStore, batch: &[PlannedRename]) -> Result<Applied, ApplyError> {
    apply_with(store, batch, &mut || Ok(())).unwrap_or_else(|Crashed| unreachable!())
}

fn apply_with(
    store: &JournalStore,
    batch: &[PlannedRename],
    hook: Hook,
) -> Result<Result<Applied, ApplyError>, Crashed> {
    let id = new_batch_id();
    let entries = match plan_entries(&id, batch) {
        Ok(entries) => entries,
        Err(message) => return Ok(Err(ApplyError::Changed(message))),
    };
    let journal = Journal {
        version: JOURNAL_VERSION,
        batch: id,
        stage: Stage::Applying,
        entries,
        second_phase: false,
    };
    hook().map_err(|_| Crashed)?;
    if let Err(error) = store.save(&journal) {
        return Ok(Err(ApplyError::Changed(format!(
            "The rename journal could not be written ({}).",
            error.kind()
        ))));
    }
    let all: Vec<&Entry> = journal.entries.iter().collect();
    let mut marked = journal.clone();
    marked.second_phase = true;
    let mark = || store.save(&marked);
    let moves = move_batch(&all, Side::To, true, Edits::Allowed, Some(&mark), hook)?;
    if let Some(problem) = moves.problems.first() {
        // Only the files this batch moved go back. Recovery, too, leaves the others alone,
        // since another program may have renamed them.
        let moved = moves.touched(&all);
        return roll_back(store, &journal.batch, &moved, problem.clone(), hook).map(Err);
    }
    let mut applied = journal.clone();
    applied.stage = Stage::Applied;
    hook().map_err(|_| Crashed)?;
    if let Err(error) = store.save(&applied) {
        // The journal still says the batch is being applied, so the next start would undo
        // it. Undo it now instead, while the person is here to be told.
        let problem = format!(
            "The rename journal could not be updated ({}).",
            error.kind()
        );
        return roll_back(store, &journal.batch, &all, problem, hook).map(Err);
    }
    // Only the latest batch can be undone.
    let (journals, _) = store.load_all();
    for old in journals {
        if old.batch != journal.batch && old.stage == Stage::Applied {
            let _ = store.remove(&old.batch);
        }
    }
    Ok(Ok(Applied {
        batch: journal.batch,
        renamed: journal.entries.len(),
    }))
}

/// Puts every file of a failed batch back under its old name.
fn roll_back(
    store: &JournalStore,
    batch: &str,
    all: &[&Entry],
    problem: String,
    hook: Hook,
) -> Result<ApplyError, Crashed> {
    let leftovers = move_batch(all, Side::From, false, Edits::Allowed, None, hook)?.problems;
    let restored = leftovers.is_empty();
    if restored {
        hook().map_err(|_| Crashed)?;
        // If this fails, recovery finds every file at its old name and only deletes it.
        let _ = store.remove(batch);
    }
    Ok(ApplyError::Failed {
        message: problem,
        restored,
    })
}

/// Checks the batch against the disk and gives each file a temporary name.
fn plan_entries(batch_id: &str, batch: &[PlannedRename]) -> Result<Vec<Entry>, String> {
    if batch.is_empty() {
        return Err("No file needs a new name.".into());
    }
    let mut entries = Vec::with_capacity(batch.len());
    let mut targets = HashSet::new();
    for (index, item) in batch.iter().enumerate() {
        let folder = item
            .folder
            .to_str()
            .ok_or("A folder name cannot be recorded in the rename journal.")?;
        for name in [&item.from, &item.to] {
            if name.is_empty() || name.contains(['\\', '/']) || name == "." || name == ".." {
                return Err(format!("\"{name}\" is not a file name."));
            }
        }
        if !targets.insert((fold_key(folder), fold_key(&item.to))) {
            return Err(format!("Two files would both be named \"{}\".", item.to));
        }
        let source = item.folder.join(&item.from);
        let identity = match identify(&source) {
            Ok(Some(identity)) => identity,
            Ok(None) => return Err(format!("\"{}\" is no longer a plain file.", item.from)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(format!("\"{}\" was moved or deleted.", item.from));
            }
            Err(error) => {
                return Err(format!(
                    "\"{}\" cannot be read ({}).",
                    item.from,
                    error.kind()
                ));
            }
        };
        if let Some(other) = entries
            .iter()
            .find(|other: &&Entry| other.identity.same_file(&identity))
        {
            return Err(format!(
                "\"{}\" and \"{}\" are the same file under two names, which one batch cannot \
                 rename.",
                other.from, item.from
            ));
        }
        let temp = format!(".convertit-rename-{batch_id}-{index}.tmp");
        if item.folder.join(&temp).symlink_metadata().is_ok() {
            return Err("A temporary name is already taken.".into());
        }
        entries.push(Entry {
            folder: folder.to_string(),
            from: item.from.clone(),
            temp,
            to: item.to.clone(),
            identity,
            undo: false,
        });
    }
    // A taken new name is fine only if one of the batch's own files is moving out of it.
    let leaving: HashSet<(String, String)> = entries
        .iter()
        .map(|entry| (fold_key(&entry.folder), fold_key(&entry.from)))
        .collect();
    for entry in &entries {
        if leaving.contains(&(fold_key(&entry.folder), fold_key(&entry.to))) {
            continue;
        }
        match entry.path(Side::To).symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => {
                return Err(format!(
                    "A file named \"{}\" appeared after the preview.",
                    entry.to
                ));
            }
        }
    }
    Ok(entries)
}

/// Whether a move must refuse a file whose size or last-write time changed since the
/// journal recorded it. Undo refuses them; rollbacks and recovery move them regardless.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edits {
    Allowed,
    Refused,
}

/// What a move did.
#[derive(Debug)]
struct Moves {
    /// One message per file the move could not handle.
    problems: Vec<String>,
    /// Which of the given entries this move renamed at least once.
    moved: Vec<bool>,
}

impl Moves {
    /// The entries this move renamed, which a rollback must move back. The others are left
    /// wherever they are, even if another program renamed them meanwhile.
    fn touched<'a>(&self, entries: &[&'a Entry]) -> Vec<&'a Entry> {
        entries
            .iter()
            .zip(&self.moved)
            .filter(|(_, moved)| **moved)
            .map(|(entry, _)| *entry)
            .collect()
    }
}

/// Moves each entry's file to `dest` in two phases: first to its temporary name, then to
/// `dest`. Files are found by identity, so an interrupted move resumes correctly. With
/// `fail_fast`, the first problem stops the move.
///
/// A new apply or undo passes `mark`, which records in the journal that the second phase
/// began. Such a move expects every file under its current name, and stops before the
/// second phase if the mark cannot be saved.
fn move_batch(
    entries: &[&Entry],
    dest: Side,
    fail_fast: bool,
    edits: Edits,
    mark: Option<&dyn Fn() -> io::Result<()>>,
    hook: Hook,
) -> Result<Moves, Crashed> {
    let mut moves = Moves {
        problems: Vec::new(),
        moved: vec![false; entries.len()],
    };
    for phase in [Side::Temp, dest] {
        if phase == dest
            && let Some(mark) = mark
        {
            hook().map_err(|_| Crashed)?;
            if let Err(error) = mark() {
                moves.problems.push(format!(
                    "The rename journal could not be updated ({}).",
                    error.kind()
                ));
                return Ok(moves);
            }
        }
        for (index, entry) in entries.iter().enumerate() {
            // Phase one moves files that are not yet at `dest` to their temporary names;
            // phase two moves them on from there.
            let next = match locate(entry) {
                Ok(at) => match (phase, at) {
                    (Side::Temp, at) if mark.is_some() && (at == dest || at == Side::Temp) => {
                        Err(lost(entry))
                    }
                    (Side::Temp, at) if at == dest || at == Side::Temp => continue,
                    (Side::Temp, _) => Ok((at, Side::Temp)),
                    (_, Side::Temp) => Ok((at, dest)),
                    _ => continue,
                },
                Err(message) => Err(message),
            };
            let (at, next) = match next {
                Ok(step) => step,
                Err(message) => {
                    moves.problems.push(message);
                    if fail_fast {
                        return Ok(moves);
                    }
                    continue;
                }
            };
            hook().map_err(|_| Crashed)?;
            match move_entry(entry, at, next, edits) {
                Ok(()) => moves.moved[index] = true,
                Err(message) => {
                    moves.problems.push(message);
                    if fail_fast {
                        return Ok(moves);
                    }
                }
            }
        }
    }
    Ok(moves)
}

/// Which of its three names the entry's file has now. A file found under two of them has
/// another hard link there, so which name Convertit renamed is unknown: it is left alone.
fn locate(entry: &Entry) -> Result<Side, String> {
    let mut found_at = None;
    for side in [Side::From, Side::Temp, Side::To] {
        if let Ok(Some((found, name))) = find(&entry.path(side))
            && found.same_file(&entry.identity)
            && name == entry.name(side)
        {
            if found_at.is_some() {
                return Err(format!(
                    "\"{}\" now also has another of its names, through a hard link, so \
                     Convertit leaves it as it is.",
                    entry.from
                ));
            }
            found_at = Some(side);
        }
    }
    found_at.ok_or_else(|| lost(entry))
}

fn lost(entry: &Entry) -> String {
    format!("\"{}\" is no longer where Convertit left it.", entry.from)
}

/// The entries of an interrupted apply or undo that recovery moves back: those under their
/// temporary names and, once the second phase began, those already moved on to `ahead`.
/// Any other file was not renamed by this batch, so it stays where it is.
fn recoverable<'a>(
    entries: impl Iterator<Item = &'a Entry>,
    second_phase: bool,
    ahead: Side,
) -> Vec<&'a Entry> {
    entries
        .filter(|entry| match locate(entry) {
            Ok(Side::Temp) => true,
            Ok(side) => second_phase && side == ahead,
            // Reported, and the journal kept, unless the folder shows that nothing is under
            // the temporary name: then this batch never renamed the file. A folder that
            // cannot be read, such as one on a removed drive, settles nothing.
            Err(_) => {
                second_phase
                    || Path::new(&entry.folder).symlink_metadata().is_err()
                    || !matches!(
                        entry.path(Side::Temp).symlink_metadata(),
                        Err(error) if error.kind() == io::ErrorKind::NotFound
                    )
            }
        })
        .collect()
}

fn move_entry(entry: &Entry, from: Side, to: Side, edits: Edits) -> Result<(), String> {
    let name = |side| entry.name(side).to_string();
    rename_file(
        Path::new(&entry.folder),
        &name(from),
        &name(to),
        &entry.identity,
        edits,
    )
    .map_err(|error| match error.kind() {
        io::ErrorKind::InvalidData => format!("\"{}\" was edited after the rename.", entry.to),
        io::ErrorKind::AlreadyExists => {
            format!("A file named \"{}\" is in the way.", visible(entry, to))
        }
        _ if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => {
            format!("\"{}\" is open in another program.", entry.from)
        }
        io::ErrorKind::PermissionDenied => {
            format!("\"{}\" is in use or the folder is read-only.", entry.from)
        }
        io::ErrorKind::NotFound => format!(
            "\"{}\" was moved, renamed or deleted, or its drive was removed.",
            visible(entry, from)
        ),
        kind => format!("\"{}\" could not be renamed ({kind}).", entry.from),
    })
}

/// The name a person would recognize: temporary names are reported as the original.
fn visible(entry: &Entry, side: Side) -> &str {
    if side == Side::Temp {
        &entry.from
    } else {
        entry.name(side)
    }
}

/// What happened to one batch during recovery at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recovered {
    pub batch: String,
    /// Files that could not be put back; empty when the batch is consistent again.
    pub problems: Vec<String>,
}

/// Settles every interrupted batch. Run once at startup, before anything else renames.
pub fn recover(store: &JournalStore) -> Vec<Recovered> {
    recover_with(store, &mut || Ok(())).unwrap_or_else(|Crashed| unreachable!())
}

fn recover_with(store: &JournalStore, hook: Hook) -> Result<Vec<Recovered>, Crashed> {
    let (journals, unreadable) = store.load_all();
    let mut report: Vec<Recovered> = unreadable
        .into_iter()
        .map(|name| Recovered {
            batch: name,
            problems: vec!["This rename journal could not be read and was kept.".into()],
        })
        .collect();
    for mut journal in journals {
        match journal.stage {
            Stage::Applied => continue,
            Stage::Undone => {
                hook().map_err(|_| Crashed)?;
                let _ = store.remove(&journal.batch);
            }
            Stage::Applying => {
                let moved = recoverable(journal.entries.iter(), journal.second_phase, Side::To);
                let problems =
                    move_batch(&moved, Side::From, false, Edits::Allowed, None, hook)?.problems;
                if problems.is_empty() {
                    hook().map_err(|_| Crashed)?;
                    let _ = store.remove(&journal.batch);
                }
                report.push(Recovered {
                    batch: journal.batch,
                    problems,
                });
            }
            Stage::Undoing => {
                let moved = recoverable(
                    journal.entries.iter().filter(|entry| entry.undo),
                    journal.second_phase,
                    Side::From,
                );
                let problems =
                    move_batch(&moved, Side::To, false, Edits::Allowed, None, hook)?.problems;
                if problems.is_empty() {
                    journal.stage = Stage::Applied;
                    journal.second_phase = false;
                    journal
                        .entries
                        .iter_mut()
                        .for_each(|entry| entry.undo = false);
                    hook().map_err(|_| Crashed)?;
                    let _ = store.save(&journal);
                }
                report.push(Recovered {
                    batch: journal.batch,
                    problems,
                });
            }
        }
    }
    Ok(report)
}

/// The batch the page can offer to undo, and how many files it renamed.
pub fn undoable(store: &JournalStore) -> Option<Applied> {
    let (journals, _) = store.load_all();
    journals
        .into_iter()
        .rev()
        .find(|journal| journal.stage == Stage::Applied)
        .map(|journal| Applied {
            renamed: journal.entries.len(),
            batch: journal.batch,
        })
}

/// What an undo did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoReport {
    pub restored: usize,
    /// Each restored file's path before and after the undo.
    pub moved: Vec<(PathBuf, PathBuf)>,
    /// One line per file that kept its new name, and why.
    pub skipped: Vec<String>,
}

/// Gives the batch's files their old names back. A file is skipped, with a reason, when it
/// was moved, replaced or edited since the rename, or when its old name is taken.
pub fn undo(store: &JournalStore, batch: &str) -> Result<UndoReport, String> {
    undo_with(store, batch, &mut || Ok(())).unwrap_or_else(|Crashed| unreachable!())
}

fn undo_with(
    store: &JournalStore,
    batch: &str,
    hook: Hook,
) -> Result<Result<UndoReport, String>, Crashed> {
    let Some(mut journal) = store
        .load(batch)
        .filter(|journal| journal.stage == Stage::Applied)
    else {
        return Ok(Err("This rename can no longer be undone.".into()));
    };
    let mut skipped = HashMap::new();
    for (index, entry) in journal.entries.iter().enumerate() {
        let reason = match find(&entry.path(Side::To)) {
            // Lookups ignore case, so `b.txt` also finds a file renamed to `B.txt`.
            Ok(Some((_, name))) if name != entry.to => "was moved, renamed or deleted",
            Ok(Some((found, _))) if found == entry.identity => continue,
            Ok(Some((found, _))) if found.same_file(&entry.identity) => {
                "was edited after the rename"
            }
            Ok(Some(_)) => "was replaced by another file",
            _ => "was moved, renamed or deleted",
        };
        skipped.insert(index, reason);
    }
    // An old name must be free, or held by a file this undo moves away. Skipping one file
    // can block another, so repeat until nothing changes.
    loop {
        let leaving: HashSet<(String, String)> = journal
            .entries
            .iter()
            .enumerate()
            .filter(|(index, _)| !skipped.contains_key(index))
            .map(|(_, entry)| (fold_key(&entry.folder), fold_key(&entry.to)))
            .collect();
        let blocked: Vec<usize> = journal
            .entries
            .iter()
            .enumerate()
            .filter(|(index, _)| !skipped.contains_key(index))
            .filter(|(_, entry)| {
                !leaving.contains(&(fold_key(&entry.folder), fold_key(&entry.from)))
                    && !matches!(
                        entry.path(Side::From).symlink_metadata(),
                        Err(error) if error.kind() == io::ErrorKind::NotFound
                    )
            })
            .map(|(index, _)| index)
            .collect();
        if blocked.is_empty() {
            break;
        }
        for index in blocked {
            skipped.insert(
                index,
                "cannot get its old name back, which another file now uses",
            );
        }
    }
    for (index, entry) in journal.entries.iter_mut().enumerate() {
        entry.undo = !skipped.contains_key(&index);
    }
    let mut report: Vec<String> = journal
        .entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            skipped
                .get(&index)
                .map(|why| format!("\"{}\" {why}.", entry.to))
        })
        .collect();
    report.sort();
    let restored = journal.entries.iter().filter(|entry| entry.undo).count();
    if restored == 0 {
        return Ok(Ok(UndoReport {
            restored,
            moved: Vec::new(),
            skipped: report,
        }));
    }
    journal.stage = Stage::Undoing;
    journal.second_phase = false;
    hook().map_err(|_| Crashed)?;
    if let Err(error) = store.save(&journal) {
        return Ok(Err(format!(
            "The rename journal could not be written ({}). Nothing was changed.",
            error.kind()
        )));
    }
    let undoing: Vec<&Entry> = journal.entries.iter().filter(|entry| entry.undo).collect();
    let mut marked = journal.clone();
    marked.second_phase = true;
    let mark = || store.save(&marked);
    let moves = move_batch(
        &undoing,
        Side::From,
        true,
        Edits::Refused,
        Some(&mark),
        hook,
    )?;
    let touched: Vec<Entry> = moves.touched(&undoing).into_iter().cloned().collect();
    let problem = match moves.problems.first() {
        Some(problem) => problem.clone(),
        None => {
            // The undo is done only once the journal says so. If it cannot, the files go back
            // to their new names, where recovery would also put them.
            let mut undone = journal.clone();
            undone.stage = Stage::Undone;
            hook().map_err(|_| Crashed)?;
            match store.save(&undone) {
                Ok(()) => {
                    hook().map_err(|_| Crashed)?;
                    // If this fails, recovery only deletes the journal.
                    let _ = store.remove(&journal.batch);
                    let moved = undoing
                        .iter()
                        .map(|entry| (entry.path(Side::To), entry.path(Side::From)))
                        .collect();
                    return Ok(Ok(UndoReport {
                        restored,
                        moved,
                        skipped: report,
                    }));
                }
                Err(error) => format!(
                    "The rename journal could not be updated ({}).",
                    error.kind()
                ),
            }
        }
    };
    // Only the files this undo moved go back. Recovery, too, leaves the others alone.
    let moved: Vec<&Entry> = touched.iter().collect();
    let leftovers = move_batch(&moved, Side::To, false, Edits::Allowed, None, hook)?.problems;
    if !leftovers.is_empty() {
        return Ok(Err(format!(
            "{problem} Some files could not be put back; Convertit will try again when it \
             next starts."
        )));
    }
    journal.stage = Stage::Applied;
    journal.second_phase = false;
    journal
        .entries
        .iter_mut()
        .for_each(|entry| entry.undo = false);
    hook().map_err(|_| Crashed)?;
    // If this fails, the journal still says Undoing and recovery finds every file already
    // back under its new name.
    let _ = store.save(&journal);
    Ok(Err(format!("{problem} The files keep their new names.")))
}

/// A batch ID that sorts by time.
fn new_batch_id() -> String {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{nanos:024}-{}-{n}", std::process::id())
}

/// The plain file at `path` and its exact name on disk, or `None` for a folder, link or other
/// entry. Links are never followed. Lookups ignore case, so `name` is how to tell `a.txt`
/// from `A.txt`.
#[cfg(windows)]
fn find(path: &Path) -> io::Result<Option<(Identity, String)>> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Ok(None);
    }
    let (volume, id) = crate::output_file::file_identity(&file)?;
    let identity = Identity {
        volume,
        file_id: u128::from_le_bytes(id),
        size: metadata.len(),
        modified: metadata.last_write_time(),
    };
    Ok(Some((identity, final_name(&file)?)))
}

/// The last component of the file's normalized path, in the case stored on disk.
#[cfg(windows)]
fn final_name(file: &File) -> io::Result<String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_NAME_NORMALIZED, GetFinalPathNameByHandleW, VOLUME_NAME_NONE,
    };
    let mut buffer = vec![0u16; 512];
    loop {
        // SAFETY: `buffer` is writable for `buffer.len()` units and the handle is open.
        let written = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                FILE_NAME_NORMALIZED | VOLUME_NAME_NONE,
            )
        } as usize;
        if written == 0 {
            return Err(io::Error::last_os_error());
        }
        if written < buffer.len() {
            let path = String::from_utf16_lossy(&buffer[..written]);
            return Ok(path.rsplit('\\').next().unwrap_or_default().to_string());
        }
        // Too small: `written` is the size needed, including the terminating NUL.
        buffer.resize(written + 1, 0);
    }
}

/// The identity of the plain file at `path`; see [`find`].
fn identify(path: &Path) -> io::Result<Option<Identity>> {
    Ok(find(path)?.map(|(identity, _)| identity))
}

/// Renames `from` to `to` inside `folder` through a handle on the file, after checking the
/// handle is `expected`. The handle shares no delete access, so nobody can rename the file
/// between the check and the rename, and the rename never replaces an existing name. With
/// [`Edits::Refused`] the handle shares no write access either, and an edited file fails with
/// [`io::ErrorKind::InvalidData`].
#[cfg(windows)]
fn rename_file(
    folder: &Path,
    from: &str,
    to: &str,
    expected: &Identity,
    edits: Edits,
) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_WRITE_THROUGH, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let root = crate::output_file::open_directory(folder)?;
    let file = OpenOptions::new()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES)
        .share_mode(match edits {
            Edits::Allowed => FILE_SHARE_READ | FILE_SHARE_WRITE,
            Edits::Refused => FILE_SHARE_READ,
        })
        // Write-through makes the rename durable before the next step is journaled.
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_WRITE_THROUGH)
        .open(folder.join(from))?;
    let (volume, id) = crate::output_file::file_identity(&file)?;
    if volume != expected.volume || u128::from_le_bytes(id) != expected.file_id {
        return Err(io::Error::other("a different file has this name"));
    }
    // Lookups ignore case: a file renamed from `b.txt` to `B.txt` meanwhile is not this one.
    if final_name(&file)? != from {
        return Err(io::ErrorKind::NotFound.into());
    }
    if edits == Edits::Refused {
        let metadata = file.metadata()?;
        if metadata.len() != expected.size || metadata.last_write_time() != expected.modified {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    let target: Vec<u16> = OsStr::new(to).encode_wide().collect();
    crate::output_file::rename_no_replace(&file, &root, &target)
}

#[cfg(not(windows))]
fn find(_path: &Path) -> io::Result<Option<(Identity, String)>> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(windows))]
fn rename_file(
    _folder: &Path,
    _from: &str,
    _to: &str,
    _expected: &Identity,
    _edits: Edits,
) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use proptest::prelude::*;

    static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

    /// A folder of files to rename and a separate journal folder, removed on drop.
    struct Fixture {
        root: PathBuf,
        files: PathBuf,
        store: JournalStore,
    }

    impl Fixture {
        fn new(names: &[&str]) -> Self {
            let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir()
                .join(format!("convertit-test-rename-{}-{n}", std::process::id()));
            let files = root.join("files");
            fs::create_dir_all(&files).unwrap();
            for name in names {
                fs::write(files.join(name), name.as_bytes()).unwrap();
            }
            let store = JournalStore::new(root.join("journal"));
            Self { root, files, store }
        }

        fn plan(&self, pairs: &[(&str, &str)]) -> Vec<PlannedRename> {
            pairs
                .iter()
                .map(|(from, to)| PlannedRename {
                    folder: self.files.clone(),
                    from: from.to_string(),
                    to: to.to_string(),
                })
                .collect()
        }

        /// Every file in the folder, by its exact name on disk, with its contents.
        fn snapshot(&self) -> BTreeMap<String, String> {
            fs::read_dir(&self.files)
                .unwrap()
                .map(|entry| entry.unwrap())
                .filter(|entry| entry.file_type().unwrap().is_file())
                .map(|entry| {
                    let text = fs::read_to_string(entry.path()).unwrap();
                    (entry.file_name().to_string_lossy().into_owned(), text)
                })
                .collect()
        }

        fn journals(&self) -> usize {
            fs::read_dir(self.root.join("journal"))
                .map(|entries| entries.count())
                .unwrap_or(0)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    /// What the folder should hold after `pairs` is applied to `before`.
    fn expected(
        before: &BTreeMap<String, String>,
        pairs: &[(&str, &str)],
    ) -> BTreeMap<String, String> {
        let mut after = before.clone();
        for (from, _) in pairs {
            after.remove(*from);
        }
        for (from, to) in pairs {
            after.insert(to.to_string(), before[*from].clone());
        }
        after
    }

    /// A hook that crashes on call number `at`, counting from zero.
    fn crash_at(at: usize) -> impl FnMut() -> io::Result<()> {
        let mut calls = 0;
        move || {
            calls += 1;
            if calls > at {
                Err(io::Error::other("simulated crash"))
            } else {
                Ok(())
            }
        }
    }

    /// How many times an operation calls its hook when nothing crashes.
    fn hook_calls(run: impl FnOnce(Hook)) -> usize {
        let mut calls = 0;
        run(&mut || {
            calls += 1;
            Ok(())
        });
        calls
    }

    const NAMES: [&str; 7] = [
        "a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "x.txt", "f.txt",
    ];
    /// A swap, a three-file cycle, a case-only change and a plain rename.
    const PAIRS: [(&str, &str); 7] = [
        ("a.txt", "b.txt"),
        ("b.txt", "a.txt"),
        ("c.txt", "d.txt"),
        ("d.txt", "e.txt"),
        ("e.txt", "c.txt"),
        ("x.txt", "X.txt"),
        ("f.txt", "g.txt"),
    ];

    #[test]
    fn swaps_cycles_and_case_changes_apply_and_undo() {
        let fixture = Fixture::new(&NAMES);
        let before = fixture.snapshot();
        let applied = apply(&fixture.store, &fixture.plan(&PAIRS)).unwrap();
        assert_eq!(applied.renamed, PAIRS.len());
        assert_eq!(fixture.snapshot(), expected(&before, &PAIRS));
        assert_eq!(undoable(&fixture.store), Some(applied.clone()));

        let report = undo(&fixture.store, &applied.batch).unwrap();
        assert_eq!(report.restored, PAIRS.len());
        assert!(report.skipped.is_empty());
        assert_eq!(fixture.snapshot(), before);
        assert_eq!(fixture.journals(), 0);
        assert_eq!(undoable(&fixture.store), None);
    }

    #[test]
    fn a_crash_at_any_step_of_apply_is_rolled_back() {
        let probe = Fixture::new(&NAMES);
        let steps = hook_calls(|hook| {
            apply_with(&probe.store, &probe.plan(&PAIRS), hook)
                .unwrap()
                .unwrap();
        });
        assert!(steps > PAIRS.len() * 2, "{steps} steps");
        for at in 0..steps {
            let fixture = Fixture::new(&NAMES);
            let before = fixture.snapshot();
            let mut hook = crash_at(at);
            assert!(apply_with(&fixture.store, &fixture.plan(&PAIRS), &mut hook).is_err());
            let report = recover(&fixture.store);
            assert!(
                report.iter().all(|batch| batch.problems.is_empty()),
                "{at}: {report:?}"
            );
            assert_eq!(fixture.snapshot(), before, "crash at step {at}");
            assert_eq!(fixture.journals(), 0, "crash at step {at}");
        }
    }

    #[test]
    fn a_crash_during_recovery_is_recovered_on_the_next_start() {
        let probe = Fixture::new(&NAMES);
        let steps = hook_calls(|hook| {
            apply_with(&probe.store, &probe.plan(&PAIRS), hook)
                .unwrap()
                .unwrap();
        });
        for at in (1..steps).step_by(3) {
            for again in 0.. {
                assert!(again < 100, "recovery never finished");
                let fixture = Fixture::new(&NAMES);
                let before = fixture.snapshot();
                let mut hook = crash_at(at);
                assert!(apply_with(&fixture.store, &fixture.plan(&PAIRS), &mut hook).is_err());
                let mut hook = crash_at(again);
                let finished = recover_with(&fixture.store, &mut hook).is_ok();
                recover(&fixture.store);
                assert_eq!(fixture.snapshot(), before, "crash at {at}, then at {again}");
                assert_eq!(fixture.journals(), 0);
                if finished {
                    break;
                }
            }
        }
    }

    /// A crash during undo leaves either the applied batch, still undoable, or the finished
    /// undo with nothing left to replay.
    #[test]
    fn a_crash_during_undo_is_rolled_back_or_finished() {
        let probe = Fixture::new(&NAMES);
        let batch = apply(&probe.store, &probe.plan(&PAIRS)).unwrap().batch;
        let steps = hook_calls(|hook| {
            undo_with(&probe.store, &batch, hook).unwrap().unwrap();
        });
        for at in 0..steps {
            let fixture = Fixture::new(&NAMES);
            let before = fixture.snapshot();
            let batch = apply(&fixture.store, &fixture.plan(&PAIRS)).unwrap().batch;
            let applied = fixture.snapshot();
            let mut hook = crash_at(at);
            assert!(undo_with(&fixture.store, &batch, &mut hook).is_err());
            let report = recover(&fixture.store);
            assert!(
                report.iter().all(|batch| batch.problems.is_empty()),
                "{at}: {report:?}"
            );
            if fixture.snapshot() == before {
                assert!(
                    at + 3 >= steps,
                    "undo finished early, at step {at} of {steps}"
                );
                assert_eq!(fixture.journals(), 0);
                continue;
            }
            assert_eq!(fixture.snapshot(), applied, "crash at step {at}");
            assert_eq!(
                undoable(&fixture.store).map(|done| done.batch),
                Some(batch.clone())
            );
            undo(&fixture.store, &batch).unwrap();
            assert_eq!(fixture.snapshot(), before);
        }
    }

    /// Holds every journal open without delete sharing, so it can be neither replaced nor
    /// deleted until the returned handles close.
    fn lock_journals(store: &JournalStore) -> Vec<File> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
        fs::read_dir(&store.dir)
            .unwrap()
            .map(|entry| {
                OpenOptions::new()
                    .read(true)
                    .share_mode(FILE_SHARE_READ)
                    .open(entry.unwrap().path())
                    .unwrap()
            })
            .collect()
    }

    #[test]
    fn a_journal_that_cannot_be_marked_applied_rolls_the_batch_back() {
        let probe = Fixture::new(&NAMES);
        let steps = hook_calls(|hook| {
            apply_with(&probe.store, &probe.plan(&PAIRS), hook)
                .unwrap()
                .unwrap();
        });
        let fixture = Fixture::new(&NAMES);
        let before = fixture.snapshot();
        let older = apply(&fixture.store, &fixture.plan(&[("f.txt", "f1.txt")])).unwrap();
        undo(&fixture.store, &older.batch).unwrap();
        let older = apply(&fixture.store, &fixture.plan(&[("f.txt", "f1.txt")])).unwrap();
        undo(&fixture.store, &older.batch).unwrap();
        let kept = apply(&fixture.store, &fixture.plan(&[("a.txt", "a1.txt")])).unwrap();
        undo(&fixture.store, &kept.batch).unwrap();
        let kept = apply(&fixture.store, &fixture.plan(&[("a.txt", "a1.txt")])).unwrap();
        let after_kept = fixture.snapshot();
        let pairs: Vec<(&str, &str)> = PAIRS
            .iter()
            .map(|&(from, to)| match (from, to) {
                ("a.txt", _) => ("a1.txt", to),
                (_, "a.txt") => (from, "a2.txt"),
                pair => pair,
            })
            .collect();
        let mut held = Vec::new();
        let mut calls = 0;
        let result = apply_with(&fixture.store, &fixture.plan(&pairs), &mut || {
            calls += 1;
            // The last step before the journal is marked applied.
            if calls == steps {
                held = lock_journals(&fixture.store);
            }
            Ok(())
        })
        .unwrap();
        drop(held);
        let Err(ApplyError::Failed { message, restored }) = result else {
            panic!("{result:?}");
        };
        assert!(
            message.contains("journal could not be updated"),
            "{message}"
        );
        assert!(restored);
        assert_eq!(fixture.snapshot(), after_kept);
        // The earlier batch can still be undone, and a restart changes nothing.
        assert_eq!(undoable(&fixture.store), Some(kept.clone()));
        assert!(
            recover(&fixture.store)
                .iter()
                .all(|batch| batch.problems.is_empty())
        );
        assert_eq!(fixture.snapshot(), after_kept);
        undo(&fixture.store, &kept.batch).unwrap();
        assert_eq!(fixture.snapshot(), before);
    }

    /// Runs an undo of `PAIRS` that locks the journal at hook call `lock_at`.
    fn undo_with_locked_journal(
        fixture: &Fixture,
        batch: &str,
        lock_at: usize,
    ) -> Result<UndoReport, String> {
        let mut held = Vec::new();
        let mut calls = 0;
        let result = undo_with(&fixture.store, batch, &mut || {
            calls += 1;
            if calls == lock_at {
                held = lock_journals(&fixture.store);
            }
            Ok(())
        })
        .unwrap();
        drop(held);
        result
    }

    fn undo_steps() -> usize {
        let probe = Fixture::new(&NAMES);
        let batch = apply(&probe.store, &probe.plan(&PAIRS)).unwrap().batch;
        hook_calls(|hook| {
            undo_with(&probe.store, &batch, hook).unwrap().unwrap();
        })
    }

    #[test]
    fn an_undo_that_cannot_be_recorded_as_done_keeps_the_new_names() {
        let fixture = Fixture::new(&NAMES);
        let batch = apply(&fixture.store, &fixture.plan(&PAIRS)).unwrap().batch;
        let applied = fixture.snapshot();
        // Locked just before the journal is marked undone.
        let message = undo_with_locked_journal(&fixture, &batch, undo_steps() - 1).unwrap_err();
        assert!(
            message.contains("journal could not be updated"),
            "{message}"
        );
        assert!(message.contains("keep their new names"), "{message}");
        assert_eq!(fixture.snapshot(), applied);
        let report = recover(&fixture.store);
        assert!(
            report.iter().all(|batch| batch.problems.is_empty()),
            "{report:?}"
        );
        assert_eq!(fixture.snapshot(), applied);
        assert_eq!(undoable(&fixture.store).map(|done| done.batch), Some(batch));
    }

    #[test]
    fn a_finished_undo_whose_journal_cannot_be_deleted_is_never_replayed() {
        let fixture = Fixture::new(&NAMES);
        let before = fixture.snapshot();
        let batch = apply(&fixture.store, &fixture.plan(&PAIRS)).unwrap().batch;
        // Locked after the journal is marked undone, just before it is deleted.
        let report = undo_with_locked_journal(&fixture, &batch, undo_steps()).unwrap();
        assert_eq!(report.restored, PAIRS.len());
        assert_eq!(fixture.journals(), 1);
        assert_eq!(undoable(&fixture.store), None);
        assert_eq!(fixture.snapshot(), before);
        // A file moved afterwards must not make recovery touch the others.
        fs::rename(fixture.files.join("a.txt"), fixture.files.join("moved.txt")).unwrap();
        let mut expected = before.clone();
        let moved = expected.remove("a.txt").unwrap();
        expected.insert("moved.txt".into(), moved);
        let report = recover(&fixture.store);
        assert!(
            report.iter().all(|batch| batch.problems.is_empty()),
            "{report:?}"
        );
        assert_eq!(fixture.snapshot(), expected);
        assert_eq!(fixture.journals(), 0);
    }

    #[test]
    fn undo_refuses_a_file_renamed_by_case_while_it_runs() {
        let fixture = Fixture::new(&["a.txt", "c.txt"]);
        let pairs = [("a.txt", "b.txt"), ("c.txt", "d.txt")];
        let batch = apply(&fixture.store, &fixture.plan(&pairs)).unwrap().batch;
        let mut calls = 0;
        let result = undo_with(&fixture.store, &batch, &mut || {
            calls += 1;
            // After the undo set is chosen and journaled, before the first rename.
            if calls == 2 {
                fs::rename(fixture.files.join("b.txt"), fixture.files.join("B.txt")).unwrap();
            }
            Ok(())
        })
        .unwrap();
        let message = result.unwrap_err();
        assert!(
            message.contains("\"b.txt\" was moved, renamed"),
            "{message}"
        );
        let names: Vec<String> = fixture.snapshot().into_keys().collect();
        assert_eq!(names, ["B.txt", "d.txt"]);
        // Trying again skips that file and restores the other.
        let report = undo(&fixture.store, &batch).unwrap();
        assert_eq!(report.restored, 1);
        assert_eq!(report.skipped, ["\"b.txt\" was moved, renamed or deleted."]);
        let names: Vec<String> = fixture.snapshot().into_keys().collect();
        assert_eq!(names, ["B.txt", "c.txt"]);
    }

    #[test]
    fn a_failed_undo_leaves_files_it_never_reached_alone() {
        let fixture = Fixture::new(&["a.txt", "c.txt"]);
        let pairs = [("a.txt", "b.txt"), ("c.txt", "d.txt")];
        let batch = apply(&fixture.store, &fixture.plan(&pairs)).unwrap().batch;
        let mut calls = 0;
        let result = undo_with(&fixture.store, &batch, &mut || {
            calls += 1;
            // Another program renames both files before Convertit moves either.
            if calls == 2 {
                fs::rename(fixture.files.join("b.txt"), fixture.files.join("B.txt")).unwrap();
                fs::rename(fixture.files.join("d.txt"), fixture.files.join("c.txt")).unwrap();
            }
            Ok(())
        })
        .unwrap();
        let message = result.unwrap_err();
        assert!(message.contains("keep their new names"), "{message}");
        let names: Vec<String> = fixture.snapshot().into_keys().collect();
        assert_eq!(names, ["B.txt", "c.txt"]);
        assert!(recover(&fixture.store).is_empty());
        assert_eq!(fixture.snapshot().into_keys().collect::<Vec<_>>(), names);
    }

    /// Renames on the second hook call, before the first file moves, then crashes or locks
    /// the journal at call `stop`.
    fn interfere(
        fixture: &Fixture,
        renames: &[(&str, &str)],
        stop: usize,
        lock: bool,
    ) -> impl FnMut() -> io::Result<()> {
        let files = fixture.files.clone();
        let store = fixture.store.clone();
        let renames: Vec<(String, String)> = renames
            .iter()
            .map(|(from, to)| (from.to_string(), to.to_string()))
            .collect();
        let mut held = Vec::new();
        let mut calls = 0;
        move || {
            calls += 1;
            if calls == 2 {
                for (from, to) in &renames {
                    fs::rename(files.join(from), files.join(to)).unwrap();
                }
            }
            if calls == stop {
                if !lock {
                    return Err(io::Error::other("simulated crash"));
                }
                // Kept open until the hook is dropped.
                held.extend(lock_journals(&store));
            }
            Ok(())
        }
    }

    #[test]
    fn recovery_after_a_failed_undo_leaves_files_it_never_reached_alone() {
        // Call 2 comes before the first rename; call 3 before the journal is marked applied
        // again.
        for (stop, lock) in [(2, false), (2, true), (3, false), (3, true)] {
            let fixture = Fixture::new(&["a.txt", "c.txt"]);
            let pairs = [("a.txt", "b.txt"), ("c.txt", "d.txt")];
            let batch = apply(&fixture.store, &fixture.plan(&pairs)).unwrap().batch;
            let renames = [("b.txt", "B.txt"), ("d.txt", "c.txt")];
            let mut hook = interfere(&fixture, &renames, stop, lock);
            let _ = undo_with(&fixture.store, &batch, &mut hook);
            drop(hook);
            let report = recover(&fixture.store);
            assert!(
                report.iter().all(|batch| batch.problems.is_empty()),
                "{report:?}"
            );
            let names: Vec<String> = fixture.snapshot().into_keys().collect();
            assert_eq!(names, ["B.txt", "c.txt"], "stop at {stop}, lock {lock}");
        }
    }

    #[test]
    fn recovery_after_a_failed_apply_leaves_files_it_never_reached_alone() {
        // Call 2 comes before the first rename; call 3 before the journal is deleted.
        for (stop, lock) in [(2, false), (2, true), (3, false), (3, true)] {
            let fixture = Fixture::new(&["a.txt", "c.txt"]);
            let pairs = [("a.txt", "b.txt"), ("c.txt", "d.txt")];
            let renames = [("a.txt", "A.txt"), ("c.txt", "d.txt")];
            let mut hook = interfere(&fixture, &renames, stop, lock);
            let _ = apply_with(&fixture.store, &fixture.plan(&pairs), &mut hook);
            drop(hook);
            let report = recover(&fixture.store);
            assert!(
                report.iter().all(|batch| batch.problems.is_empty()),
                "{report:?}"
            );
            let names: Vec<String> = fixture.snapshot().into_keys().collect();
            assert_eq!(names, ["A.txt", "d.txt"], "stop at {stop}, lock {lock}");
            assert_eq!(fixture.journals(), 0);
        }
    }

    #[test]
    fn a_batch_stops_before_its_second_phase_if_the_journal_cannot_record_it() {
        let pairs = [("a.txt", "b.txt"), ("c.txt", "d.txt")];
        // Calls 2 and 3 come before each file gets its temporary name; call 4 before the
        // journal records that the files get their final names.
        let lock_at_mark = |fixture: &Fixture| {
            let store = fixture.store.clone();
            let mut held = Vec::new();
            let mut calls = 0;
            move || {
                calls += 1;
                if calls == 4 {
                    held.extend(lock_journals(&store));
                }
                Ok(())
            }
        };
        let fixture = Fixture::new(&["a.txt", "c.txt"]);
        let before = fixture.snapshot();
        let mut hook = lock_at_mark(&fixture);
        let result = apply_with(&fixture.store, &fixture.plan(&pairs), &mut hook).unwrap();
        drop(hook);
        let Err(ApplyError::Failed { message, restored }) = result else {
            panic!("{result:?}");
        };
        assert!(
            message.contains("journal could not be updated"),
            "{message}"
        );
        assert!(restored);
        assert_eq!(fixture.snapshot(), before);
        assert!(
            recover(&fixture.store)
                .iter()
                .all(|batch| batch.problems.is_empty())
        );
        assert_eq!(fixture.snapshot(), before);
        assert_eq!(fixture.journals(), 0);

        let batch = apply(&fixture.store, &fixture.plan(&pairs)).unwrap().batch;
        let applied = fixture.snapshot();
        let mut hook = lock_at_mark(&fixture);
        let message = undo_with(&fixture.store, &batch, &mut hook)
            .unwrap()
            .unwrap_err();
        drop(hook);
        assert!(
            message.contains("journal could not be updated"),
            "{message}"
        );
        assert!(message.contains("keep their new names"), "{message}");
        assert_eq!(fixture.snapshot(), applied);
        assert!(
            recover(&fixture.store)
                .iter()
                .all(|batch| batch.problems.is_empty())
        );
        assert_eq!(fixture.snapshot(), applied);
        assert_eq!(undoable(&fixture.store).map(|done| done.batch), Some(batch));
    }

    #[test]
    fn recovery_waits_for_a_folder_that_cannot_be_read() {
        let pairs = [("a.txt", "b.txt"), ("c.txt", "d.txt")];
        let fixture = Fixture::new(&["a.txt", "c.txt"]);
        let before = fixture.snapshot();
        let away = fixture.root.join("away");
        // Each crash leaves `a.txt`'s file under its temporary name, before the mark.
        assert!(apply_with(&fixture.store, &fixture.plan(&pairs), &mut crash_at(2)).is_err());
        fs::rename(&fixture.files, &away).unwrap();
        let report = recover(&fixture.store);
        assert_eq!(report.len(), 1);
        assert!(!report[0].problems.is_empty(), "{report:?}");
        assert_eq!(fixture.journals(), 1);
        fs::rename(&away, &fixture.files).unwrap();
        assert!(
            recover(&fixture.store)
                .iter()
                .all(|batch| batch.problems.is_empty())
        );
        assert_eq!(fixture.snapshot(), before);
        assert_eq!(fixture.journals(), 0);

        let batch = apply(&fixture.store, &fixture.plan(&pairs)).unwrap().batch;
        let applied = fixture.snapshot();
        assert!(undo_with(&fixture.store, &batch, &mut crash_at(2)).is_err());
        fs::rename(&fixture.files, &away).unwrap();
        let report = recover(&fixture.store);
        assert!(!report[0].problems.is_empty(), "{report:?}");
        assert_eq!(undoable(&fixture.store), None);
        fs::rename(&away, &fixture.files).unwrap();
        assert!(
            recover(&fixture.store)
                .iter()
                .all(|batch| batch.problems.is_empty())
        );
        assert_eq!(fixture.snapshot(), applied);
        assert_eq!(undoable(&fixture.store).map(|done| done.batch), Some(batch));
    }

    #[test]
    fn recovery_keeps_the_journal_when_a_hard_link_takes_an_old_name() {
        let fixture = Fixture::new(&["a.txt"]);
        fs::hard_link(fixture.files.join("a.txt"), fixture.files.join("h.txt")).unwrap();
        // Crash after `a.txt` moved to its temporary name, before it gets its new one.
        let mut hook = crash_at(2);
        assert!(
            apply_with(
                &fixture.store,
                &fixture.plan(&[("a.txt", "b.txt")]),
                &mut hook
            )
            .is_err()
        );
        fs::rename(fixture.files.join("h.txt"), fixture.files.join("a.txt")).unwrap();
        let temp: Vec<String> = fixture
            .snapshot()
            .into_keys()
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert_eq!(temp.len(), 1);

        let report = recover(&fixture.store);
        assert_eq!(report.len(), 1);
        assert!(report[0].problems[0].contains("hard link"), "{report:?}");
        assert_eq!(fixture.journals(), 1);
        assert!(fixture.files.join(&temp[0]).exists());
    }

    #[test]
    fn hard_links_cannot_be_renamed_in_one_batch() {
        let fixture = Fixture::new(&["a.txt", "c.txt"]);
        fs::hard_link(fixture.files.join("a.txt"), fixture.files.join("b.txt")).unwrap();
        let before = fixture.snapshot();
        let Err(ApplyError::Changed(message)) = apply(
            &fixture.store,
            &fixture.plan(&[("a.txt", "b.txt"), ("b.txt", "a.txt")]),
        ) else {
            panic!("a hard-link swap was applied");
        };
        assert!(message.contains("same file under two names"), "{message}");
        // A link outside the batch holds its name like any other file.
        let Err(ApplyError::Changed(message)) =
            apply(&fixture.store, &fixture.plan(&[("c.txt", "b.txt")]))
        else {
            panic!("a rename onto a hard link was applied");
        };
        assert!(message.contains("\"b.txt\""), "{message}");
        assert_eq!(fixture.snapshot(), before);
        assert_eq!(fixture.journals(), 0);
    }

    #[test]
    fn undo_skips_a_file_renamed_outside_convertit_by_case_only() {
        let fixture = Fixture::new(&["a.txt", "c.txt"]);
        let batch = apply(
            &fixture.store,
            &fixture.plan(&[("a.txt", "b.txt"), ("c.txt", "d.txt")]),
        )
        .unwrap()
        .batch;
        fs::rename(fixture.files.join("b.txt"), fixture.files.join("B.txt")).unwrap();
        let report = undo(&fixture.store, &batch).unwrap();
        assert_eq!(report.restored, 1);
        assert_eq!(report.skipped, ["\"b.txt\" was moved, renamed or deleted."]);
        let names: Vec<String> = fixture.snapshot().into_keys().collect();
        assert_eq!(names, ["B.txt", "c.txt"]);
        assert_eq!(fixture.journals(), 0);
    }

    #[test]
    fn a_file_edited_while_undo_runs_keeps_its_new_name() {
        let fixture = Fixture::new(&["a.txt", "c.txt"]);
        let pairs = [("a.txt", "b.txt"), ("c.txt", "d.txt")];
        let batch = apply(&fixture.store, &fixture.plan(&pairs)).unwrap().batch;
        let applied = fixture.snapshot();
        let mut calls = 0;
        let edited = fixture.files.join("b.txt");
        let result = undo_with(&fixture.store, &batch, &mut || {
            calls += 1;
            // After the undo set is chosen and journaled, before the first rename.
            if calls == 2 {
                fs::write(&edited, "edited during the undo").unwrap();
            }
            Ok(())
        })
        .unwrap();
        let message = result.unwrap_err();
        assert!(
            message.contains("\"b.txt\" was edited after the rename"),
            "{message}"
        );
        assert!(message.contains("keep their new names"), "{message}");
        let names: Vec<&String> = applied.keys().collect();
        assert_eq!(fixture.snapshot().keys().collect::<Vec<_>>(), names);
        assert_eq!(undoable(&fixture.store).map(|done| done.batch), Some(batch));
    }

    #[test]
    fn five_hundred_files_in_cycles_apply_and_undo() {
        let names: Vec<String> = (0..500).map(|i| format!("clip {i:03}.mp4")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let fixture = Fixture::new(&refs);
        let before = fixture.snapshot();
        // Files rotate names in groups of five; every seventh group changes case only.
        let targets: Vec<String> = (0..500)
            .map(|i| {
                if (i / 5) % 7 == 0 {
                    names[i].to_uppercase()
                } else {
                    names[i - i % 5 + (i + 1) % 5].clone()
                }
            })
            .collect();
        let pairs: Vec<(&str, &str)> = names
            .iter()
            .zip(&targets)
            .map(|(from, to)| (from.as_str(), to.as_str()))
            .collect();
        let applied = apply(&fixture.store, &fixture.plan(&pairs)).unwrap();
        assert_eq!(applied.renamed, pairs.len());
        assert_eq!(fixture.snapshot(), expected(&before, &pairs));
        undo(&fixture.store, &applied.batch).unwrap();
        assert_eq!(fixture.snapshot(), before);
    }

    #[test]
    fn undo_skips_edited_replaced_and_moved_files() {
        let fixture = Fixture::new(&["a.txt", "c.txt", "e.txt", "g.txt"]);
        let pairs = [
            ("a.txt", "b.txt"),
            ("c.txt", "d.txt"),
            ("e.txt", "f.txt"),
            ("g.txt", "h.txt"),
        ];
        let batch = apply(&fixture.store, &fixture.plan(&pairs)).unwrap().batch;
        fs::write(fixture.files.join("d.txt"), "edited and longer").unwrap();
        fs::remove_file(fixture.files.join("f.txt")).unwrap();
        fs::write(fixture.files.join("f.txt"), "e.txt").unwrap();
        fs::rename(fixture.files.join("h.txt"), fixture.files.join("moved.txt")).unwrap();

        let report = undo(&fixture.store, &batch).unwrap();
        assert_eq!(report.restored, 1);
        assert_eq!(
            report.skipped,
            [
                "\"d.txt\" was edited after the rename.",
                "\"f.txt\" was replaced by another file.",
                "\"h.txt\" was moved, renamed or deleted.",
            ]
        );
        let names: Vec<String> = fixture.snapshot().into_keys().collect();
        assert_eq!(names, ["a.txt", "d.txt", "f.txt", "moved.txt"]);
        assert_eq!(fixture.journals(), 0);
    }

    #[test]
    fn undo_skips_files_whose_old_name_is_taken_and_those_they_block() {
        let fixture = Fixture::new(&["x.txt", "y.txt", "p.txt"]);
        let pairs = [("x.txt", "y.txt"), ("y.txt", "z.txt"), ("p.txt", "q.txt")];
        let batch = apply(&fixture.store, &fixture.plan(&pairs)).unwrap().batch;
        fs::write(fixture.files.join("x.txt"), "new").unwrap();

        let report = undo(&fixture.store, &batch).unwrap();
        assert_eq!(report.restored, 1);
        assert_eq!(report.skipped.len(), 2, "{:?}", report.skipped);
        assert!(
            report
                .skipped
                .iter()
                .all(|line| line.contains("old name back"))
        );
        let names: Vec<String> = fixture.snapshot().into_keys().collect();
        assert_eq!(names, ["p.txt", "x.txt", "y.txt", "z.txt"]);
    }

    #[test]
    fn only_the_latest_batch_can_be_undone() {
        let fixture = Fixture::new(&["a.txt"]);
        let first = apply(&fixture.store, &fixture.plan(&[("a.txt", "b.txt")])).unwrap();
        let second = apply(&fixture.store, &fixture.plan(&[("b.txt", "c.txt")])).unwrap();
        assert_eq!(undoable(&fixture.store), Some(second.clone()));
        assert!(undo(&fixture.store, &first.batch).is_err());
        assert_eq!(fixture.journals(), 1);
    }

    #[test]
    fn changes_since_the_preview_stop_the_batch_before_any_rename() {
        let fixture = Fixture::new(&["a.txt", "c.txt"]);
        let before = fixture.snapshot();
        let check = |pairs: &[(&str, &str)], says: &str| {
            let Err(ApplyError::Changed(message)) = apply(&fixture.store, &fixture.plan(pairs))
            else {
                panic!("{pairs:?} was applied");
            };
            assert!(message.contains(says), "{message}");
            assert_eq!(fixture.snapshot(), before);
            assert_eq!(fixture.journals(), 0);
        };
        check(&[("a.txt", "c.txt")], "appeared after the preview");
        check(&[("gone.txt", "b.txt")], "moved or deleted");
        check(&[("a.txt", "B.txt"), ("c.txt", "b.txt")], "both be named");
        check(&[("a.txt", "sub\\b.txt")], "not a file name");
        check(&[], "No file");
        fs::create_dir(fixture.files.join("folder")).unwrap();
        check(&[("folder", "other")], "no longer a plain file");
    }

    #[test]
    fn a_file_open_in_another_program_stops_the_batch_and_rolls_back() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
        let fixture = Fixture::new(&["a.txt", "b.txt", "c.txt"]);
        let before = fixture.snapshot();
        let _open = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(fixture.files.join("b.txt"))
            .unwrap();
        let pairs = [
            ("a.txt", "a2.txt"),
            ("b.txt", "b2.txt"),
            ("c.txt", "c2.txt"),
        ];
        let error = apply(&fixture.store, &fixture.plan(&pairs)).unwrap_err();
        assert_eq!(
            error,
            ApplyError::Failed {
                message: "\"b.txt\" is open in another program.".into(),
                restored: true
            }
        );
        assert_eq!(fixture.snapshot(), before);
        assert_eq!(fixture.journals(), 0);
    }

    #[test]
    fn a_read_only_folder_stops_the_batch_without_changes() {
        let fixture = Fixture::new(&["a.txt", "b.txt"]);
        let before = fixture.snapshot();
        let icacls = |args: &[&str]| {
            let status = std::process::Command::new("icacls")
                .arg(&fixture.files)
                .args(args)
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success());
        };
        // Everyone may no longer add files to the folder, which a rename needs.
        icacls(&["/deny", "*S-1-1-0:(WD,AD)"]);
        let result = apply(
            &fixture.store,
            &fixture.plan(&[("a.txt", "c.txt"), ("b.txt", "d.txt")]),
        );
        icacls(&["/remove:d", "*S-1-1-0"]);
        let Err(ApplyError::Failed { message, restored }) = result else {
            panic!("{result:?}");
        };
        assert!(message.contains("read-only"), "{message}");
        assert!(restored);
        assert_eq!(fixture.snapshot(), before);
        assert_eq!(fixture.journals(), 0);
    }

    #[test]
    fn unreadable_journals_are_reported_and_kept() {
        let fixture = Fixture::new(&[]);
        fs::create_dir_all(&fixture.store.dir).unwrap();
        fs::write(fixture.store.dir.join("broken.json"), "{").unwrap();
        let report = recover(&fixture.store);
        assert_eq!(report.len(), 1);
        assert_eq!(report[0].batch, "broken.json");
        assert_eq!(report[0].problems.len(), 1);
        assert!(fixture.store.dir.join("broken.json").exists());
    }

    #[test]
    fn errors_say_what_happened_to_the_files() {
        let changed = ApplyError::Changed("\"a.txt\" was moved or deleted.".into());
        assert_eq!(
            changed.to_string(),
            "\"a.txt\" was moved or deleted. Nothing was renamed."
        );
        let kept = ApplyError::Failed {
            message: "\"a.txt\" is open in another program.".into(),
            restored: false,
        };
        assert!(kept.to_string().contains("try again when it next starts"));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(24))]

        /// Any batch the preview can produce applies and undoes exactly.
        #[test]
        fn any_permutation_applies_and_undoes(
            (count, order, upper) in (1usize..6).prop_flat_map(|count| (
                Just(count),
                Just((0..count * 2).collect::<Vec<_>>()).prop_shuffle(),
                proptest::collection::vec(any::<bool>(), count),
            ))
        ) {
            let pool: Vec<String> = (0..count * 2).map(|i| format!("f{i}.txt")).collect();
            let sources: Vec<&str> = pool[..count].iter().map(String::as_str).collect();
            let fixture = Fixture::new(&sources);
            let before = fixture.snapshot();
            let targets: Vec<String> = (0..count)
                .map(|i| {
                    let name = &pool[order[i]];
                    if upper[i] { name.to_uppercase() } else { name.clone() }
                })
                .collect();
            let pairs: Vec<(&str, &str)> = sources
                .iter()
                .zip(&targets)
                .filter(|(from, to)| *from != to)
                .map(|(from, to)| (*from, to.as_str()))
                .collect();
            // A file keeping its exact name holds that name, so nothing else may take it;
            // the shuffle already guarantees this.
            if pairs.is_empty() {
                return Ok(());
            }
            let applied = apply(&fixture.store, &fixture.plan(&pairs)).unwrap();
            prop_assert_eq!(fixture.snapshot(), expected(&before, &pairs));
            undo(&fixture.store, &applied.batch).unwrap();
            prop_assert_eq!(fixture.snapshot(), before);
        }
    }
}
