//! Runs one local audio conversion from start to finish (#15, #16, #17).
//!
//! A job probes the source, picks and checks the audio track, reserves a temporary output
//! in the source's folder, runs FFmpeg with progress and cancellation, validates the result
//! with FFprobe and only then publishes it under a free name. Any failure or cancellation
//! removes the temporary output. The source is only ever read.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;

use crate::engine_locator::Engine;
use crate::engine_process::{self, Limits, RunError, Watch};
use crate::media_convert::{self, Preset, Progress, ProgressParser};
use crate::media_inspect;
use crate::output_file::ReservedOutput;
use crate::output_path::OutputPlanner;

/// Conversions of very long recordings can take a while; anything longer is stuck.
const CONVERT_LIMITS: Limits = Limits {
    timeout: Duration::from_secs(6 * 60 * 60),
    // `-progress` writes about 300 bytes twice a second: some 2 MB an hour.
    max_stdout: 32 * 1024 * 1024,
    max_stderr: 256 * 1024,
};

/// What the page hears about a running job, in order.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum JobUpdate {
    /// FFmpeg is about to start on `track`.
    Started {
        track: u32,
    },
    Progress(Progress),
    /// FFmpeg finished; FFprobe is checking the output.
    Validating,
}

/// How a job ended.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum JobEnd {
    /// The checked output, under its final name.
    Finished {
        output: PathBuf,
    },
    /// `cleaned` is false if the temporary output could not be removed.
    Cancelled {
        cleaned: bool,
    },
    Failed {
        message: String,
        cleaned: bool,
    },
}

/// The one conversion that may run at a time, and its cancel flag.
#[derive(Debug, Default)]
pub struct ActiveJob(Mutex<Option<Arc<AtomicBool>>>);

/// Marks a job as running until dropped.
#[derive(Debug)]
pub struct JobSlot<'a> {
    job: &'a ActiveJob,
    pub cancel: Arc<AtomicBool>,
}

impl ActiveJob {
    /// Claims the slot, or fails if a conversion is already running.
    pub fn begin(&self) -> Result<JobSlot<'_>, &'static str> {
        let mut active = self
            .0
            .lock()
            .map_err(|_| "The conversion state is unavailable.")?;
        if active.is_some() {
            return Err("A conversion is already running.");
        }
        let cancel = Arc::new(AtomicBool::new(false));
        *active = Some(Arc::clone(&cancel));
        Ok(JobSlot { job: self, cancel })
    }

    /// Asks the running conversion to stop. Returns `false` when none is running, so
    /// cancelling after completion does nothing.
    pub fn cancel(&self) -> bool {
        match self.0.lock() {
            Ok(active) => active.as_ref().is_some_and(|cancel| {
                cancel.store(true, Ordering::SeqCst);
                true
            }),
            Err(_) => false,
        }
    }
}

impl Drop for JobSlot<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.job.0.lock() {
            *active = None;
        }
    }
}

/// Feeds FFmpeg's progress output to the parser and reports cancellation.
struct JobWatch<'a> {
    parser: ProgressParser,
    cancel: &'a AtomicBool,
    report: &'a mut dyn FnMut(JobUpdate),
}

impl Watch for JobWatch<'_> {
    fn stdout(&mut self, new: &[u8]) {
        for progress in self.parser.feed(new) {
            (self.report)(JobUpdate::Progress(progress));
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
}

/// Converts `source` with `preset`. `track` is the audio stream index to use; `None` takes
/// the only audio track and fails if there are several. Setting `cancel` stops the job at
/// the next step, including while FFmpeg runs.
pub fn run_job(
    engine: &Engine,
    source: &Path,
    preset: Preset,
    track: Option<u32>,
    cancel: &AtomicBool,
    report: &mut dyn FnMut(JobUpdate),
) -> JobEnd {
    let failed = |message: String| JobEnd::Failed {
        message,
        cleaned: true,
    };
    // Everything up to here checks the plan; nothing has been written yet.
    let info = match media_inspect::inspect_file(engine, source) {
        Ok(info) => info,
        Err(message) => return failed(message),
    };
    let chosen = match media_convert::choose_track(&info, track) {
        Ok(stream) => stream,
        Err(error) => return failed(error.to_string()),
    };
    if let Err(error) = media_convert::check_compatible(preset, chosen) {
        return failed(error.to_string());
    }
    let expected = media_convert::expected_duration(&info, chosen);
    if cancel.load(Ordering::SeqCst) {
        return JobEnd::Cancelled { cleaned: true };
    }
    let Some(dir) = source.parent() else {
        return failed("The source file has no folder.".into());
    };
    let reserved = match ReservedOutput::create(dir) {
        Ok(reserved) => reserved,
        Err(error) => {
            return failed(format!(
                "The output could not be created next to the source: {error}"
            ));
        }
    };
    let args = match media_convert::ffmpeg_args(preset, source, chosen.index, reserved.temp_path())
    {
        Ok(args) => args,
        Err(error) => return discard(reserved, Err(error.to_string())),
    };

    report(JobUpdate::Started {
        track: chosen.index,
    });
    let mut watch = JobWatch {
        parser: ProgressParser::new(expected),
        cancel,
        report,
    };
    let run =
        engine_process::run_engine_watched(&engine.ffmpeg(), &args, &CONVERT_LIMITS, &mut watch);
    let report = watch.report;
    match run {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            return discard(reserved, Err(engine_failure(&output.stderr)));
        }
        Err(RunError::Cancelled) => return discard(reserved, Ok(())),
        Err(error) => return discard(reserved, Err(error.to_string())),
    }

    report(JobUpdate::Validating);
    let checked = media_inspect::inspect_file(engine, reserved.temp_path()).and_then(|output| {
        media_convert::validate_output(preset, chosen, expected, &output)
            .map_err(|error| error.to_string())
    });
    if let Err(message) = checked {
        return discard(reserved, Err(message));
    }
    if cancel.load(Ordering::SeqCst) {
        return discard(reserved, Ok(()));
    }

    let temp = reserved.temp_path().to_path_buf();
    let mut planner = OutputPlanner::new(dir, existing_names(dir));
    let candidates = std::iter::from_fn(|| planner.plan(source, preset.extension()).ok());
    match reserved.publish_first_free(candidates) {
        Ok(output) => JobEnd::Finished { output },
        // The reserved file removes itself when publication fails; report whether it did.
        Err(error) => JobEnd::Failed {
            message: format!("The output could not be saved: {error}"),
            cleaned: !temp.exists(),
        },
    }
}

