//! Durable records of conversion jobs (#18), kept only in the app's local data directory.
//!
//! Every change is written to `jobs.json` before it counts: the new list goes to a staging
//! file, is flushed, and then replaces the old one with a write-through rename. A write that
//! fails, for example on a full disk, leaves both the file and the records in memory as they
//! were.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::image_convert::ImagePreset;
use crate::media_convert::Preset;
use crate::media_split::{CutMode, Part};
use crate::output_file::ReservedOutput;
use crate::rename_apply::replace_durably;

const STORE_VERSION: u32 = 1;
const STORE_FILE: &str = "jobs.json";

/// Where a job is in its life. Only the transitions in [`JobState::can_become`] happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JobState {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    /// Convertit closed or crashed while the job was queued or running.
    Interrupted,
}

impl JobState {
    pub fn can_become(self, next: JobState) -> bool {
        use JobState::*;
        matches!(
            (self, next),
            (Queued, Running | Cancelled | Interrupted)
                | (Running, Succeeded | Failed | Cancelled | Interrupted)
                // A retry queues the job again.
                | (Failed | Cancelled | Interrupted, Queued)
        )
    }

    /// Finished jobs can be cleared from the history.
    pub fn is_finished(self) -> bool {
        !matches!(self, JobState::Queued | JobState::Running)
    }
}

/// What the source looked like when the job was queued. A retry runs only on the same file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Fingerprint {
    pub path: PathBuf,
    pub size: u64,
    /// Last write time in nanoseconds since the Unix epoch.
    pub modified_ns: u128,
}

impl Fingerprint {
    pub fn of(path: &Path) -> io::Result<Self> {
        let metadata = fs::metadata(path)?;
        if !metadata.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a file"));
        }
        Ok(Self {
            path: path.to_path_buf(),
            size: metadata.len(),
            modified_ns: nanos(metadata.modified()?),
        })
    }

    /// Why the source can no longer be used, if it cannot.
    pub fn check(&self) -> Result<(), String> {
        let name = self
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        match Fingerprint::of(&self.path) {
            Ok(now) if now == *self => Ok(()),
            Ok(_) => Err(format!("\"{name}\" was changed after it was queued.")),
            Err(_) => Err(format!("\"{name}\" was moved, renamed or deleted.")),
        }
    }
}

/// A reserved, unfinished output: its path and the identity of the file Convertit created
/// there, so cleanup never removes a file that took its place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Partial {
    pub path: PathBuf,
    pub volume: u64,
    pub file: [u8; 16],
}

impl Partial {
    /// The reservation's path and the identity of the file it created.
    pub fn reserved(output: &ReservedOutput) -> Self {
        let (volume, file) = output.identity();
        Self {
            path: output.temp_path().to_path_buf(),
            volume,
            file,
        }
    }

    /// Records whatever file is now at `path`.
    #[cfg(test)]
    fn of(path: &Path) -> io::Result<Self> {
        let (volume, file) = identity_at(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            volume,
            file,
        })
    }

    /// Whether the file at `path` is still the one Convertit reserved.
    #[cfg(test)]
    fn is_on_disk(&self) -> bool {
        identity_at(&self.path).is_ok_and(|found| found == (self.volume, self.file))
    }
}

/// The identity of the entry at `path` itself, never of a link's target.
#[cfg(test)]
fn identity_at(path: &Path) -> io::Result<(u64, [u8; 16])> {
    use crate::output_file::file_identity;
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE,
    };
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    file_identity(&file)
}

/// What a transition records besides the new state. The state, ID, source and settings
/// stay under the store's control.
#[derive(Debug, Default)]
pub struct Details {
    /// The published output of a job that succeeded.
    pub output: Option<PathBuf>,
    /// Why the job failed or was cancelled.
    pub message: Option<String>,
    /// The reserved output was published or removed, so the record forgets it in the same
    /// write. Left `false` when it may still be on disk, for cleanup at the next launch.
    pub partial_gone: bool,
}

/// What a job converts to: an audio preset, stored as its name as before images were
/// supported, an image format and quality, stored as an object, or a merge of several
/// files (#30), stored as `"merge"`, or a part cut out of a file (#31), stored as an
/// object with `part` and `cut`, or pages copied out of a PDF (#26), stored as an object
/// with `pdfPages`, or a PDF made smaller (#22), stored as `"pdfOptimize"`, or a PDF's
/// pages changed (#128), stored as an object with `pdfEdit`, an image's metadata removed
/// (#129), stored as an object with `metadata`, or a PDF protected with a password (#127),
/// stored as an object with `pdfProtect`, or a PDF's password removed (#127), stored as
/// `"pdfUnlock"`; a password is never stored. A video converted to MP4 (#23) is stored as
/// an object with `video`, a subtitle track saved as text (#132) as an object with
/// `extractSubtitles`, the track's stream index, and a video with subtitles burned in
/// (#132) as an object with `video` and `burn`. Photos made into one PDF within a size
/// limit (#259) are stored as an object with `photosPdf`, the limit in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum JobPreset {
    Media(Preset),
    Image(ImagePreset),
    Merge(MergePreset),
    Cut(CutPreset),
    PdfPages(PdfPagesPreset),
    Optimize(OptimizePreset),
    PdfEdit(PdfEditPreset),
    Metadata(MetadataPreset),
    PdfProtect(PdfProtectPreset),
    PdfUnlock(UnlockPreset),
    Video(crate::video_convert::VideoPreset),
    ExtractSubtitles(ExtractSubtitlesPreset),
    Burn(BurnPreset),
    PhotosPdf(PhotosPdfPreset),
}

/// Photos made into one PDF of at most `photos_pdf` bytes, stored as
/// `{"photosPdf":1000000}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PhotosPdfPreset {
    pub photos_pdf: u64,
}

/// Subtitle stream `extract_subtitles` of a video saved as a text file, stored as
/// `{"extractSubtitles":2}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExtractSubtitlesPreset {
    pub extract_subtitles: u32,
}

/// A video converted to MP4 with subtitles burned in, stored as
/// `{"video":"balanced","burn":{"track":3}}`, with the subtitle stream's index, or
/// `{"video":"smaller","maxSize":"720p","burn":{"file":{"codePage":1256}}}`, with the code
/// page for a file that is neither UTF-8 nor UTF-16; the file is the job's second file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BurnPreset {
    pub video: crate::video_convert::Quality,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_size: Option<crate::video_convert::SizeCap>,
    pub burn: BurnChoice,
}

impl BurnPreset {
    pub fn video_preset(self) -> crate::video_convert::VideoPreset {
        crate::video_convert::VideoPreset {
            video: self.video,
            max_size: self.max_size,
        }
    }
}

/// What a burn-in draws: a subtitle stream of the video, or an external file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BurnChoice {
    Track(u32),
    File(BurnFile),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BurnFile {
    pub code_page: u32,
}

/// Metadata removed from an image into a new file, stored as `{"metadata":"location"}` or
/// `{"metadata":"all"}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MetadataPreset {
    pub metadata: crate::image_metadata::Mode,
}

/// A PDF protected with a password, allowing what `pdf_protect` allows. The password is not
/// part of it: a retried job asks for it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PdfProtectPreset {
    pub pdf_protect: crate::pdf_password::Permissions,
}

/// A change to a PDF's pages; the pages, as typed, are the job's one `pages` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PdfEditPreset {
    pub pdf_edit: crate::pdf_edit::PageEdit,
}

/// A PDF's password removed into a new PDF (#127), stored as `"pdfUnlock"`. The password is
/// not part of it: a retried job asks for it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UnlockPreset {
    PdfUnlock,
}

/// A lossless rewrite that makes a PDF smaller (#22), stored as `"pdfOptimize"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OptimizePreset {
    PdfOptimize,
}

