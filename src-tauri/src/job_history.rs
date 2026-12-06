//! This window's job history (#18): the [`JobStore`] conversions record into.
//!
//! The store opens at launch, or on first use if another window held it then. Opening it
//! recovers the last session: jobs left queued or running become interrupted, and the
//! unfinished outputs they reserved are removed if they are still the files Convertit
//! created. One that cannot be removed now stays recorded and is tried again next launch.

use std::path::PathBuf;
use std::sync::Mutex;

use crate::convert_job::JobEnd;
use crate::job_store::{Details, JobError, JobState, JobStore};
use crate::output_file;

pub const IN_USE: &str = "Another Convertit window is converting files. Close it to convert here.";

pub struct JobHistory {
    /// `None` when the app's data folder could not be found.
    dir: Option<PathBuf>,
    store: Mutex<Option<JobStore>>,
}

impl JobHistory {
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self {
            dir,
            store: Mutex::new(None),
        }
    }

    /// Runs `change` on the store, opening it and recovering the last session first if
    /// this window does not hold it yet.
    pub fn with<R>(
        &self,
        change: impl FnOnce(&mut JobStore) -> Result<R, JobError>,
    ) -> Result<R, String> {
        let mut held = self
            .store
            .lock()
            .map_err(|_| "The job history is unavailable.".to_string())?;
        let store = match &mut *held {
            Some(store) => store,
            empty => empty.insert(self.open()?),
        };
        change(store).map_err(|error| error.to_string())
    }

    fn open(&self) -> Result<JobStore, String> {
        let dir = self
            .dir
            .as_deref()
            .ok_or("The job history has no folder to live in.")?;
        let (mut store, opened) = JobStore::open(dir).map_err(|error| {
            if error.kind() == std::io::ErrorKind::ResourceBusy {
                IN_USE.to_string()
            } else {
                format!("The job history could not be opened ({}).", error.kind())
            }
        })?;
        for (id, partial) in opened.partials {
            let identity = (partial.volume, partial.file);
            if output_file::remove_unsettled(&partial.path, identity).unwrap_or(false) {
                // A failed write keeps the record, so the next launch tries again.
                let _ = store.forget_partial(&id);
            }
        }
        Ok(store)
    }
}

/// The state and details a job's ending records. Its reserved output is forgotten only
/// when the job removed or published it.
pub fn ending(end: &JobEnd) -> (JobState, Details) {
    match end {
        JobEnd::Finished { output } => (
            JobState::Succeeded,
            Details {
                output: Some(output.clone()),
                message: None,
                partial_gone: true,
            },
        ),
        JobEnd::Cancelled { cleaned } => (
            JobState::Cancelled,
            Details {
                output: None,
                message: None,
                partial_gone: *cleaned,
            },
        ),
        JobEnd::Failed { message, cleaned } => (
            JobState::Failed,
            Details {
                output: None,
                message: Some(message.clone()),
                partial_gone: *cleaned,
            },
        ),
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::job_store::{Fingerprint, Partial};
    use crate::media_convert::Preset;
    use crate::output_file::ReservedOutput;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("convertit-history-{}-{n}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn history(&self) -> JobHistory {
            JobHistory::new(Some(self.0.join("jobs")))
        }

        /// A running job with a recorded, kept reservation, as a crash during FFmpeg leaves
        /// it. Without `kept`, the crash came after recording and before keeping.
        fn crashed_job(&self, history: &JobHistory, kept: bool) -> (String, PathBuf) {
            let source = self.0.join("a.mp4");
            fs::write(&source, "source").unwrap();
            let mut reserved = ReservedOutput::create(&self.0).unwrap();
            let temp = reserved.temp_path().to_path_buf();
            let id = history
                .with(|store| {
                    let id = store.queue(Fingerprint::of(&source).unwrap(), Preset::Mp3, None)?;
                    store.transition(&id, JobState::Running, Details::default())?;
                    store.record_partial(&id, Partial::reserved(&reserved))?;
                    Ok(id)
                })
                .unwrap();
            if kept {
                reserved.keep().unwrap();
                fs::write(&temp, "half an mp3").unwrap();
            }
            reserved.abandon();
            (id, temp)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn opening_removes_what_a_crashed_job_left_and_keeps_everything_else() {
        let dir = Dir::new();
        let history = dir.history();
        let (crashed, temp) = dir.crashed_job(&history, true);
        let (unkept, gone) = dir.crashed_job(&history, false);
        // Windows removed the file that was never kept.
        assert!(!gone.exists());
        let (replaced, taken) = dir.crashed_job(&history, true);
        // Someone else's file took the second reservation's name.
        fs::remove_file(&taken).unwrap();
        fs::write(&taken, "not Convertit's").unwrap();
        drop(history);

        let history = dir.history();
        let jobs = history.with(|store| Ok(store.jobs().to_vec())).unwrap();
        assert!(!temp.exists());
        assert_eq!(fs::read_to_string(&taken).unwrap(), "not Convertit's");
        assert_eq!(fs::read_to_string(dir.0.join("a.mp4")).unwrap(), "source");
        for id in [&crashed, &unkept, &replaced] {
            let job = jobs.iter().find(|job| &job.id == id).unwrap();
            assert_eq!(job.state, JobState::Interrupted);
            assert_eq!(job.partial, None);
        }
    }

    #[test]
    fn a_partial_that_cannot_be_removed_yet_stays_recorded() {
        let dir = Dir::new();
        let history = dir.history();
        let (id, temp) = dir.crashed_job(&history, true);
        drop(history);
        // Open without sharing DELETE, so removal fails for now.
        let busy = {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
            fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(&temp)
                .unwrap()
        };
        let history = dir.history();
        let partial = history
            .with(|store| Ok(store.get(&id).unwrap().partial.clone()))
            .unwrap();
        assert!(partial.is_some());
        assert!(temp.exists());
        drop((busy, history));

        let history = dir.history();
        history.with(|_| Ok(())).unwrap();
        assert!(!temp.exists());
    }

    #[test]
    fn a_second_window_is_told_the_history_is_in_use() {
        let dir = Dir::new();
        let first = dir.history();
        first.with(|_| Ok(())).unwrap();
        let second = dir.history();
        assert_eq!(second.with(|_| Ok(())).unwrap_err(), IN_USE);
        drop(first);
        second.with(|_| Ok(())).unwrap();
        assert!(JobHistory::new(None).with(|_| Ok(())).is_err());
    }

    #[test]
    fn endings_forget_the_reservation_only_once_it_is_gone() {
        let output = PathBuf::from(r"C:\music\a.mp3");
        let (state, details) = ending(&JobEnd::Finished {
            output: output.clone(),
        });
        assert_eq!(state, JobState::Succeeded);
        assert_eq!(details.output, Some(output));
        assert!(details.partial_gone);
        for cleaned in [true, false] {
            let (state, details) = ending(&JobEnd::Cancelled { cleaned });
            assert_eq!(
                (state, details.partial_gone),
                (JobState::Cancelled, cleaned)
            );
            let (state, details) = ending(&JobEnd::Failed {
                message: "FFmpeg failed.".into(),
                cleaned,
            });
            assert_eq!((state, details.partial_gone), (JobState::Failed, cleaned));
            assert_eq!(details.message.as_deref(), Some("FFmpeg failed."));
        }
    }
}
