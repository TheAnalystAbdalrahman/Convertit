//! This window's job history (#18): the [`JobStore`] conversions record into.
//!
//! The store opens at launch, or on first use if another window held it then. Opening it
//! recovers the last session: jobs left queued or running become interrupted, and the
//! unfinished outputs they reserved, or that were reserved outside any job, are removed if
//! they are still the files Convertit created. One that cannot be removed now stays recorded
//! and is tried again next launch.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Serialize;

use crate::convert_job::JobEnd;
use crate::job_store::{Details, JobError, JobPreset, JobRecord, JobState, JobStore, Partial};
use crate::output_file;

/// Where an output reserved outside any job, such as a tagged copy or a checksum list, is
/// recorded before it stops deleting itself, so one that a crash leaves behind is removed at
/// the next launch.
pub trait Ledger {
    /// Records `partial`, or says why it could not be recorded.
    fn record(&self, partial: &Partial) -> Result<(), String>;
    /// Called once the file is gone, published or removed.
    fn forget(&self, partial: &Partial);
}

impl Ledger for JobHistory {
    fn record(&self, partial: &Partial) -> Result<(), String> {
        self.with(|store| store.record_loose(partial.clone()))
    }

    fn forget(&self, partial: &Partial) {
        // Left recorded if this fails: the next launch finds the file gone and forgets it.
        let _ = self.with(|store| store.forget_loose(partial));
    }
}

pub const IN_USE: &str = "Another Convertit window is converting files. Close it to convert here.";

pub struct JobHistory {
    /// `None` when the app's data folder could not be found.
    dir: Option<PathBuf>,
    store: Mutex<Option<JobStore>>,
    /// Why an earlier history was set aside, until the history is next cleared.
    notice: Mutex<Option<String>>,
}

/// One job as the page shows it: file names, never paths.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobView {
    pub id: String,
    pub name: String,
    /// An audio preset's name, an image preset's format and quality, or `"merge"`.
    pub preset: JobPreset,
    /// How many files a merge joined after `name`; 0 for a conversion.
    pub also: usize,
    pub state: JobState,
    pub updated_ms: u64,
    pub message: Option<String>,
    /// The converted file's name, for a job that succeeded.
    pub output: Option<String>,
    /// Failed, cancelled and interrupted jobs whose unfinished output is gone.
    pub can_retry: bool,
}