/// Pages copied out of a PDF into a new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PdfPagesPreset {
    pub pdf_pages: crate::pdf_split::PageRange,
}

/// One part cut out of a file, and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CutPreset {
    pub part: Part,
    pub cut: CutMode,
}

/// The one way Convertit merges files: their streams copied one after another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MergePreset {
    Merge,
}

impl From<Preset> for JobPreset {
    fn from(preset: Preset) -> Self {
        Self::Media(preset)
    }
}

impl From<ImagePreset> for JobPreset {
    fn from(preset: ImagePreset) -> Self {
        Self::Image(preset)
    }
}

/// One conversion and what happened to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRecord {
    pub id: String,
    pub source: Fingerprint,
    /// The files a merge joins after `source`, in order, or the subtitle file a burn-in
    /// draws. Empty for other jobs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<Fingerprint>,
    /// The pages a PDF merge takes from each file, `source` first, as typed: blank is every
    /// page. Empty when every page of every file is merged. For a change to a PDF's pages,
    /// the one page list it changes. For photos made into a PDF, each photo's turns and
    /// marked areas, as `photo_pdf::PageMarks` are written, or empty when none is turned
    /// or marked. Empty for other jobs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pages: Vec<String>,
    pub preset: JobPreset,
    pub track: Option<u32>,
    pub state: JobState,
    pub created_ms: u64,
    pub updated_ms: u64,
    /// The reserved, unfinished output while it may exist. Never a published output. The
    /// caller forgets it once the output is published or removed.
    pub partial: Option<Partial>,
    /// The published output of a job that succeeded.
    pub output: Option<PathBuf>,
    /// Why the job failed, was cancelled or was interrupted.
    pub message: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoreFile {
    version: u32,
    jobs: Vec<JobRecord>,
    /// Outputs reserved outside any job, such as a tagged copy (#133). A store written before
    /// these existed has none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    loose: Vec<Partial>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum JobError {
    UnknownJob,
    /// The change is not allowed from the job's current state.
    InvalidTransition {
        from: JobState,
        to: JobState,
    },
    /// The source cannot be used for a retry.
    SourceChanged(String),
    /// The last attempt's unfinished output has not been removed yet.
    CleanupPending,
    /// The record could not be written; nothing changed.
    Write(io::ErrorKind),
}

impl std::fmt::Display for JobError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JobError::UnknownJob => f.write_str("This job is no longer in the history."),
            JobError::InvalidTransition { .. } => f.write_str("This job cannot do that now."),
            JobError::SourceChanged(message) => f.write_str(message),
            JobError::CleanupPending => {
                f.write_str("The unfinished output of the last attempt has not been removed yet.")
            }
            JobError::Write(kind) => match crate::output_file::drive_full(*kind) {
                Some(reason) => write!(f, "The job history could not be saved. {reason}"),
                None => write!(f, "The job history could not be saved ({kind})."),
            },
        }
    }
}

/// What opening the store found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Opened {
    /// Set when the old store could not be used; it was kept beside the new one.
    pub notice: Option<String>,
    /// Reserved outputs still recorded, for the caller to remove. Each stays recorded, and
    /// is handed back at every launch, until [`JobStore::forget_partial`] confirms it is gone.
    pub partials: Vec<(String, Partial)>,
    /// Outputs reserved outside any job and still recorded, for the caller to remove. Each is
    /// handed back at every launch until [`JobStore::forget_loose`] confirms it is gone.
    pub loose: Vec<Partial>,
}

pub struct JobStore {
    path: PathBuf,
    jobs: Vec<JobRecord>,
    loose: Vec<Partial>,
    /// Open without sharing for the store's lifetime: one owner at a time, so no other
    /// Convertit process reads stale records, interrupts live jobs or overwrites changes.
    _lock: File,
}