/// Removes the temporary output and ends the job as cancelled (`Ok`) or failed (`Err`).
fn discard(reserved: ReservedOutput, end: Result<(), String>) -> JobEnd {
    let cleaned = reserved.discard().is_ok();
    match end {
        Ok(()) => JobEnd::Cancelled { cleaned },
        Err(message) => JobEnd::Failed { message, cleaned },
    }
}

/// The names already in `dir`, so planned names skip them. An unreadable folder gives an
/// empty list; publication still refuses to overwrite anything.
fn existing_names(dir: &Path) -> Vec<OsString> {
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name())
                .collect()
        })
        .unwrap_or_default()
}

/// FFmpeg's last error line, which names the cause, or a general message.
fn engine_failure(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let last = text
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .map(|line| line.chars().take(300).collect::<String>());
    match last {
        Some(line) => format!("The conversion failed: {line}"),
        None => "The conversion failed.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine_locator;
    use sha2::{Digest, Sha256};
    use std::ffi::OsString;
    use std::process::Command;

    #[test]
    fn one_job_runs_at_a_time_and_cancel_reaches_it() {
        let job = ActiveJob::default();
        assert!(!job.cancel(), "nothing to cancel");
        let slot = job.begin().unwrap();
        assert!(job.begin().is_err());
        assert!(job.cancel());
        assert!(slot.cancel.load(Ordering::SeqCst));
        drop(slot);
        assert!(!job.cancel(), "cancelling after completion does nothing");
        assert!(!job.begin().unwrap().cancel.load(Ordering::SeqCst));
    }

    #[test]
    fn engine_failures_keep_the_last_error_line() {
        assert_eq!(
            engine_failure(b"warning\n  Permission denied  \n\n"),
            "The conversion failed: Permission denied"
        );
        assert_eq!(engine_failure(b""), "The conversion failed.");
        let long = "x".repeat(1000);
        assert_eq!(engine_failure(long.as_bytes()).chars().count(), 23 + 300);
    }

    #[test]
    fn updates_and_ends_use_the_page_shapes() {
        let update = serde_json::to_value(JobUpdate::Started { track: 2 }).unwrap();
        assert_eq!(update, serde_json::json!({"kind": "started", "track": 2}));
        let end = serde_json::to_value(JobEnd::Failed {
            message: "x".into(),
            cleaned: false,
        })
        .unwrap();
        assert_eq!(
            end,
            serde_json::json!({"kind": "failed", "message": "x", "cleaned": false})
        );
    }

    /// A fresh folder in the system temp folder, removed afterwards.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "convertit-job-{name}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&dir).unwrap();
            // Reservation wants the canonical drive path, not an 8.3 alias.
            let dir = fs::canonicalize(&dir).unwrap();
            let plain = dir
                .to_str()
                .and_then(|s| s.strip_prefix(r"\\?\"))
                .map(PathBuf::from)
                .unwrap_or(dir);
            Self(plain)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sha256(path: &Path) -> Vec<u8> {
        Sha256::digest(fs::read(path).unwrap()).to_vec()
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = existing_names(dir)
            .into_iter()
            .map(|name| name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// The verified development engine and the MP4 corpus, when both are configured.
    fn setup() -> Option<(Engine, PathBuf)> {
        let (Some(dir), Some(corpus)) = (
            std::env::var_os(engine_locator::ENGINE_DIR_VAR),
            std::env::var_os("CONVERTIT_MP4_CORPUS"),
        ) else {
            eprintln!("skipped: CONVERTIT_ENGINE_DIR and CONVERTIT_MP4_CORPUS are not set");
            return None;
        };
        let candidates = engine_locator::candidate_dirs(|| None, Some(dir)).unwrap();
        let (version, pins) = engine_locator::pins().unwrap();
        let engine = engine_locator::locate_in(&candidates, &version, &pins).unwrap();
        Some((engine, PathBuf::from(corpus)))
    }

    fn convert(
        engine: &Engine,
        source: &Path,
        preset: Preset,
        track: Option<u32>,
        cancel: &AtomicBool,
    ) -> (JobEnd, Vec<JobUpdate>) {
        let mut updates = Vec::new();
        let end = run_job(engine, source, preset, track, cancel, &mut |update| {
            updates.push(update)
        });
        (end, updates)
    }

    #[test]
    fn converts_the_corpus_and_keeps_sources() {
        let Some((engine, corpus)) = setup() else {
            return;
        };
        let tmp = TempDir::new("convert");
        for name in ["one_aac.mp4", "two aac tracks ü 音.mp4", "video_only.mp4"] {
            fs::copy(corpus.join(name), tmp.0.join(name)).unwrap();
        }
        let one = tmp.0.join("one_aac.mp4");
        let two = tmp.0.join("two aac tracks ü 音.mp4");
        let before = (sha256(&one), sha256(&two));
        let idle = AtomicBool::new(false);

        let (end, updates) = convert(&engine, &one, Preset::Mp3, None, &idle);
        assert_eq!(
            end,
            JobEnd::Finished {
                output: tmp.0.join("one_aac.mp3")
            }
        );
        assert!(matches!(updates.first(), Some(JobUpdate::Started { .. })));
        assert!(updates.contains(&JobUpdate::Validating));
        assert!(
            updates
                .iter()
                .any(|u| matches!(u, JobUpdate::Progress(p) if p.done))
        );

        // A second run never overwrites the first output.
        let (end, _) = convert(&engine, &one, Preset::Mp3, None, &idle);
        assert_eq!(
            end,
            JobEnd::Finished {
                output: tmp.0.join("one_aac (1).mp3")
            }
        );

        // Two tracks: one must be named; the chosen one is copied without re-encoding.
        let (end, _) = convert(&engine, &two, Preset::M4aCopy, None, &idle);
        assert!(
            matches!(end, JobEnd::Failed { cleaned: true, .. }),
            "{end:?}"
        );
        let tracks = media_inspect::inspect_file(&engine, &two).unwrap();
        let second = tracks.audio_streams().nth(1).unwrap().index;
        let (end, updates) = convert(&engine, &two, Preset::M4aCopy, Some(second), &idle);
        assert!(matches!(end, JobEnd::Finished { .. }), "{end:?}");
        assert_eq!(updates[0], JobUpdate::Started { track: second });

        // No audio: rejected before FFmpeg starts.
        let (end, updates) = convert(
            &engine,
            &tmp.0.join("video_only.mp4"),
            Preset::Mp3,
            None,
            &idle,
        );
        assert!(matches!(end, JobEnd::Failed { .. }), "{end:?}");
        assert!(updates.is_empty());

        assert_eq!((sha256(&one), sha256(&two)), before);
        assert_eq!(
            names(&tmp.0),
            [
                "one_aac (1).mp3",
                "one_aac.mp3",
                "one_aac.mp4",
                "two aac tracks ü 音.m4a",
                "two aac tracks ü 音.mp4",
                "video_only.mp4",
            ]
        );
    }

    #[test]
    fn cancelling_stops_ffmpeg_and_removes_the_partial_output() {
        let Some((engine, _)) = setup() else { return };
        let tmp = TempDir::new("cancel");
        let source = tmp.0.join("long.mp4");
        // Ten minutes of stereo audio: encoding takes long enough to cancel mid-run.
        let args: Vec<OsString> = [
            "-hide_banner",
            "-v",
            "error",
            "-nostdin",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=600",
            "-ac",
            "2",
            "-c:a",
            "aac",
            "-b:a",
            "64k",
            "-f",
            "mp4",
        ]
        .into_iter()
        .map(OsString::from)
        .chain([source.clone().into_os_string()])
        .collect();
        assert!(
            Command::new(engine.ffmpeg())
                .args(&args)
                .status()
                .unwrap()
                .success()
        );
        let before = sha256(&source);

        // Already cancelled: nothing is reserved or started.
        let (end, updates) = convert(&engine, &source, Preset::Mp3, None, &AtomicBool::new(true));
        assert_eq!(end, JobEnd::Cancelled { cleaned: true });
        assert!(updates.is_empty());

        let cancel = AtomicBool::new(false);
        let mut updates = Vec::new();
        let started = std::time::Instant::now();
        let end = run_job(
            &engine,
            &source,
            Preset::Mp3,
            None,
            &cancel,
            &mut |update| {
                if matches!(update, JobUpdate::Progress(_)) {
                    cancel.store(true, Ordering::SeqCst);
                }
                updates.push(update);
            },
        );
        assert_eq!(end, JobEnd::Cancelled { cleaned: true });
        assert!(!updates.contains(&JobUpdate::Validating));
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(names(&tmp.0), ["long.mp4"]);
        assert_eq!(sha256(&source), before);
    }
}
