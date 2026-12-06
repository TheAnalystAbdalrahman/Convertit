//! Durable records of conversion jobs (#18), kept only in the app's local data directory.
//!
//! Every change is written to `jobs.json` before it counts: the new list goes to a staging
//! file, is flushed, and then replaces the old one with a write-through rename. A write that
//! fails, for example on a full disk, leaves both the file and the records in memory as they
//! were.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::media_convert::Preset;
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

/// One conversion and what happened to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRecord {
    pub id: String,
    pub source: Fingerprint,
    pub preset: Preset,
    pub track: Option<u32>,
    pub state: JobState,
    pub created_ms: u64,
    pub updated_ms: u64,
    /// The reserved, unfinished output while it exists. Never a published output. The
    /// caller clears it once the output is published or removed.
    pub partial: Option<PathBuf>,
    /// The published output of a job that succeeded.
    pub output: Option<PathBuf>,
    /// Why the job failed, was cancelled or was interrupted.
    pub message: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoreFile {
    version: u32,
    jobs: Vec<JobRecord>,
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
    /// The record could not be written; nothing changed.
    Write(io::ErrorKind),
}

impl std::fmt::Display for JobError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JobError::UnknownJob => f.write_str("This job is no longer in the history."),
            JobError::InvalidTransition { .. } => f.write_str("This job cannot do that now."),
            JobError::SourceChanged(message) => f.write_str(message),
            JobError::Write(kind) => write!(f, "The job history could not be saved ({kind})."),
        }
    }
}

/// What opening the store found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Opened {
    /// Set when the old store could not be used; it was kept beside the new one.
    pub notice: Option<String>,
    /// Reserved outputs of jobs that were running, for the caller to remove. Each job's
    /// `partial` stays recorded until [`JobStore::forget_partial`] confirms the removal.
    pub partials: Vec<(String, PathBuf)>,
}

pub struct JobStore {
    path: PathBuf,
    jobs: Vec<JobRecord>,
}