impl JobView {
    fn of(job: &JobRecord) -> Self {
        Self {
            id: job.id.clone(),
            name: file_name(&job.source.path),
            preset: job.preset,
            also: job.also.len(),
            state: job.state,
            updated_ms: job.updated_ms,
            message: job.message.clone(),
            output: job.output.as_deref().map(file_name),
            can_retry: job.state.can_become(JobState::Queued) && job.partial.is_none(),
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryView {
    pub notice: Option<String>,
    /// Most recently changed first.
    pub jobs: Vec<JobView>,
}

impl JobHistory {
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self {
            dir,
            store: Mutex::new(None),
            notice: Mutex::new(None),
        }
    }

    /// The history as the page shows it.
    pub fn view(&self) -> Result<HistoryView, String> {
        let mut jobs: Vec<JobView> =
            self.with(|store| Ok(store.jobs().iter().rev().map(JobView::of).collect()))?;
        // Stable, so jobs changed in the same millisecond stay newest first.
        jobs.sort_by_key(|job| std::cmp::Reverse(job.updated_ms));
        let notice = self.notice.lock().ok().and_then(|notice| notice.clone());
        Ok(HistoryView { notice, jobs })
    }

    /// Removes finished jobs from the history; files are not touched. Returns how many.
    pub fn clear(&self) -> Result<usize, String> {
        let cleared = self.with(JobStore::clear_finished)?;
        if let Ok(mut notice) = self.notice.lock() {
            *notice = None;
        }
        Ok(cleared)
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
        if let (Some(notice), Ok(mut kept)) = (opened.notice, self.notice.lock()) {
            *kept = Some(notice);
        }
        for (id, partial) in opened.partials {
            let identity = (partial.volume, partial.file);
            if output_file::remove_unsettled(&partial.path, identity).unwrap_or(false) {
                // A failed write keeps the record, so the next launch tries again.
                let _ = store.forget_partial(&id);
            }
        }
        for partial in opened.loose {
            let identity = (partial.volume, partial.file);
            if output_file::remove_unsettled(&partial.path, identity).unwrap_or(false) {
                let _ = store.forget_loose(&partial);
            }
        }
        Ok(store)
    }
}

/// The state and details a job's ending records. Its reserved output is forgotten only
/// when the job removed or published it.
pub fn ending(end: &JobEnd) -> (JobState, Details) {
    match end {
        JobEnd::Finished { output, .. } => (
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
        // Recorded as done, with no output and the reason it made none.
        JobEnd::Skipped { message, cleaned } => (
            JobState::Succeeded,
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
    fn opening_removes_what_a_crash_left_of_outputs_reserved_outside_a_job() {
        let dir = Dir::new();
        let history = dir.history();
        // Recorded and kept, then the process ends: its handles close, no cleanup runs.
        let left = |text: &str| {
            let mut reserved = ReservedOutput::create(&dir.0).unwrap();
            let temp = reserved.temp_path().to_path_buf();
            let partial = Partial::reserved(&reserved);
            history
                .with(|store| store.record_loose(partial.clone()))
                .unwrap();
            reserved.keep().unwrap();
            fs::write(&temp, text).unwrap();
            reserved.abandon();
            (temp, partial)
        };
        let (temp, _) = left("half a copy");
        let (taken, _) = left("half another");
        // Someone else's file took the second reservation's name.
        fs::remove_file(&taken).unwrap();
        fs::write(&taken, "not Convertit's").unwrap();
        drop(history);

        let history = dir.history();
        history.with(|_| Ok(())).unwrap();
        assert!(!temp.exists());
        assert_eq!(fs::read_to_string(&taken).unwrap(), "not Convertit's");
        drop(history);
        // Both records are gone: neither is handed back again.
        let (_, opened) = crate::job_store::JobStore::open(&dir.0.join("jobs")).unwrap();
        assert!(opened.loose.is_empty());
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

    const CRASH_HELPER: &str = "CONVERTIT_CRASH_HELPER";

    /// The verified development engine, when `CONVERTIT_ENGINE_DIR` is set.
    fn engine() -> Option<crate::engine_locator::Engine> {
        use crate::engine_locator;
        let Some(dir) = std::env::var_os(engine_locator::ENGINE_DIR_VAR) else {
            eprintln!("skipped: CONVERTIT_ENGINE_DIR is not set");
            return None;
        };
        let candidates = engine_locator::candidate_dirs(|| None, Some(dir)).unwrap();
        let (version, pins) = engine_locator::pins().unwrap();
        Some(engine_locator::locate_in(&candidates, &version, &pins).unwrap())
    }

    /// Runs inside the process `a_conversion_killed_midway_is_recovered_at_the_next_launch`
    /// starts and kills: it records and converts `long.mp4` exactly as the app does, and
    /// says when FFmpeg is writing. Does nothing in an ordinary test run.
    #[test]
    fn crash_helper() {
        use crate::convert_job::{self, JobUpdate};
        use std::io::Write;
        use std::sync::atomic::AtomicBool;
        let Some(dir) = std::env::var_os(CRASH_HELPER).map(PathBuf::from) else {
            return;
        };
        let engine = engine().unwrap();
        let history = JobHistory::new(Some(dir.join("jobs")));
        let source = dir.join("long.mp4");
        let id = history
            .with(|store| {
                let id = store.queue(Fingerprint::of(&source).unwrap(), Preset::Mp3, None)?;
                store.transition(&id, JobState::Running, Details::default())?;
                Ok(id)
            })
            .unwrap();
        let mut announced = false;
        convert_job::run_job(
            &engine,
            &source,
            Preset::Mp3,
            None,
            &AtomicBool::new(false),
            &mut |reserved| {
                history.with(|store| store.record_partial(&id, Partial::reserved(reserved)))
            },
            &mut |update| {
                if !announced && matches!(update, JobUpdate::Progress(_)) {
                    announced = true;
                    let mut out = std::io::stdout().lock();
                    let _ = writeln!(out, "CONVERTING");
                    let _ = out.flush();
                }
            },
        );
    }

    /// #18: killing the app during a real conversion leaves an interrupted record and, after
    /// the next launch, no partial output; the source is unchanged.
    #[test]
    fn a_conversion_killed_midway_is_recovered_at_the_next_launch() {
        use std::io::{BufRead, BufReader};
        use std::time::{Duration, Instant};
        let Some(engine) = engine() else {
            return;
        };
        let dir = Dir::new();
        let source = dir.0.join("long.mp4");
        // An hour of low-rate tone: quick to make, and far longer than the test waits.
        let made = std::process::Command::new(engine.ffmpeg())
            .args([
                "-hide_banner",
                "-v",
                "error",
                "-nostdin",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg("sine=frequency=440:sample_rate=8000:duration=3600")
            .args(["-ac", "1", "-c:a", "aac", "-f", "mp4"])
            .arg(&source)
            .status()
            .unwrap();
        assert!(made.success());
        let before = fs::read(&source).unwrap();

        /// Kills the helper on every way out of the test, so no process outlives it.
        struct Helper(std::process::Child);
        impl Drop for Helper {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut helper = Helper(
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "job_history::tests::crash_helper",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(CRASH_HELPER, &dir.0)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
        let stdout = helper.0.stdout.take().unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                // libtest may print the test's name on the same line first.
                if line.contains("CONVERTING") {
                    let _ = sender.send(());
                }
            }
        });
        receiver
            .recv_timeout(Duration::from_secs(120))
            .expect("the helper never started converting");
        let parts = || -> Vec<PathBuf> {
            fs::read_dir(&dir.0)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "part"))
                .collect()
        };
        let [part] = parts().try_into().expect("one unfinished output");
        // As a crash would: TerminateProcess, so nothing in the helper cleans up.
        helper.0.kill().unwrap();
        helper.0.wait().unwrap();

        // FFmpeg ends with the app (see engine_process), though Windows may need a moment
        // after the app is gone. A real next launch comes later than that: wait until no
        // process holds the file any more, without changing it.
        let killed = Instant::now();
        loop {
            use std::os::windows::fs::OpenOptionsExt;
            let alone = fs::OpenOptions::new().read(true).share_mode(0).open(&part);
            if alone.is_ok() {
                break;
            }
            assert!(
                killed.elapsed() < Duration::from_secs(10),
                "something still holds the unfinished output"
            );
            std::thread::sleep(Duration::from_millis(100));
        }

        // The next launch, once.
        let history = dir.history();
        let job = history.with(|store| Ok(store.jobs()[0].clone())).unwrap();
        assert_eq!(job.state, JobState::Interrupted);
        assert_eq!(job.partial, None);
        assert_eq!(parts(), Vec::<PathBuf>::new());
        assert_eq!(fs::read(&source).unwrap(), before);
        assert!(!dir.0.join("long.mp3").exists());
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
    fn the_page_sees_names_newest_first_and_what_can_be_retried() {
        let dir = Dir::new();
        // A history that cannot be read is set aside, and the page is told until cleared.
        fs::create_dir_all(dir.0.join("jobs")).unwrap();
        fs::write(dir.0.join("jobs").join("jobs.json"), "not json").unwrap();
        let history = dir.history();
        let source = dir.0.join("song ü.mp4");
        fs::write(&source, "source").unwrap();
        let (done, failed, pending) = history
            .with(|store| {
                let mut run = |preset, end: JobState, details: Details| {
                    let id = store.queue(Fingerprint::of(&source).unwrap(), preset, None)?;
                    store.transition(&id, JobState::Running, Details::default())?;
                    if end == JobState::Failed && !details.partial_gone {
                        let partial = Partial {
                            path: dir.0.join(".convertit-1-1.part"),
                            volume: 1,
                            file: [1; 16],
                        };
                        store.record_partial(&id, partial)?;
                    }
                    store.transition(&id, end, details)?;
                    Ok::<_, JobError>(id)
                };
                let done = run(
                    Preset::Mp3,
                    JobState::Succeeded,
                    Details {
                        output: Some(dir.0.join("song ü.mp3")),
                        ..Details::default()
                    },
                )?;
                let failed = run(
                    Preset::M4aCopy,
                    JobState::Failed,
                    Details {
                        message: Some("FFmpeg failed.".into()),
                        partial_gone: true,
                        ..Details::default()
                    },
                )?;
                // Its unfinished output is still recorded, so it cannot be retried yet.
                let pending = run(Preset::Mp3, JobState::Failed, Details::default())?;
                Ok((done, failed, pending))
            })
            .unwrap();

        let view = history.view().unwrap();
        assert!(view.notice.as_deref().unwrap().contains("set aside"));
        let ids: Vec<&str> = view.jobs.iter().map(|job| job.id.as_str()).collect();
        assert_eq!(ids, [&pending, &failed, &done]);
        let [pending, failed, done] = &view.jobs[..] else {
            panic!("three jobs");
        };
        assert_eq!(done.name, "song ü.mp4");
        assert_eq!(done.also, 0);
        assert_eq!(done.output.as_deref(), Some("song ü.mp3"));
        assert!(!done.can_retry);
        assert!(failed.can_retry);
        assert_eq!(failed.message.as_deref(), Some("FFmpeg failed."));
        assert!(!pending.can_retry);
        // The page gets names, never paths.
        let json = serde_json::to_string(&view).unwrap();
        assert!(!json.contains("convertit-history"), "{json}");
        assert!(json.contains(r#""canRetry":true"#), "{json}");
        assert!(json.contains(r#""state":"failed""#), "{json}");

        // Clearing keeps the job whose output is not yet removed, and ends the notice.
        assert_eq!(history.clear().unwrap(), 2);
        let view = history.view().unwrap();
        assert_eq!(view.notice, None);
        assert_eq!(view.jobs.len(), 1);
        assert!(source.exists());
    }

    #[test]
    fn endings_forget_the_reservation_only_once_it_is_gone() {
        let output = PathBuf::from(r"C:\music\a.mp3");
        let (state, details) = ending(&JobEnd::Finished {
            output: output.clone(),
            larger: false,
            note: None,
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