impl JobStore {
    /// Opens the store in `dir`, marking every job that was queued or running as
    /// interrupted. A store that cannot be read, or that an older or newer version wrote,
    /// is renamed aside and replaced by an empty one.
    ///
    /// Fails with [`io::ErrorKind::ResourceBusy`] while another owner has the store open.
    pub fn open(dir: &Path) -> io::Result<(Self, Opened)> {
        use std::os::windows::fs::OpenOptionsExt;
        fs::create_dir_all(dir)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(dir.join(".lock"))
            .map_err(|error| match error.raw_os_error() {
                // ERROR_SHARING_VIOLATION: another owner holds the lock.
                Some(32) => io::Error::new(
                    io::ErrorKind::ResourceBusy,
                    "the job history is open in another Convertit window",
                ),
                _ => error,
            })?;
        let path = dir.join(STORE_FILE);
        let mut opened = Opened::default();
        let (jobs, loose) = match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<StoreFile>(&bytes) {
                Ok(file) if file.version == STORE_VERSION => (file.jobs, file.loose),
                parsed => {
                    let why = match parsed {
                        Ok(file) => format!("version {}", file.version),
                        Err(_) => "unreadable".to_string(),
                    };
                    let aside = dir.join(format!("jobs-{why}-{}.json", now_ms()).replace(' ', "-"));
                    fs::rename(&path, &aside)?;
                    opened.notice = Some(format!(
                        "The job history could not be read and was set aside as \"{}\".",
                        aside.file_name().unwrap_or_default().to_string_lossy()
                    ));
                    (Vec::new(), Vec::new())
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => (Vec::new(), Vec::new()),
            Err(error) => return Err(error),
        };
        opened.loose = loose.clone();
        let mut store = Self {
            path,
            jobs,
            loose,
            _lock: lock,
        };
        let now = now_ms();
        let mut jobs = store.jobs.clone();
        for job in &mut jobs {
            if matches!(job.state, JobState::Queued | JobState::Running) {
                job.state = JobState::Interrupted;
                job.updated_ms = now;
                job.message = Some("Convertit closed before this job finished.".into());
            }
            if let Some(partial) = &job.partial {
                opened.partials.push((job.id.clone(), partial.clone()));
            }
        }
        if jobs != store.jobs {
            store.commit(jobs)?;
        }
        Ok((store, opened))
    }

    pub fn jobs(&self) -> &[JobRecord] {
        &self.jobs
    }

    pub fn get(&self, id: &str) -> Option<&JobRecord> {
        self.jobs.iter().find(|job| job.id == id)
    }

    /// Records a new queued job and returns its ID.
    pub fn queue(
        &mut self,
        source: Fingerprint,
        preset: impl Into<JobPreset>,
        track: Option<u32>,
    ) -> Result<String, JobError> {
        self.queue_job(source, Vec::new(), Vec::new(), preset.into(), track)
    }

    /// Records a new queued merge of `source` and then `also`, in order, and returns its ID.
    pub fn queue_merge(
        &mut self,
        source: Fingerprint,
        also: Vec<Fingerprint>,
        pages: Vec<String>,
    ) -> Result<String, JobError> {
        self.queue_job(
            source,
            also,
            pages,
            JobPreset::Merge(MergePreset::Merge),
            None,
        )
    }

    /// Records a new queued PDF of the photos `source` and then `also`, in order, and returns
    /// its ID. `marks` is empty, or holds each photo's turns and marked areas, kept in the
    /// job's `pages`.
    pub fn queue_photos(
        &mut self,
        source: Fingerprint,
        also: Vec<Fingerprint>,
        marks: Vec<String>,
        preset: PhotosPdfPreset,
    ) -> Result<String, JobError> {
        self.queue_job(source, also, marks, JobPreset::PhotosPdf(preset), None)
    }

    /// Records a new queued burn-in of `source`, with the subtitle file it draws, if any,
    /// so a retry draws the same file and checks it first. Returns its ID.
    pub fn queue_burn(
        &mut self,
        source: Fingerprint,
        file: Option<Fingerprint>,
        preset: BurnPreset,
    ) -> Result<String, JobError> {
        self.queue_job(
            source,
            file.into_iter().collect(),
            Vec::new(),
            JobPreset::Burn(preset),
            None,
        )
    }

    /// Records a new queued job that takes `pages` of `source`, and returns its ID.
    pub fn queue_pages(
        &mut self,
        source: Fingerprint,
        pages: Vec<String>,
        preset: JobPreset,
    ) -> Result<String, JobError> {
        self.queue_job(source, Vec::new(), pages, preset, None)
    }

    fn queue_job(
        &mut self,
        source: Fingerprint,
        also: Vec<Fingerprint>,
        pages: Vec<String>,
        preset: JobPreset,
        track: Option<u32>,
    ) -> Result<String, JobError> {
        let now = now_ms();
        let id = (0..)
            .map(|n| format!("{now:013}-{n}"))
            .find(|id| self.get(id).is_none())
            .expect("a free ID");
        let mut jobs = self.jobs.clone();
        jobs.push(JobRecord {
            id: id.clone(),
            source,
            also,
            pages,
            preset,
            track,
            state: JobState::Queued,
            created_ms: now,
            updated_ms: now,
            partial: None,
            output: None,
            message: None,
        });
        self.commit(jobs)
            .map_err(|error| JobError::Write(error.kind()))?;
        Ok(id)
    }

    /// Moves job `id` to `next` and records `details`, in one write. A job is queued again
    /// only through [`JobStore::retry`], which checks it first.
    pub fn transition(
        &mut self,
        id: &str,
        next: JobState,
        details: Details,
    ) -> Result<(), JobError> {
        if next == JobState::Queued {
            let from = self.get(id).ok_or(JobError::UnknownJob)?.state;
            return Err(JobError::InvalidTransition { from, to: next });
        }
        self.change_state(id, next, |job| {
            if let Some(output) = details.output {
                job.output = Some(output);
            }
            if let Some(message) = details.message {
                job.message = Some(message);
            }
            if details.partial_gone {
                job.partial = None;
            }
        })
    }

    fn change_state(
        &mut self,
        id: &str,
        next: JobState,
        change: impl FnOnce(&mut JobRecord),
    ) -> Result<(), JobError> {
        let mut jobs = self.jobs.clone();
        let job = jobs
            .iter_mut()
            .find(|job| job.id == id)
            .ok_or(JobError::UnknownJob)?;
        if !job.state.can_become(next) {
            return Err(JobError::InvalidTransition {
                from: job.state,
                to: next,
            });
        }
        job.state = next;
        job.updated_ms = now_ms();
        change(job);
        self.commit(jobs)
            .map_err(|error| JobError::Write(error.kind()))
    }

    /// Queues a failed, cancelled or interrupted job again if its sources are unchanged.
    pub fn retry(&mut self, id: &str) -> Result<(), JobError> {
        let job = self.get(id).ok_or(JobError::UnknownJob)?;
        if !job.state.can_become(JobState::Queued) {
            return Err(JobError::InvalidTransition {
                from: job.state,
                to: JobState::Queued,
            });
        }
        if job.partial.is_some() {
            return Err(JobError::CleanupPending);
        }
        for source in std::iter::once(&job.source).chain(&job.also) {
            source.check().map_err(JobError::SourceChanged)?;
        }
        self.change_state(id, JobState::Queued, |job| {
            job.message = None;
            job.output = None;
        })
    }

    /// Records the output a running job reserved, before anything is written to it. A job
    /// has at most one; another is refused until the first is forgotten.
    pub fn record_partial(&mut self, id: &str, partial: Partial) -> Result<(), JobError> {
        self.update(id, |job| {
            if job.state != JobState::Running {
                return Err(JobError::InvalidTransition {
                    from: job.state,
                    to: job.state,
                });
            }
            match &job.partial {
                // One reservation at a time: another would leave the first untracked.
                Some(recorded) if *recorded != partial => Err(JobError::CleanupPending),
                _ => {
                    job.partial = Some(partial);
                    Ok(())
                }
            }
        })
    }

    /// Records that the job's reserved output was published or removed.
    pub fn forget_partial(&mut self, id: &str) -> Result<(), JobError> {
        self.update(id, |job| {
            job.partial = None;
            Ok(())
        })
    }

    /// Records an output reserved outside any job, before anything is written to it, so one
    /// that a crash leaves behind is removed at the next launch.
    pub fn record_loose(&mut self, partial: Partial) -> Result<(), JobError> {
        if self.loose.contains(&partial) {
            return Ok(());
        }
        let mut loose = self.loose.clone();
        loose.push(partial);
        let jobs = self.jobs.clone();
        self.save(jobs, loose)
            .map_err(|error| JobError::Write(error.kind()))
    }

    /// Records that an output reserved outside any job was published or removed.
    pub fn forget_loose(&mut self, partial: &Partial) -> Result<(), JobError> {
        if !self.loose.contains(partial) {
            return Ok(());
        }
        let loose = self
            .loose
            .iter()
            .filter(|kept| *kept != partial)
            .cloned()
            .collect();
        let jobs = self.jobs.clone();
        self.save(jobs, loose)
            .map_err(|error| JobError::Write(error.kind()))
    }

    fn update(
        &mut self,
        id: &str,
        change: impl FnOnce(&mut JobRecord) -> Result<(), JobError>,
    ) -> Result<(), JobError> {
        let mut jobs = self.jobs.clone();
        let job = jobs
            .iter_mut()
            .find(|job| job.id == id)
            .ok_or(JobError::UnknownJob)?;
        change(job)?;
        self.commit(jobs)
            .map_err(|error| JobError::Write(error.kind()))
    }

    /// Removes every finished job from the history. Outputs and sources are not touched.
    pub fn clear_finished(&mut self) -> Result<usize, JobError> {
        let jobs: Vec<JobRecord> = self
            .jobs
            .iter()
            // A job whose reserved output is still unremoved stays, so it is not forgotten.
            .filter(|job| !job.state.is_finished() || job.partial.is_some())
            .cloned()
            .collect();
        let cleared = self.jobs.len() - jobs.len();
        self.commit(jobs)
            .map_err(|error| JobError::Write(error.kind()))?;
        Ok(cleared)
    }

    /// Writes `jobs` and then keeps them. On a failed write, nothing changes.
    fn commit(&mut self, jobs: Vec<JobRecord>) -> io::Result<()> {
        let loose = self.loose.clone();
        self.save(jobs, loose)
    }

    /// Writes `jobs` and `loose` and, once they are on disk, keeps them.
    fn save(&mut self, jobs: Vec<JobRecord>, loose: Vec<Partial>) -> io::Result<()> {
        let staging = self.path.with_extension("json.tmp");
        let written = (|| {
            let mut file = File::create(&staging)?;
            let body = serde_json::to_vec_pretty(&StoreFile {
                version: STORE_VERSION,
                jobs: jobs.clone(),
                loose: loose.clone(),
            })
            .map_err(io::Error::other)?;
            file.write_all(&body)?;
            file.sync_all()?;
            drop(file);
            replace_durably(&staging, &self.path)
        })();
        if let Err(error) = written {
            let _ = fs::remove_file(&staging);
            return Err(error);
        }
        self.jobs = jobs;
        self.loose = loose;
        Ok(())
    }
}

fn nanos(time: SystemTime) -> u128 {
    time.duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0)
}