impl JobStore {
    /// Opens the store in `dir`, marking every job that was queued or running as
    /// interrupted. A store that cannot be read, or that an older or newer version wrote,
    /// is renamed aside and replaced by an empty one.
    pub fn open(dir: &Path) -> io::Result<(Self, Opened)> {
        fs::create_dir_all(dir)?;
        let path = dir.join(STORE_FILE);
        let mut opened = Opened::default();
        let jobs = match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<StoreFile>(&bytes) {
                Ok(file) if file.version == STORE_VERSION => file.jobs,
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
                    Vec::new()
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        let mut store = Self { path, jobs };
        let now = now_ms();
        let mut jobs = store.jobs.clone();
        for job in &mut jobs {
            if matches!(job.state, JobState::Queued | JobState::Running) {
                job.state = JobState::Interrupted;
                job.updated_ms = now;
                job.message = Some("Convertit closed before this job finished.".into());
                if let Some(partial) = &job.partial {
                    opened.partials.push((job.id.clone(), partial.clone()));
                }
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
        preset: Preset,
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

    /// Moves job `id` to `next` and lets `change` fill in the details, all in one write.
    pub fn transition(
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

    /// Queues a failed, cancelled or interrupted job again if its source is unchanged.
    pub fn retry(&mut self, id: &str) -> Result<(), JobError> {
        let job = self.get(id).ok_or(JobError::UnknownJob)?;
        job.source.check().map_err(JobError::SourceChanged)?;
        self.transition(id, JobState::Queued, |job| {
            job.message = None;
            job.output = None;
        })
    }

    /// Records that the job's reserved output was removed.
    pub fn forget_partial(&mut self, id: &str) -> Result<(), JobError> {
        let mut jobs = self.jobs.clone();
        let job = jobs
            .iter_mut()
            .find(|job| job.id == id)
            .ok_or(JobError::UnknownJob)?;
        if job.state == JobState::Running {
            return Err(JobError::InvalidTransition {
                from: job.state,
                to: job.state,
            });
        }
        job.partial = None;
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
        let staging = self.path.with_extension("json.tmp");
        let written = (|| {
            let mut file = File::create(&staging)?;
            let body = serde_json::to_vec_pretty(&StoreFile {
                version: STORE_VERSION,
                jobs: jobs.clone(),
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
                match store.transition(&id, next, |_| {}) {
                    Ok(()) => prop_assert!(before.state.can_become(next)),
                    Err(JobError::InvalidTransition { from, to }) => {
                        prop_assert_eq!((from, to), (before.state, next));
                        prop_assert_eq!(store.get(&id).unwrap(), &before);
                    }
                    Err(other) => prop_assert!(false, "{other:?}"),
                }
            }
            // What is in memory is what is on disk.
            let (reopened, _) = dir.store();
            let state = store.get(&id).unwrap().state;
            let expected = if matches!(state, JobState::Queued | JobState::Running) {
                JobState::Interrupted
            } else {
                state
            };
            prop_assert_eq!(reopened.get(&id).unwrap().state, expected);
        }
    }

    #[test]
    fn jobs_left_running_are_interrupted_and_their_partial_output_is_handed_back() {
        let dir = Dir::new();
        let (mut store, _) = dir.store();
        let running = store
            .queue(dir.source("a.mp4", "a"), Preset::Mp3, None)
            .unwrap();
        let partial = dir.0.join(".convertit-1-1.part");
        store
            .transition(&running, JobState::Running, |job| {
                job.partial = Some(partial.clone())
            })
            .unwrap();
        let queued = store
            .queue(dir.source("b.mp4", "b"), Preset::Mp3, None)
            .unwrap();
        let done = store
            .queue(dir.source("c.mp4", "c"), Preset::M4aCopy, Some(2))
            .unwrap();
        store.transition(&done, JobState::Running, |_| {}).unwrap();
        let output = dir.0.join("c.m4a");
        store
            .transition(&done, JobState::Succeeded, |job| {
                job.output = Some(output.clone())
            })
            .unwrap();
        drop(store);

        let (mut store, opened) = dir.store();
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
        // The partial stays recorded until its removal is confirmed.
        assert_eq!(
            store.get(&running).unwrap().partial.as_ref(),
            Some(&partial)
        );
        store.forget_partial(&running).unwrap();
        drop(store);
        let (store, opened) = dir.store();
        assert!(opened.partials.is_empty());
        assert_eq!(store.get(&running).unwrap().partial, None);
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
        store.transition(&id, JobState::Running, |_| {}).unwrap();
        store
            .transition(&id, JobState::Failed, |job| {
                job.message = Some("The folder is read-only.".into())
            })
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
            .transition(&other, JobState::Cancelled, |_| {})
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
        store.transition(&done, JobState::Running, |_| {}).unwrap();
        store
            .transition(&done, JobState::Succeeded, |job| {
                job.output = Some(output.clone())
            })
            .unwrap();
        let cancelled = store.queue(source.clone(), Preset::Mp3, None).unwrap();
        store
            .transition(&cancelled, JobState::Cancelled, |_| {})
            .unwrap();
        let active = store.queue(source.clone(), Preset::Mp3, None).unwrap();
        store
            .transition(&active, JobState::Running, |_| {})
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
                .filter(|name| name != STORE_FILE)
                .collect();
            assert_eq!(kept.len(), 1, "{kept:?}");
            assert_eq!(fs::read(store_dir.join(&kept[0])).unwrap(), body);
            // The new store works.
            store
                .queue(dir.source("a.mp4", "a"), Preset::Mp3, None)
                .unwrap();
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
            .transition(&id, JobState::Running, |_| {})
            .unwrap_err();
        assert!(matches!(error, JobError::Write(_)), "{error:?}");
        assert!(error.to_string().contains("could not be saved"));
        assert!(
            store
                .queue(dir.source("b.mp4", "b"), Preset::Mp3, None)
                .is_err()
        );
        assert_eq!(store.jobs(), &before[..]);
        assert_eq!(
            fs::read(dir.0.join("store").join(STORE_FILE)).unwrap(),
            on_disk
        );
        fs::remove_dir(&staging).unwrap();
        store.transition(&id, JobState::Running, |_| {}).unwrap();
    }
}