fn now_ms() -> u64 {
    (nanos(SystemTime::now()) / 1_000_000) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_drive_is_said_plainly_when_the_history_cannot_be_saved() {
        assert_eq!(
            JobError::Write(std::io::ErrorKind::StorageFull).to_string(),
            "The job history could not be saved. The drive is full. Free up some space and try again."
        );
        assert_eq!(
            JobError::Write(std::io::ErrorKind::PermissionDenied).to_string(),
            "The job history could not be saved (permission denied)."
        );
    }
    use proptest::prelude::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("convertit-test-jobs-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn source(&self, name: &str, body: &str) -> Fingerprint {
            let path = self.0.join(name);
            fs::write(&path, body).unwrap();
            Fingerprint::of(&path).unwrap()
        }

        fn store(&self) -> (JobStore, Opened) {
            JobStore::open(&self.0.join("store")).unwrap()
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const ALL: [JobState; 6] = [
        JobState::Queued,
        JobState::Running,
        JobState::Succeeded,
        JobState::Failed,
        JobState::Cancelled,
        JobState::Interrupted,
    ];

    #[test]
    fn only_the_listed_transitions_are_allowed() {
        use JobState::*;
        let allowed = [
            (Queued, Running),
            (Queued, Cancelled),
            (Queued, Interrupted),
            (Running, Succeeded),
            (Running, Failed),
            (Running, Cancelled),
            (Running, Interrupted),
            (Failed, Queued),
            (Cancelled, Queued),
            (Interrupted, Queued),
        ];
        for from in ALL {
            for to in ALL {
                assert_eq!(
                    from.can_become(to),
                    allowed.contains(&(from, to)),
                    "{from:?} -> {to:?}"
                );
            }
        }
    }

    proptest! {
        /// Any sequence of requested changes leaves a job in a state reached only through
        /// allowed transitions, and refused changes leave the record as it was.
        #[test]
        fn refused_transitions_change_nothing(steps in proptest::collection::vec(0..6usize, 1..12)) {
            let dir = Dir::new();
            let (mut store, _) = dir.store();
            let id = store.queue(dir.source("a.mp4", "a"), Preset::Mp3, None).unwrap();
            for step in steps {
                let next = ALL[step];
                let before = store.get(&id).unwrap().clone();
                match store.transition(&id, next, Details::default()) {
                    Ok(()) => prop_assert!(before.state.can_become(next)),
                    Err(JobError::InvalidTransition { from, to }) => {
                        prop_assert_eq!((from, to), (before.state, next));
                        prop_assert_eq!(store.get(&id).unwrap(), &before);
                    }
                    Err(other) => prop_assert!(false, "{other:?}"),
                }
            }
            // What is in memory is what is on disk.
            let state = store.get(&id).unwrap().state;
            drop(store);
            let (reopened, _) = dir.store();
            let expected = if matches!(state, JobState::Queued | JobState::Running) {
                JobState::Interrupted
            } else {
                state
            };
            prop_assert_eq!(reopened.get(&id).unwrap().state, expected);
        }
    }

    #[test]
    fn audio_presets_keep_their_stored_form_and_image_presets_are_objects() {
        use crate::image_convert::{Format, ImagePreset, Quality};
        let image = JobPreset::Image(ImagePreset {
            format: Format::Webp,
            quality: Quality::Small,
        });
        for (preset, json) in [
            (JobPreset::Media(Preset::Mp3), r#""mp3""#),
            (JobPreset::Media(Preset::M4aCopy), r#""m4aCopy""#),
            (image, r#"{"format":"webp","quality":"small"}"#),
        ] {
            assert_eq!(serde_json::to_string(&preset).unwrap(), json);
            assert_eq!(serde_json::from_str::<JobPreset>(json).unwrap(), preset);
        }
        assert!(serde_json::from_str::<JobPreset>(r#""gif""#).is_err());
        assert!(serde_json::from_str::<JobPreset>(r#"{"format":"gif","quality":"high"}"#).is_err());

        // A store written before images keeps loading, and image jobs survive a reopen.
        let dir = Dir::new();
        let (mut store, _) = dir.store();
        let audio = store
            .queue(dir.source("a.mp4", "a"), Preset::Mp3, None)
            .unwrap();
        let picture = store.queue(dir.source("b.png", "b"), image, None).unwrap();
        drop(store);
        let text = fs::read_to_string(dir.0.join("store").join("jobs.json")).unwrap();
        assert!(
            text.contains(r#""preset": "mp3""#) || text.contains(r#""preset":"mp3""#),
            "{text}"
        );
        let (store, _) = dir.store();
        assert_eq!(
            store.get(&audio).unwrap().preset,
            JobPreset::Media(Preset::Mp3)
        );
        assert_eq!(store.get(&picture).unwrap().preset, image);
        assert!(store.get(&picture).unwrap().also.is_empty());
        assert!(!text.contains("also"), "{text}");
    }

    #[test]
    fn cut_presets_round_trip_and_stay_apart_from_image_presets() {
        let fast = JobPreset::Cut(CutPreset {
            part: Part {
                start_ms: 2_500,
                end_ms: 4_000,
            },
            cut: CutMode::Fast,
        });
        let text = serde_json::to_string(&fast).unwrap();
        assert_eq!(
            text,
            r#"{"part":{"startMs":2500,"endMs":4000},"cut":"fast"}"#
        );
        assert_eq!(serde_json::from_str::<JobPreset>(&text).unwrap(), fast);
        let accurate = r#"{"part":{"startMs":0,"endMs":100},"cut":{"accurate":"mp3Small"}}"#;
        assert_eq!(
            serde_json::from_str::<JobPreset>(accurate).unwrap(),
            JobPreset::Cut(CutPreset {
                part: Part {
                    start_ms: 0,
                    end_ms: 100
                },
                cut: CutMode::Accurate(Preset::Mp3Small),
            })
        );
        let image = r#"{"format":"png","quality":"small"}"#;
        assert!(matches!(
            serde_json::from_str::<JobPreset>(image).unwrap(),
            JobPreset::Image(_)
        ));
        for refused in [
            r#"{"part":{"startMs":0,"endMs":100},"cut":"fast","format":"png"}"#,
            r#"{"part":{"startMs":0},"cut":"fast"}"#,
            r#"{"part":{"startMs":0,"endMs":100},"cut":"slow"}"#,
        ] {
            assert!(
                serde_json::from_str::<JobPreset>(refused).is_err(),
                "{refused}"
            );
        }
    }

    #[test]
    fn a_removed_password_is_stored_by_name_and_never_the_password() {
        let unlock = JobPreset::PdfUnlock(UnlockPreset::PdfUnlock);
        assert_eq!(serde_json::to_string(&unlock).unwrap(), r#""pdfUnlock""#);
        assert_eq!(
            serde_json::from_str::<JobPreset>(r#""pdfUnlock""#).unwrap(),
            unlock
        );
        for other in [r#""pdfOptimize""#, r#""merge""#, r#""mp3""#] {
            assert_ne!(serde_json::from_str::<JobPreset>(other).unwrap(), unlock);
        }
        for refused in [
            r#""pdfunlock""#,
            r#"{"pdfUnlock":"x"}"#,
            r#"{"pdfUnlock":{"password":"x"}}"#,
        ] {
            assert!(
                serde_json::from_str::<JobPreset>(refused).is_err(),
                "{refused}"
            );
        }
    }

    #[test]
    fn a_video_conversion_is_stored_as_an_object_with_video() {
        use crate::video_convert::{Quality, SizeCap, VideoPreset};
        for (stored, video, max_size) in [
            (r#"{"video":"balanced"}"#, Quality::Balanced, None),
            (
                r#"{"video":"smaller","maxSize":"480p"}"#,
                Quality::Smaller,
                Some(SizeCap::P480),
            ),
        ] {
            let preset = JobPreset::Video(VideoPreset { video, max_size });
            assert_eq!(serde_json::to_string(&preset).unwrap(), stored);
            assert_eq!(serde_json::from_str::<JobPreset>(stored).unwrap(), preset);
        }
        for refused in [r#"{"video":"best"}"#, r#"{"video":"balanced","track":1}"#] {
            assert!(
                serde_json::from_str::<JobPreset>(refused).is_err(),
                "{refused}"
            );
        }
    }

    #[test]
    fn a_subtitle_extraction_is_stored_with_its_stream_index() {
        let preset = JobPreset::ExtractSubtitles(ExtractSubtitlesPreset {
            extract_subtitles: 3,
        });
        let stored = r#"{"extractSubtitles":3}"#;
        assert_eq!(serde_json::to_string(&preset).unwrap(), stored);
        assert_eq!(serde_json::from_str::<JobPreset>(stored).unwrap(), preset);
        for refused in [
            r#"{"extractSubtitles":-1}"#,
            r#"{"extractSubtitles":"3"}"#,
            r#"{"extractSubtitles":3,"track":1}"#,
        ] {
            assert!(
                serde_json::from_str::<JobPreset>(refused).is_err(),
                "{refused}"
            );
        }
    }

    #[test]
    fn a_burn_in_is_stored_with_its_video_settings_and_subtitles() {
        use crate::video_convert::{Quality, SizeCap};
        for (stored, preset) in [
            (
                r#"{"video":"balanced","burn":{"track":3}}"#,
                BurnPreset {
                    video: Quality::Balanced,
                    max_size: None,
                    burn: BurnChoice::Track(3),
                },
            ),
            (
                r#"{"video":"smaller","maxSize":"720p","burn":{"file":{"codePage":1256}}}"#,
                BurnPreset {
                    video: Quality::Smaller,
                    max_size: Some(SizeCap::P720),
                    burn: BurnChoice::File(BurnFile { code_page: 1256 }),
                },
            ),
        ] {
            let preset = JobPreset::Burn(preset);
            assert_eq!(serde_json::to_string(&preset).unwrap(), stored);
            assert_eq!(serde_json::from_str::<JobPreset>(stored).unwrap(), preset);
        }
        // A plain video conversion is still read as one.
        assert!(matches!(
            serde_json::from_str::<JobPreset>(r#"{"video":"balanced"}"#).unwrap(),
            JobPreset::Video(_)
        ));
        for refused in [
            r#"{"video":"balanced","burn":{}}"#,
            r#"{"video":"balanced","burn":{"track":-1}}"#,
            r#"{"video":"balanced","burn":{"file":{}}}"#,
            r#"{"video":"balanced","burn":{"file":{"codePage":1256,"path":"x"}}}"#,
            r#"{"video":"balanced","burn":{"track":3},"track":1}"#,
        ] {
            assert!(
                serde_json::from_str::<JobPreset>(refused).is_err(),
                "{refused}"
            );
        }
    }

    #[test]
    fn the_pdf_optimize_preset_round_trips_by_name() {
        let optimize = JobPreset::Optimize(OptimizePreset::PdfOptimize);
        assert_eq!(
            serde_json::to_string(&optimize).unwrap(),
            r#""pdfOptimize""#
        );
        assert_eq!(
            serde_json::from_str::<JobPreset>(r#""pdfOptimize""#).unwrap(),
            optimize
        );
        for other in [r#""merge""#, r#""mp3""#] {
            assert_ne!(serde_json::from_str::<JobPreset>(other).unwrap(), optimize);
        }
        assert!(serde_json::from_str::<JobPreset>(r#""pdfoptimize""#).is_err());
    }

    #[test]
    fn pdf_page_presets_round_trip_and_stay_apart_from_other_presets() {
        use crate::pdf_split::PageRange;
        let open = JobPreset::PdfPages(PdfPagesPreset {
            pdf_pages: PageRange {
                first: 8,
                last: None,
            },
        });
        let text = serde_json::to_string(&open).unwrap();
        assert_eq!(text, r#"{"pdfPages":{"first":8,"last":null}}"#);
        assert_eq!(serde_json::from_str::<JobPreset>(&text).unwrap(), open);
        assert_eq!(
            serde_json::from_str::<JobPreset>(r#"{"pdfPages":{"first":1,"last":3}}"#).unwrap(),
            JobPreset::PdfPages(PdfPagesPreset {
                pdf_pages: PageRange {
                    first: 1,
                    last: Some(3)
                },
            })
        );
        for refused in [
            r#"{"pdfPages":{"first":1,"last":3},"cut":"fast"}"#,
            r#"{"pdfPages":{"first":1,"last":3,"step":2}}"#,
            r#"{"pdfPages":{"last":3}}"#,
            r#"{"pdfPages":{"first":-1,"last":3}}"#,
        ] {
            assert!(
                serde_json::from_str::<JobPreset>(refused).is_err(),
                "{refused}"
            );
        }
    }

    #[test]
    fn metadata_removal_is_stored_by_its_mode() {
        use crate::image_metadata::Mode;
        for (mode, text) in [
            (Mode::Location, r#"{"metadata":"location"}"#),
            (Mode::All, r#"{"metadata":"all"}"#),
        ] {
            let preset = JobPreset::Metadata(MetadataPreset { metadata: mode });
            assert_eq!(serde_json::to_string(&preset).unwrap(), text);
            assert_eq!(serde_json::from_str::<JobPreset>(text).unwrap(), preset);
        }
        // An image conversion keeps reading as one.
        let image = r#"{"format":"jpeg","quality":"balanced"}"#;
        assert!(matches!(
            serde_json::from_str::<JobPreset>(image).unwrap(),
            JobPreset::Image(_)
        ));
        for refused in [
            r#"{"metadata":"gps"}"#,
            r#"{"metadata":"all","pdfEdit":{"rotate":90}}"#,
            r#"{"metadata":"location","format":"jpeg","quality":"balanced"}"#,
            r#""metadata""#,
        ] {
            assert!(
                serde_json::from_str::<JobPreset>(refused).is_err(),
                "{refused}"
            );
        }
    }

    #[test]
    fn a_protected_pdf_keeps_its_permissions_and_never_a_password() {
        use crate::pdf_password::Permissions;
        let preset = JobPreset::PdfProtect(PdfProtectPreset {
            pdf_protect: Permissions {
                print: true,
                copy: false,
                edit: false,
            },
        });
        let text = serde_json::to_string(&preset).unwrap();
        assert_eq!(
            text,
            r#"{"pdfProtect":{"print":true,"copy":false,"edit":false}}"#
        );
        assert_eq!(serde_json::from_str::<JobPreset>(&text).unwrap(), preset);
        for refused in [
            r#"{"pdfProtect":{"print":true,"copy":true,"edit":true},"password":"x"}"#,
            r#"{"pdfProtect":{"print":true,"copy":true,"edit":true,"password":"x"}}"#,
            r#"{"pdfProtect":{"print":true,"copy":true}}"#,
            r#"{"pdfProtect":{"print":true,"copy":true,"edit":true},"pdfEdit":"delete"}"#,
            r#"{"pdfProtect":"all"}"#,
        ] {
            assert!(
                serde_json::from_str::<JobPreset>(refused).is_err(),
                "{refused}"
            );
        }
    }

    #[test]
    fn page_edits_keep_their_pages_and_stay_apart_from_other_presets() {
        use crate::pdf_edit::{PageEdit, Turn};
        let rotate = JobPreset::PdfEdit(PdfEditPreset {
            pdf_edit: PageEdit::Rotate(Turn::Half),
        });
        let text = serde_json::to_string(&rotate).unwrap();
        assert_eq!(text, r#"{"pdfEdit":{"rotate":180}}"#);
        assert_eq!(serde_json::from_str::<JobPreset>(&text).unwrap(), rotate);
        for (edit, text) in [
            (PageEdit::Delete, r#"{"pdfEdit":"delete"}"#),
            (PageEdit::Extract, r#"{"pdfEdit":"extract"}"#),
        ] {
            let preset = JobPreset::PdfEdit(PdfEditPreset { pdf_edit: edit });
            assert_eq!(serde_json::to_string(&preset).unwrap(), text);
            assert_eq!(serde_json::from_str::<JobPreset>(text).unwrap(), preset);
        }
        for refused in [
            r#"{"pdfEdit":{"rotate":45}}"#,
            r#"{"pdfEdit":{"rotate":90},"pdfPages":{"first":1,"last":3}}"#,
            r#"{"pdfEdit":"rotate"}"#,
        ] {
            assert!(
                serde_json::from_str::<JobPreset>(refused).is_err(),
                "{refused}"
            );
        }

        let dir = Dir::new();
        let (mut store, _) = dir.store();
        let source = dir.source("a.pdf", "a");
        let id = store
            .queue_pages(source.clone(), vec!["3-1, 5".into()], rotate)
            .unwrap();
        drop(store);
        let (store, _) = dir.store();
        let job = store.get(&id).unwrap();
        assert_eq!(job.preset, rotate);
        assert_eq!(job.source, source);
        assert!(job.also.is_empty());
        assert_eq!(job.pages, ["3-1, 5"]);
    }

    #[test]
    fn merges_record_every_file_in_order_and_retry_checks_them_all() {
        let photos = PhotosPdfPreset {
            photos_pdf: 1_000_000,
        };
        let stored = r#"{"photosPdf":1000000}"#;
        assert_eq!(
            serde_json::to_string(&JobPreset::PhotosPdf(photos)).unwrap(),
            stored
        );
        assert_eq!(
            serde_json::from_str::<JobPreset>(stored).unwrap(),
            JobPreset::PhotosPdf(photos)
        );
        assert!(serde_json::from_str::<JobPreset>(r#"{"photosPdf":1,"x":2}"#).is_err());
        {
            let dir = Dir::new();
            let (mut store, _) = dir.store();
            let (a, b) = (dir.source("a.jpg", "a"), dir.source("b.jpg", "b"));
            let id = store
                .queue_photos(a.clone(), vec![b.clone(), a.clone()], Vec::new(), photos)
                .unwrap();
            let marks = vec!["1".to_string(), String::new(), "0:0,0,5000,5000".into()];
            let marked = store
                .queue_photos(a.clone(), vec![b.clone(), a.clone()], marks.clone(), photos)
                .unwrap();
            // Read back from the file.
            drop(store);
            let (store, _) = dir.store();
            let job = store.get(&id).unwrap();
            assert_eq!(job.preset, JobPreset::PhotosPdf(photos));
            assert_eq!((&job.source, &job.also), (&a, &vec![b, a.clone()]));
            assert!(job.pages.is_empty());
            assert_eq!(store.get(&marked).unwrap().pages, marks);
        }

        let merge = JobPreset::Merge(MergePreset::Merge);
        assert_eq!(serde_json::to_string(&merge).unwrap(), r#""merge""#);
        assert_eq!(
            serde_json::from_str::<JobPreset>(r#""merge""#).unwrap(),
            merge
        );

        let dir = Dir::new();
        let (mut store, _) = dir.store();
        let (a, b, c) = (
            dir.source("a.m4a", "a"),
            dir.source("b.m4a", "b"),
            dir.source("c.m4a", "c"),
        );
        let id = store
            .queue_merge(
                b.clone(),
                vec![a.clone(), c.clone(), a.clone()],
                vec![String::new(), "2-1".into(), String::new(), "3".into()],
            )
            .unwrap();
        drop(store);
        let (mut store, _) = dir.store();
        let job = store.get(&id).unwrap();
        assert_eq!(job.preset, merge);
        assert_eq!(job.source, b);
        assert_eq!(job.also, [a.clone(), c.clone(), a.clone()]);
        assert_eq!(job.pages, ["", "2-1", "", "3"]);
        assert_eq!(job.track, None);

        // Interrupted by the reopen; a later file that changed stops the retry.
        fs::write(&c.path, "c, edited").unwrap();
        let Err(JobError::SourceChanged(message)) = store.retry(&id) else {
            panic!("a merge with an edited file was retried");
        };
        assert!(message.contains("c.m4a"), "{message}");
        // Every file is checked, in order.
        fs::remove_file(&a.path).unwrap();
        let Err(JobError::SourceChanged(message)) = store.retry(&id) else {
            panic!("a merge with a deleted file was retried");
        };
        assert!(message.contains("a.m4a"), "{message}");
    }

    #[test]
    fn a_burn_in_keeps_its_subtitle_file_and_retry_checks_it() {
        use crate::video_convert::Quality;
        let dir = Dir::new();
        let (mut store, _) = dir.store();
        let video = dir.source("film.mkv", "video");
        let subtitles = dir.source("film.srt", "subtitles");
        let preset = BurnPreset {
            video: Quality::Balanced,
            max_size: None,
            burn: BurnChoice::File(BurnFile { code_page: 1256 }),
        };
        let id = store
            .queue_burn(video.clone(), Some(subtitles.clone()), preset)
            .unwrap();
        let track = store
            .queue_burn(
                video.clone(),
                None,
                BurnPreset {
                    burn: BurnChoice::Track(2),
                    ..preset
                },
            )
            .unwrap();
        drop(store);
        let (mut store, _) = dir.store();
        let job = store.get(&id).unwrap();
        assert_eq!(job.preset, JobPreset::Burn(preset));
        assert_eq!(job.also, std::slice::from_ref(&subtitles));
        assert!(store.get(&track).unwrap().also.is_empty());

        // Interrupted by the reopen; an edited subtitle file stops the retry.
        fs::write(&subtitles.path, "subtitles, edited").unwrap();
        let Err(JobError::SourceChanged(message)) = store.retry(&id) else {
            panic!("a burn-in with an edited subtitle file was retried");
        };
        assert!(message.contains("film.srt"), "{message}");
    }

    #[test]
    fn jobs_left_running_are_interrupted_and_their_partial_output_is_handed_back() {
        let dir = Dir::new();
        let (mut store, _) = dir.store();
        let running = store
            .queue(dir.source("a.mp4", "a"), Preset::Mp3, None)
            .unwrap();
        store
            .transition(&running, JobState::Running, Details::default())
            .unwrap();
        let reserved = dir.0.join(".convertit-1-1.part");
        fs::write(&reserved, "half").unwrap();
        let partial = Partial::of(&reserved).unwrap();
        store.record_partial(&running, partial.clone()).unwrap();
        let queued = store
            .queue(dir.source("b.mp4", "b"), Preset::Mp3, None)
            .unwrap();
        let done = store
            .queue(dir.source("c.mp4", "c"), Preset::M4aCopy, Some(2))
            .unwrap();
        store
            .transition(&done, JobState::Running, Details::default())
            .unwrap();
        let output = dir.0.join("c.m4a");
        store
            .transition(
                &done,
                JobState::Succeeded,
                Details {
                    output: Some(output.clone()),
                    ..Details::default()
                },
            )
            .unwrap();
        // Only a running job can reserve an output.
        assert!(store.record_partial(&done, partial.clone()).is_err());
        drop(store);

        let (store, opened) = dir.store();
        assert_eq!(opened.notice, None);
        // Only the running job's reserved output is handed back; a finished output never is.
        assert_eq!(opened.partials, [(running.clone(), partial.clone())]);
        for id in [&running, &queued] {
            let job = store.get(id).unwrap();
            assert_eq!(job.state, JobState::Interrupted);
            assert!(job.message.as_deref().unwrap().contains("closed"));
        }
        let finished = store.get(&done).unwrap();
        assert_eq!(finished.state, JobState::Succeeded);
        assert_eq!(finished.output.as_ref(), Some(&output));
        // The partial stays recorded, and is handed back at every launch, until its removal
        // is confirmed: a crash during cleanup does not lose it.
        assert_eq!(
            store.get(&running).unwrap().partial.as_ref(),
            Some(&partial)
        );
        drop(store);
        let (mut store, opened) = dir.store();
        assert_eq!(opened.partials, [(running.clone(), partial.clone())]);
        assert!(partial.is_on_disk());
        assert!(matches!(
            store.retry(&running),
            Err(JobError::CleanupPending)
        ));
        store.forget_partial(&running).unwrap();
        drop(store);
        let (store, opened) = dir.store();
        assert!(opened.partials.is_empty());
        assert_eq!(store.get(&running).unwrap().partial, None);
    }

    #[test]
    fn outputs_reserved_outside_a_job_are_handed_back_until_forgotten() {
        let dir = Dir::new();
        let (mut store, opened) = dir.store();
        assert!(opened.loose.is_empty());
        let id = store
            .queue(dir.source("a.mp4", "a"), Preset::Mp3, None)
            .unwrap();
        let first = dir.0.join(".convertit-1-1.part");
        let second = dir.0.join(".convertit-1-2.part");
        fs::write(&first, "half").unwrap();
        fs::write(&second, "half").unwrap();
        let (first, second) = (Partial::of(&first).unwrap(), Partial::of(&second).unwrap());
        store.record_loose(first.clone()).unwrap();
        store.record_loose(second.clone()).unwrap();
        // Recording one twice keeps one record.
        store.record_loose(first.clone()).unwrap();
        // Changing and clearing jobs keeps them.
        store
            .transition(&id, JobState::Cancelled, Details::default())
            .unwrap();
        assert_eq!(store.clear_finished().unwrap(), 1);
        drop(store);

        // Handed back at every launch, and kept, until forgotten.
        let (store, opened) = dir.store();
        assert_eq!(opened.loose, [first.clone(), second.clone()]);
        assert!(opened.partials.is_empty());
        assert!(store.jobs().is_empty());
        drop(store);
        let (mut store, opened) = dir.store();
        assert_eq!(opened.loose, [first.clone(), second.clone()]);
        store.forget_loose(&first).unwrap();
        // Forgetting one that is not recorded writes nothing and fails nothing.
        store.forget_loose(&first).unwrap();
        drop(store);
        let (_, opened) = dir.store();
        assert_eq!(opened.loose, [second]);
    }

    #[test]
    fn a_store_written_before_loose_outputs_opens_with_none() {
        let dir = Dir::new();
        let (mut store, _) = dir.store();
        store
            .queue(dir.source("a.mp4", "a"), Preset::Mp3, None)
            .unwrap();
        drop(store);
        // With none recorded the field is left out, as a store from before it was.
        let text = fs::read_to_string(dir.0.join("store").join(STORE_FILE)).unwrap();
        assert!(!text.contains("loose"), "{text}");
        let (store, opened) = dir.store();
        assert_eq!(opened, Opened::default());
        assert_eq!(store.jobs().len(), 1);
    }

    #[test]
    fn retry_runs_only_on_an_unchanged_source() {
        let dir = Dir::new();
        let (mut store, _) = dir.store();
        let source = dir.source("a.mp4", "original");
        let id = store.queue(source.clone(), Preset::Mp3, None).unwrap();
        assert!(matches!(
            store.retry(&id),
            Err(JobError::InvalidTransition { .. })
        ));
        store
            .transition(&id, JobState::Running, Details::default())
            .unwrap();
        store
            .transition(
                &id,
                JobState::Failed,
                Details {
                    message: Some("The folder is read-only.".into()),
                    ..Details::default()
                },
            )
            .unwrap();

        fs::write(&source.path, "edited, and longer").unwrap();
        let Err(JobError::SourceChanged(message)) = store.retry(&id) else {
            panic!("an edited source was retried");
        };
        assert!(message.contains("changed after it was queued"), "{message}");
        fs::remove_file(&source.path).unwrap();
        let Err(JobError::SourceChanged(message)) = store.retry(&id) else {
            panic!("a missing source was retried");
        };
        assert!(message.contains("moved, renamed or deleted"), "{message}");
        assert_eq!(store.get(&id).unwrap().state, JobState::Failed);

        fs::write(&source.path, "original").unwrap();
        // Same size and contents, but a new write time: still treated as changed.
        let rewritten = Fingerprint::of(&source.path).unwrap();
        if rewritten != source {
            assert!(store.retry(&id).is_err());
        }
        let other = store.queue(rewritten, Preset::Mp3, None).unwrap();
        store
            .transition(&other, JobState::Cancelled, Details::default())
            .unwrap();
        store.retry(&other).unwrap();
        let job = store.get(&other).unwrap();
        assert_eq!(job.state, JobState::Queued);
        assert_eq!(job.message, None);
    }

    #[test]
    fn clearing_the_history_keeps_active_jobs_and_files() {
        let dir = Dir::new();
        let (mut store, _) = dir.store();
        let source = dir.source("a.mp4", "a");
        let output = dir.0.join("a.mp3");
        fs::write(&output, "converted").unwrap();
        let done = store.queue(source.clone(), Preset::Mp3, None).unwrap();
        store
            .transition(&done, JobState::Running, Details::default())
            .unwrap();
        store
            .transition(
                &done,
                JobState::Succeeded,
                Details {
                    output: Some(output.clone()),
                    ..Details::default()
                },
            )
            .unwrap();
        let cancelled = store.queue(source.clone(), Preset::Mp3, None).unwrap();
        store
            .transition(&cancelled, JobState::Cancelled, Details::default())
            .unwrap();
        let active = store.queue(source.clone(), Preset::Mp3, None).unwrap();
        store
            .transition(&active, JobState::Running, Details::default())
            .unwrap();

        assert_eq!(store.clear_finished().unwrap(), 2);
        let ids: Vec<&str> = store.jobs().iter().map(|job| job.id.as_str()).collect();
        assert_eq!(ids, [active.as_str()]);
        assert_eq!(fs::read_to_string(&output).unwrap(), "converted");
        assert!(source.path.exists());
        drop(store);
        assert_eq!(dir.store().0.jobs().len(), 1);
    }

    #[test]
    fn a_reservation_is_identified_by_its_own_handle() {
        let dir = Dir::new();
        let reserved = ReservedOutput::create(&dir.0).unwrap();
        let temp = reserved.temp_path().to_path_buf();
        assert!(Partial::reserved(&reserved).is_on_disk());
        // Another file takes the path before the identity is recorded.
        fs::rename(&temp, dir.0.join("moved.part")).unwrap();
        fs::write(&temp, "someone else's").unwrap();
        let partial = Partial::reserved(&reserved);
        assert_eq!(partial.path, temp);
        assert!(
            !partial.is_on_disk(),
            "the replacement is not the reservation"
        );
        fs::remove_file(&temp).unwrap();
    }

    #[test]
    fn queueing_again_and_second_reservations_go_through_the_checks() {
        let dir = Dir::new();
        let (mut store, _) = dir.store();
        let source = dir.source("a.mp4", "a");
        let id = store.queue(source.clone(), Preset::Mp3, None).unwrap();
        store
            .transition(&id, JobState::Running, Details::default())
            .unwrap();
        let first = dir.0.join(".convertit-1-1.part");
        let second = dir.0.join(".convertit-1-2.part");
        fs::write(&first, "1").unwrap();
        fs::write(&second, "2").unwrap();
        let first = Partial::of(&first).unwrap();
        store.record_partial(&id, first.clone()).unwrap();
        // Recording the same one again is harmless; another is refused.
        store.record_partial(&id, first.clone()).unwrap();
        let on_disk = fs::read(dir.0.join("store").join(STORE_FILE)).unwrap();
        assert_eq!(
            store.record_partial(&id, Partial::of(&second).unwrap()),
            Err(JobError::CleanupPending)
        );
        assert_eq!(store.get(&id).unwrap().partial.as_ref(), Some(&first));
        assert_eq!(
            fs::read(dir.0.join("store").join(STORE_FILE)).unwrap(),
            on_disk
        );

        store
            .transition(&id, JobState::Failed, Details::default())
            .unwrap();
        // Only retry queues a job again: never past a pending cleanup or a changed source.
        assert!(matches!(
            store.transition(&id, JobState::Queued, Details::default()),
            Err(JobError::InvalidTransition { .. })
        ));
        assert_eq!(store.retry(&id), Err(JobError::CleanupPending));
        store.forget_partial(&id).unwrap();
        fs::write(&source.path, "edited, and longer").unwrap();
        assert!(matches!(
            store.transition(&id, JobState::Queued, Details::default()),
            Err(JobError::InvalidTransition { .. })
        ));
        assert!(matches!(store.retry(&id), Err(JobError::SourceChanged(_))));
        assert_eq!(store.get(&id).unwrap().state, JobState::Failed);
    }

    #[test]
    fn a_partial_replaced_by_another_file_is_not_its_own() {
        let dir = Dir::new();
        let reserved = dir.0.join(".convertit-1-2.part");
        fs::write(&reserved, "half").unwrap();
        let partial = Partial::of(&reserved).unwrap();
        assert!(partial.is_on_disk());
        // After a crash another file takes the path: it is not the reservation.
        fs::remove_file(&reserved).unwrap();
        fs::write(&reserved, "someone else's").unwrap();
        assert!(!partial.is_on_disk());
        fs::remove_file(&reserved).unwrap();
        assert!(!partial.is_on_disk());
    }

    #[test]
    fn a_transition_changes_only_the_state_and_its_details() {
        let dir = Dir::new();
        let (mut store, _) = dir.store();
        let id = store
            .queue(dir.source("a.mp4", "a"), Preset::Mp3, Some(1))
            .unwrap();
        let before = store.get(&id).unwrap().clone();
        let skip = Details {
            output: Some(dir.0.join("a.mp3")),
            ..Details::default()
        };
        assert!(matches!(
            store.transition(&id, JobState::Succeeded, skip),
            Err(JobError::InvalidTransition { .. })
        ));
        assert_eq!(store.get(&id).unwrap(), &before);
        store
            .transition(
                &id,
                JobState::Cancelled,
                Details {
                    message: Some("Cancelled.".into()),
                    ..Details::default()
                },
            )
            .unwrap();
        let after = store.get(&id).unwrap();
        assert_eq!(after.state, JobState::Cancelled);
        assert_eq!(after.message.as_deref(), Some("Cancelled."));
        assert_eq!(
            (
                &after.id,
                &after.source,
                after.preset,
                after.track,
                after.created_ms
            ),
            (
                &before.id,
                &before.source,
                before.preset,
                before.track,
                before.created_ms
            )
        );
    }

    #[test]
    fn one_owner_at_a_time() {
        let dir = Dir::new();
        let (mut first, _) = dir.store();
        let id = first
            .queue(dir.source("a.mp4", "a"), Preset::Mp3, None)
            .unwrap();
        first
            .transition(&id, JobState::Running, Details::default())
            .unwrap();
        let on_disk = fs::read(dir.0.join("store").join(STORE_FILE)).unwrap();
        // A second Convertit process neither interrupts the running job nor writes.
        let Err(error) = JobStore::open(&dir.0.join("store")) else {
            panic!("a second owner opened the store");
        };
        assert_eq!(error.kind(), io::ErrorKind::ResourceBusy);
        assert_eq!(
            fs::read(dir.0.join("store").join(STORE_FILE)).unwrap(),
            on_disk
        );
        drop(first);
        let (second, _) = dir.store();
        assert_eq!(second.get(&id).unwrap().state, JobState::Interrupted);
    }

    #[test]
    fn a_corrupt_or_foreign_store_is_set_aside() {
        for body in [&b"{not json"[..], br#"{"version": 99, "jobs": []}"#] {
            let dir = Dir::new();
            let store_dir = dir.0.join("store");
            fs::create_dir_all(&store_dir).unwrap();
            fs::write(store_dir.join(STORE_FILE), body).unwrap();
            let (mut store, opened) = dir.store();
            assert!(store.jobs().is_empty());
            let notice = opened.notice.unwrap();
            assert!(notice.contains("set aside"), "{notice}");
            let kept: Vec<_> = fs::read_dir(&store_dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|name| name != STORE_FILE && name != ".lock")
                .collect();
            assert_eq!(kept.len(), 1, "{kept:?}");
            assert_eq!(fs::read(store_dir.join(&kept[0])).unwrap(), body);
            // The new store works.
            store
                .queue(dir.source("a.mp4", "a"), Preset::Mp3, None)
                .unwrap();
            drop(store);
            assert_eq!(dir.store().0.jobs().len(), 1);
        }
    }

    #[test]
    fn a_failed_write_changes_nothing() {
        let dir = Dir::new();
        let (mut store, _) = dir.store();
        let id = store
            .queue(dir.source("a.mp4", "a"), Preset::Mp3, None)
            .unwrap();
        let before = store.jobs().to_vec();
        let on_disk = fs::read(dir.0.join("store").join(STORE_FILE)).unwrap();
        // A folder in the staging file's place makes every write fail, as a full disk would.
        let staging = dir.0.join("store").join("jobs.json.tmp");
        fs::create_dir(&staging).unwrap();
        let error = store
            .transition(&id, JobState::Running, Details::default())
            .unwrap_err();
        assert!(matches!(error, JobError::Write(_)), "{error:?}");
        assert!(error.to_string().contains("could not be saved"));
        assert!(
            store
                .queue(dir.source("b.mp4", "b"), Preset::Mp3, None)
                .is_err()
        );
        let loose = Partial::of(&dir.source("b.mp4", "b").path).unwrap();
        assert!(matches!(
            store.record_loose(loose.clone()),
            Err(JobError::Write(_))
        ));
        assert_eq!(store.jobs(), &before[..]);
        assert_eq!(
            fs::read(dir.0.join("store").join(STORE_FILE)).unwrap(),
            on_disk
        );
        fs::remove_dir(&staging).unwrap();
        // The failed record was not kept: forgetting it writes nothing.
        store.forget_loose(&loose).unwrap();
        assert_eq!(
            fs::read(dir.0.join("store").join(STORE_FILE)).unwrap(),
            on_disk
        );
        store
            .transition(&id, JobState::Running, Details::default())
            .unwrap();
    }

    #[test]
    fn an_ending_forgets_the_reservation_only_when_it_is_gone() {
        let dir = Dir::new();
        let (mut store, _) = dir.store();
        let path = dir.0.join(".convertit-1-1.part");
        fs::write(&path, "partial").unwrap();
        let partial = Partial::of(&path).unwrap();
        let mut ended = Vec::new();
        for gone in [false, true] {
            let id = store
                .queue(dir.source("a.mp4", "a"), Preset::Mp3, None)
                .unwrap();
            store
                .transition(&id, JobState::Running, Details::default())
                .unwrap();
            store.record_partial(&id, partial.clone()).unwrap();
            let details = Details {
                message: Some("FFmpeg failed.".into()),
                partial_gone: gone,
                ..Details::default()
            };
            store.transition(&id, JobState::Failed, details).unwrap();
            ended.push(id);
        }
        drop(store);
        let (store, opened) = dir.store();
        assert_eq!(opened.partials, [(ended[0].clone(), partial.clone())]);
        assert_eq!(store.get(&ended[1]).unwrap().partial, None);
        assert_eq!(store.get(&ended[1]).unwrap().state, JobState::Failed);
    }
}
