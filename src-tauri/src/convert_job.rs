//! Runs one local audio conversion, or one merge of media files, from start to finish
//! (#15, #16, #17, #30).
//!
//! A job probes the source, picks and checks the audio track, reserves a temporary output
//! in the source's folder, runs FFmpeg with progress and cancellation, validates the result
//! with FFprobe and only then publishes it under a free name. Any failure or cancellation
//! removes the temporary output. The source is only ever read. A merge does the same for
//! several sources, whose streams it copies one after another into a file next to the
//! first.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;

use crate::engine_locator::Engine;
use crate::engine_process::{self, Limits, Watch};
use crate::free_space;
use crate::media_convert::{self, Preset, Progress, ProgressParser};
use crate::media_inspect;
use crate::media_join;
use crate::media_probe::MediaInfo;
use crate::media_split::{self, CutMode, Part};
use crate::output_file::{PublishError, ReservedOutput};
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
    /// FFmpeg is about to merge the files.
    Merging,
    /// FFmpeg is about to cut the part.
    Cutting,
    /// qpdf is about to rewrite a PDF to make it smaller.
    Optimizing,
    /// A fast cut was checked. It starts at `start_ms`, the keyframe at or before the
    /// requested start, and ends at `end_ms`, which video with B-frames can put a few frames
    /// after the requested end.
    CutAt {
        start_ms: u64,
        end_ms: u64,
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
    /// The checked output, under its final name. `larger` says it takes more space than
    /// the source, which can happen when a source is already small.
    /// `note` tells something the user would not expect, such as "Keep original"
    /// converting a track no file could hold as it is.
    Finished {
        output: PathBuf,
        larger: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// `cleaned` is false if the temporary output could not be removed.
    Cancelled {
        cleaned: bool,
    },
    Failed {
        message: String,
        cleaned: bool,
    },
    /// The file was left as it is, for the reason `message` gives, such as a PDF that
    /// optimizing would not make smaller. Nothing was made. `cleaned` is false if a
    /// temporary output could not be removed.
    Skipped {
        message: String,
        cleaned: bool,
    },
}

/// Shared state of the one conversion, or batch of conversions, that may run at a time.
#[derive(Debug, Default)]
struct SlotState {
    /// The running job's cancel flags, one for each of its items; `None` when no job runs.
    cancel: Option<Vec<Arc<AtomicBool>>>,
    /// The ID of the latest job; a cancel names the job it is meant for.
    job: u64,
    /// The window asked to close during the job: close it once the job has cleaned up.
    close_after: bool,
}

/// The one conversion or batch that may run at a time, its cancel flags, and whether the
/// window waits to close. One lock covers all three, so a close request and a job ending cannot
/// interleave.
#[derive(Debug, Default)]
pub struct ActiveJob(Arc<Mutex<SlotState>>);

/// Marks a job as running until released. It owns its link to [`ActiveJob`], so it can be
/// claimed on the command thread and moved into the worker.
#[derive(Debug)]
pub struct JobSlot {
    state: Arc<Mutex<SlotState>>,
    /// One flag for each item, in order. Cancelling the job sets them all.
    pub cancel: Vec<Arc<AtomicBool>>,
    /// This job's ID, for [`ActiveJob::cancel`].
    pub id: u64,
    released: bool,
}

impl ActiveJob {
    /// Claims the slot for a job of `items` conversions, or fails if one is already running.
    pub fn begin(&self, items: usize) -> Result<JobSlot, &'static str> {
        if items == 0 {
            return Err("Choose at least one file to convert.");
        }
        let mut state = self
            .0
            .lock()
            .map_err(|_| "The conversion state is unavailable.")?;
        if state.cancel.is_some() {
            return Err("A conversion is already running.");
        }
        let cancel: Vec<_> = (0..items)
            .map(|_| Arc::new(AtomicBool::new(false)))
            .collect();
        state.cancel = Some(cancel.clone());
        state.close_after = false;
        state.job = state.job.wrapping_add(1);
        Ok(JobSlot {
            state: Arc::clone(&self.0),
            cancel,
            id: state.job,
            released: false,
        })
    }

    /// Asks job `id` to stop. Returns `false` when it is no longer running, so a cancel
    /// that arrives after its job ended never stops the next one.
    pub fn cancel(&self, id: u64) -> bool {
        self.stop(Some(id), false)
    }

    /// Asks item `item` of job `id` to stop, leaving the job's other items running. Returns
    /// `false` when the job is no longer running or has no such item.
    pub fn cancel_item(&self, id: u64, item: usize) -> bool {
        let Ok(state) = self.0.lock() else {
            return false;
        };
        match &state.cancel {
            Some(flags) if state.job == id => flags.get(item).is_some_and(|flag| {
                flag.store(true, Ordering::SeqCst);
                true
            }),
            _ => false,
        }
    }

    /// Asks the running job, whichever it is, to stop and the window to close once the
    /// job has cleaned up. Returns `false` when no job runs, so the window can close now.
    pub fn cancel_for_close(&self) -> bool {
        self.stop(None, true)
    }

    fn stop(&self, id: Option<u64>, close: bool) -> bool {
        let Ok(mut state) = self.0.lock() else {
            return false;
        };
        if id.is_some_and(|id| id != state.job) {
            return false;
        }
        let Some(cancel) = state.cancel.as_ref() else {
            return false;
        };
        for flag in cancel {
            flag.store(true, Ordering::SeqCst);
        }
        state.close_after |= close;
        true
    }
}

impl JobSlot {
    /// Ends the job. Returns whether the window asked to close while it ran.
    pub fn release(mut self) -> bool {
        self.release_once()
    }

    fn release_once(&mut self) -> bool {
        if std::mem::replace(&mut self.released, true) {
            return false;
        }
        match self.state.lock() {
            Ok(mut state) => {
                state.cancel = None;
                std::mem::take(&mut state.close_after)
            }
            // A poisoned lock means a panic elsewhere; closing is the safe answer.
            Err(_) => true,
        }
    }
}

impl Drop for JobSlot {
    fn drop(&mut self) {
        self.release_once();
    }
}

/// Stops an engine run when the job is cancelled.
pub(crate) struct CancelWatch<'a>(pub(crate) &'a AtomicBool);

impl Watch for CancelWatch<'_> {
    fn cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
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
/// the next step, including while FFprobe or FFmpeg runs; a job cancelled before it ends
/// always ends as cancelled.
///
/// `reserved` hears about the temporary output while it would still delete itself if the
/// process ended, so the caller can record it before it can outlast a crash. If it fails,
/// the output is removed and the job fails with its message.
pub fn run_job(
    engine: &Engine,
    source: &Path,
    preset: Preset,
    track: Option<u32>,
    cancel: &AtomicBool,
    reserved: &mut dyn FnMut(&ReservedOutput) -> Result<(), String>,
    report: &mut dyn FnMut(JobUpdate),
) -> JobEnd {
    let cancelled = || cancel.load(Ordering::SeqCst);
    // Until the output is reserved nothing has been written, so there is nothing to clean.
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
    if cancelled() {
        return JobEnd::Cancelled { cleaned: true };
    }
    // Measured now, so a source moved or replaced later cannot change the comparison.
    let source_len = fs::metadata(source).map(|metadata| metadata.len()).ok();
    let info = match media_inspect::inspect_file_watched(engine, source, &mut CancelWatch(cancel)) {
        Ok(info) => info,
        Err(message) => return stop(message),
    };
    let chosen = match media_convert::choose_track(&info, track) {
        Ok(stream) => stream,
        Err(error) => return stop(error.to_string()),
    };
    let resolved = match media_convert::resolve(preset, chosen) {
        Ok(resolved) => resolved,
        Err(error) => return stop(error.to_string()),
    };
    let preset = resolved.preset;
    let Some(extension) = preset.extension() else {
        return stop(media_convert::PlanError::Unresolved.to_string());
    };
    let expected = media_convert::expected_duration(&info, chosen);
    if cancelled() {
        return JobEnd::Cancelled { cleaned: true };
    }
    let Some(dir) = source.parent() else {
        return stop("The source file has no folder.".into());
    };
    let needed = free_space::audio_estimate(
        preset,
        expected,
        chosen.channels,
        chosen.details.sample_rate,
        source_len,
    );
    if let Err(message) = free_space::check(dir, needed) {
        return stop(message);
    }
    let not_created = |error: PublishError| {
        format!("The output could not be created next to the source. {error}")
    };
    let mut reservation = match ReservedOutput::create(dir) {
        Ok(reservation) => reservation,
        Err(error) => return stop(not_created(error)),
    };
    if let Err(message) = reserved(&reservation) {
        return discard(reservation, cancel, message);
    }
    if let Err(error) = reservation.keep() {
        return discard(reservation, cancel, not_created(error));
    }
    let reserved = reservation;
    let args = match media_convert::ffmpeg_args(preset, source, chosen.index, reserved.temp_path())
    {
        Ok(args) => args,
        Err(error) => return discard(reserved, cancel, error.to_string()),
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
        Ok(output) => return discard(reserved, cancel, engine_failure(&output.stderr)),
        Err(error) => return discard(reserved, cancel, error.to_string()),
    }

    if cancelled() {
        return discard(reserved, cancel, String::new());
    }
    report(JobUpdate::Validating);
    let checked =
        media_inspect::inspect_file_watched(engine, reserved.temp_path(), &mut CancelWatch(cancel))
            .and_then(|output| {
                media_convert::validate_output(preset, chosen, expected, &output)
                    .map_err(|error| error.to_string())
            });
    if let Err(message) = checked {
        return discard(reserved, cancel, message);
    }
    if cancelled() {
        return discard(reserved, cancel, String::new());
    }

    let temp = reserved.temp_path().to_path_buf();
    // The checked result's size, before publication can be affected by anything else.
    let larger = matches!(
        (fs::metadata(&temp).map(|metadata| metadata.len()), source_len),
        (Ok(made), Some(original)) if made > original
    );
    let mut planner = OutputPlanner::new(dir, existing_names(dir));
    let candidates = std::iter::from_fn(|| planner.plan(source, extension).ok());
    let note = resolved
        .converted_from
        .map(|codec| converted_note(&codec, extension));
    match reserved.publish_first_free(candidates) {
        Ok(output) => JobEnd::Finished {
            output,
            larger,
            note,
        },
        // A failed publication removes the reserved file when it can prove the file is its
        // own; after these two errors it cannot, so the file stays.
        Err(error) => JobEnd::Failed {
            message: error.to_string(),
            cleaned: !matches!(
                error,
                PublishError::OwnershipLost | PublishError::DestinationChanged
            ) && fs::symlink_metadata(&temp)
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound),
        },
    }
}

/// The ending's note when "Keep original" converted a track with `codec` to `extension`.
fn converted_note(codec: &str, extension: &str) -> String {
    let name = match codec {
        "ac3" => "AC-3".to_string(),
        "eac3" => "E-AC-3".to_string(),
        "opus" => "Opus".to_string(),
        "vorbis" => "Vorbis".to_string(),
        other if other.starts_with("pcm_") => "This PCM".to_string(),
        other => other.to_uppercase(),
    };
    format!(
        "{name} audio cannot be kept as it is in a file Convertit writes, so it was converted to {}.",
        extension.to_uppercase()
    )
}

/// Merges `sources`, in order, into one file next to the first, named after it with
/// " joined", by copying their audio and video streams without re-encoding (#30).
///
/// Every source is probed first, and the merge is refused with a reason unless the files
/// can be joined (see [`media_join::check`]). The list of sources FFmpeg reads is written
/// to the system temp folder and removed when the job ends. The result must have the first
/// file's streams and the sources' total length before it is published; otherwise, and on
/// cancellation, it is removed. `reserved` and `report` work as in [`run_job`].
pub fn run_join(
    engine: &Engine,
    sources: &[PathBuf],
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
    let Some(first) = sources.first() else {
        return stop(media_join::JoinError::TooFew.to_string());
    };
    let extension = first
        .extension()
        .map(|extension| extension.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let Some(muxer) = media_join::muxer(&extension) else {
        let shown = if extension.is_empty() {
            "of no known type".to_string()
        } else {
            extension.to_uppercase()
        };
        return stop(media_join::JoinError::Container(shown).to_string());
    };
    // Counted before probing, so a long list is refused at once.
    if sources.len() < 2 || sources.len() > media_join::MAX_JOIN_FILES {
        let error = if sources.len() < 2 {
            media_join::JoinError::TooFew
        } else {
            media_join::JoinError::TooMany
        };
        return stop(error.to_string());
    }
    let names: Vec<String> = sources
        .iter()
        .map(|source| {
            source.file_name().map_or_else(
                || source.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            )
        })
        .collect();
    let mut infos: Vec<MediaInfo> = Vec::with_capacity(sources.len());
    for (source, name) in sources.iter().zip(&names) {
        if cancelled() {
            return JobEnd::Cancelled { cleaned: true };
        }
        match media_inspect::inspect_file_watched(engine, source, &mut CancelWatch(cancel)) {
            Ok(info) => infos.push(info),
            Err(message) => return stop(format!("{name}: {message}")),
        }
    }
    let files: Vec<(&str, &MediaInfo)> = names.iter().map(String::as_str).zip(&infos).collect();
    if let Err(error) = media_join::check(&files) {
        return stop(error.to_string());
    }
    let expected = media_join::expected_duration(&infos.iter().collect::<Vec<_>>());
    let Some(dir) = first.parent() else {
        return stop("The first file has no folder.".into());
    };
    // Joined without re-encoding, the result is about as large as the files together, when
    // the join keeps all of them. Checked before the list file is written, which may be on
    // the same drive.
    let needed = free_space::join_estimate(sources.iter().zip(&infos).map(|(source, info)| {
        let len = fs::metadata(source).map(|metadata| metadata.len()).ok();
        let whole = media_join::joined_streams(info).len() == info.streams.len();
        (len, whole)
    }));
    if let Err(message) = free_space::check(dir, needed) {
        return stop(message);
    }
    let paths: Vec<&Path> = sources.iter().map(PathBuf::as_path).collect();
    let list = match media_join::concat_list(&paths) {
        Ok(list) => list,
        Err(error) => return stop(error.to_string()),
    };
    let list = match ListFile::create(&list) {
        Ok(list) => list,
        Err(error) => {
            return stop(format!(
                "The list of files to merge could not be written. {}",
                crate::output_file::drive_full(error.kind())
                    .map_or_else(|| error.to_string(), str::to_string)
            ));
        }
    };
    if cancelled() {
        return JobEnd::Cancelled { cleaned: true };
    }
    let not_created = |error: PublishError| {
        format!("The merged file could not be created next to the first file. {error}")
    };
    let mut reservation = match ReservedOutput::create(dir) {
        Ok(reservation) => reservation,
        Err(error) => return stop(not_created(error)),
    };
    if let Err(message) = reserved(&reservation) {
        return discard(reservation, cancel, message);
    }
    if let Err(error) = reservation.keep() {
        return discard(reservation, cancel, not_created(error));
    }
    let reserved = reservation;
    let streams: Vec<u32> = media_join::joined_streams(&infos[0])
        .iter()
        .map(|stream| stream.index)
        .collect();
    let args = match media_join::ffmpeg_args(&list.0, reserved.temp_path(), muxer, &streams) {
        Ok(args) => args,
        Err(error) => return discard(reserved, cancel, error.to_string()),
    };

    report(JobUpdate::Merging);
    let mut watch = JobWatch {
        parser: ProgressParser::new(expected),
        cancel,
        report,
    };
    let run =
        engine_process::run_engine_watched(&engine.ffmpeg(), &args, &CONVERT_LIMITS, &mut watch);
    let report = watch.report;
    drop(list);
    match run {
        Ok(output) if output.status.success() => {}
        Ok(output) => return discard(reserved, cancel, engine_failure(&output.stderr)),
        Err(error) => return discard(reserved, cancel, error.to_string()),
    }

    if cancelled() {
        return discard(reserved, cancel, String::new());
    }
    report(JobUpdate::Validating);
    let checked =
        media_inspect::inspect_file_watched(engine, reserved.temp_path(), &mut CancelWatch(cancel))
            .and_then(|output| media_join::validate(&infos[0], infos.len(), expected, &output));
    if let Err(message) = checked {
        return discard(reserved, cancel, message);
    }
    if cancelled() {
        return discard(reserved, cancel, String::new());
    }

    publish_joined(reserved, first, &extension)
}

/// Publishes a merge's checked output next to `first` as "<first's stem> joined.<extension>",
/// or the first free name after it.
pub(crate) fn publish_joined(reserved: ReservedOutput, first: &Path, extension: &str) -> JobEnd {
    let Some(dir) = first.parent() else {
        return discard(
            reserved,
            &AtomicBool::new(false),
            "The first file has no folder.".into(),
        );
    };
    let stem = first.file_stem().unwrap_or_default().to_string_lossy();
    // Planned from a name in another folder, so the planner does not skip the name as the
    // source's own.
    let named = Path::new("merged").join(format!("{stem} joined.{extension}"));
    publish_planned(reserved, dir, &named, extension)
}

/// Publishes a checked output in `dir` under `named`'s file name, or the first free name the
/// output planner finds after it.
pub(crate) fn publish_planned(
    reserved: ReservedOutput,
    dir: &Path,
    named: &Path,
    extension: &str,
) -> JobEnd {
    let temp = reserved.temp_path().to_path_buf();
    let mut planner = OutputPlanner::new(dir, existing_names(dir));
    let candidates = std::iter::from_fn(|| planner.plan(named, extension).ok());
    match reserved.publish_first_free(candidates) {
        Ok(output) => JobEnd::Finished {
            output,
            larger: false,
            note: None,
        },
        Err(error) => JobEnd::Failed {
            message: error.to_string(),
            cleaned: !matches!(
                error,
                PublishError::OwnershipLost | PublishError::DestinationChanged
            ) && fs::symlink_metadata(&temp)
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound),
        },
    }
}

/// FFprobe reading one packet to find where a fast cut starts.
const SYNC_LIMITS: Limits = Limits {
    timeout: Duration::from_secs(60),
    max_stdout: 64 * 1024,
    max_stderr: 64 * 1024,
};

/// FFprobe reading the first packets and the last seconds of a fast cut, to find where it
/// ends: a few hundred packets, more for video with keyframes far apart.
const SPAN_LIMITS: Limits = Limits {
    timeout: Duration::from_secs(120),
    max_stdout: 4 * 1024 * 1024,
    max_stderr: 64 * 1024,
};

/// Cuts `part` out of `source` into a new file next to it, named after the part's range
/// (#31). A fast cut copies the audio and video; it starts at the keyframe at or before
/// the requested start, which is found with FFprobe first, and once the part is checked,
/// [`JobUpdate::CutAt`] reports where it really starts and ends. An accurate cut
/// re-encodes audio `track` (or the only one) with the mode's preset. The source is probed
/// and the part checked against its length before anything is written, and the result is
/// checked before it is published. `reserved` and `report` work as in [`run_job`].
// One argument per piece of the job, as in run_job.
#[allow(clippy::too_many_arguments)]
pub fn run_cut(
    engine: &Engine,
    source: &Path,
    part: Part,
    mode: CutMode,
    track: Option<u32>,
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
    let source_extension = source
        .extension()
        .map(|extension| extension.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let (extension, muxer) = match mode {
        CutMode::Fast => match media_join::muxer(&source_extension) {
            Some(muxer) => (source_extension.clone(), muxer),
            None => return stop(
                "Fast cuts keep the file's type, and Convertit writes only MP4, M4A and WAV files."
                    .into(),
            ),
        },
        CutMode::Accurate(preset) => match preset.extension() {
            Some(extension) if !preset.copies() => (extension.to_string(), ""),
            _ => return stop(media_split::SplitError::CopyNotAccurate.to_string()),
        },
    };
    let info = match media_inspect::inspect_file_watched(engine, source, &mut CancelWatch(cancel)) {
        Ok(info) => info,
        Err(message) => return stop(message),
    };
    let length = media_split::length_ms(&info);
    if let Err(error) = media_split::check_parts(&[part], length) {
        return stop(error.to_string());
    }
    // The part ends where asked, or where the file does.
    let end = part.end_ms.min(length.unwrap_or(part.end_ms)) as f64 / 1000.0;

    // What FFprobe prints, if it runs and succeeds.
    let probe = |args: Vec<OsString>, limits: &Limits| {
        let run = engine_process::run_engine_watched(
            &engine.ffprobe(),
            &args,
            limits,
            &mut CancelWatch(cancel),
        )
        .ok()?;
        run.status.success().then_some(run.stdout)
    };
    // A fast cut copies the streams from the keyframe at or before the start.
    let (streams, sync, audio) = match mode {
        CutMode::Fast => {
            let streams: Vec<u32> = media_join::joined_streams(&info)
                .iter()
                .map(|stream| stream.index)
                .collect();
            let sync = media_split::sync_stream(&info).and_then(|stream| {
                let file_start = media_split::start_time_args(source)
                    .ok()
                    .and_then(|args| probe(args, &SYNC_LIMITS))
                    .map_or(0.0, |stdout| media_split::parse_start_time(&stdout));
                let args =
                    media_split::sync_point_args(source, stream, part.start_ms, file_start).ok()?;
                media_split::parse_sync_point(&probe(args, &SYNC_LIMITS)?, file_start)
            });
            (streams, sync, None)
        }
        CutMode::Accurate(preset) => {
            let chosen = media_convert::choose_track(&info, track).and_then(|chosen| {
                media_convert::check_compatible(preset, chosen).map(|()| chosen)
            });
            match chosen {
                Ok(chosen) => (Vec::new(), None, Some(chosen.clone())),
                Err(error) => return stop(error.to_string()),
            }
        }
    };
    if cancelled() {
        return JobEnd::Cancelled { cleaned: true };
    }
    let start = match mode {
        CutMode::Fast => match media_split::actual_start_ms(part, sync) {
            Some(start) => start,
            None => {
                return stop(
                    "Convertit could not find where this part would start, so it was not cut. Try an accurate cut."
                        .into(),
                );
            }
        },
        CutMode::Accurate(_) => part.start_ms,
    };
    let expected = end - start as f64 / 1000.0;

    let Some(dir) = source.parent() else {
        return stop("The file has no folder.".into());
    };
    // A fast cut's size depends on how the bit rate varies along the file, which is not
    // known without reading it, so only accurate cuts are checked. Their audio is never
    // copied, so channels and sample rate are not needed.
    if let CutMode::Accurate(preset) = mode {
        let needed = free_space::audio_estimate(preset, Some(expected), None, None, None);
        if let Err(message) = free_space::check(dir, needed) {
            return stop(message);
        }
    }
    let not_created =
        |error: PublishError| format!("The part could not be created next to the file. {error}");
    let mut reservation = match ReservedOutput::create(dir) {
        Ok(reservation) => reservation,
        Err(error) => return stop(not_created(error)),
    };
    if let Err(message) = reserved(&reservation) {
        return discard(reservation, cancel, message);
    }
    if let Err(error) = reservation.keep() {
        return discard(reservation, cancel, not_created(error));
    }
    let reserved = reservation;
    let args = match (mode, &audio) {
        (CutMode::Accurate(preset), Some(track)) => {
            media_split::accurate_args(part, preset, source, track.index, reserved.temp_path())
        }
        _ => media_split::fast_args(part, source, &streams, muxer, reserved.temp_path()),
    };
    let args = match args {
        Ok(args) => args,
        Err(error) => return discard(reserved, cancel, error.to_string()),
    };

    report(JobUpdate::Cutting);
    let mut watch = JobWatch {
        parser: ProgressParser::new(Some(expected)),
        cancel,
        report,
    };
    let run =
        engine_process::run_engine_watched(&engine.ffmpeg(), &args, &CONVERT_LIMITS, &mut watch);
    let report = watch.report;
    match run {
        Ok(output) if output.status.success() => {}
        Ok(output) => return discard(reserved, cancel, engine_failure(&output.stderr)),
        Err(error) => return discard(reserved, cancel, error.to_string()),
    }

    if cancelled() {
        return discard(reserved, cancel, String::new());
    }
    report(JobUpdate::Validating);
    let checked =
        media_inspect::inspect_file_watched(engine, reserved.temp_path(), &mut CancelWatch(cancel));
    let checked = checked.and_then(|output| match &audio {
        Some(track) => {
            let CutMode::Accurate(preset) = mode else {
                unreachable!("only accurate cuts choose a track")
            };
            media_convert::validate_output(preset, track, Some(expected), &output)
                .map(|()| None)
                .map_err(|error| error.to_string())
        }
        None => media_split::validate_fast(&info, expected, &output).map(|()| {
            // Where the last frame shown ends, from the cut's own packets.
            let shown = media_split::sync_stream(&output)
                .and_then(|stream| {
                    let length = output.duration_seconds;
                    media_split::shown_span_args(reserved.temp_path(), stream, length).ok()
                })
                .and_then(|args| probe(args, &SPAN_LIMITS))
                .and_then(|stdout| media_split::parse_shown_span(&stdout));
            let end_ms = media_split::actual_end_ms(start, shown, &output).unwrap_or(part.end_ms);
            Some(JobUpdate::CutAt {
                start_ms: start,
                end_ms,
            })
        }),
    });
    let cut_at = match checked {
        Ok(cut_at) => cut_at,
        Err(message) => return discard(reserved, cancel, message),
    };
    if cancelled() {
        return discard(reserved, cancel, String::new());
    }
    if let Some(cut_at) = cut_at {
        report(cut_at);
    }

    let temp = reserved.temp_path().to_path_buf();
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    // Planned from a name in another folder, so the planner does not skip the name as the
    // source's own.
    let named = Path::new("parts").join(media_split::part_name(&stem, part, &extension));
    let mut planner = OutputPlanner::new(dir, existing_names(dir));
    let candidates = std::iter::from_fn(|| planner.plan(&named, &extension).ok());
    match reserved.publish_first_free(candidates) {
        Ok(output) => JobEnd::Finished {
            output,
            larger: false,
            note: None,
        },
        Err(error) => JobEnd::Failed {
            message: error.to_string(),
            cleaned: !matches!(
                error,
                PublishError::OwnershipLost | PublishError::DestinationChanged
            ) && fs::symlink_metadata(&temp)
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound),
        },
    }
}

/// The concat list FFmpeg reads, in the system temp folder; removed when dropped. Lists
/// that a Convertit closed or killed mid-merge left behind are removed when the next one
/// is created.
struct ListFile(PathBuf);

const LIST_PREFIX: &str = "convertit-merge-";
const LIST_SUFFIX: &str = ".ffconcat";

impl ListFile {
    fn create(contents: &str) -> io::Result<Self> {
        use std::io::Write;
        use std::sync::atomic::AtomicU64;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir();
        remove_stale_lists(&dir, process_running);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let path = dir.join(format!(
            "{LIST_PREFIX}{}-{nanos}-{}{LIST_SUFFIX}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let list = Self(path);
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        Ok(list)
    }
}

impl Drop for ListFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Removes the merge lists in `dir` whose Convertit process is no longer `running`, as
/// after a crash. Lists of running processes, this one included, links, folders and other
/// files are left alone.
fn remove_stale_lists(dir: &Path, running: impl Fn(u32) -> bool) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(owner) = entry.file_name().to_str().and_then(list_owner) else {
            continue;
        };
        if owner != std::process::id()
            && entry.file_type().is_ok_and(|kind| kind.is_file())
            && !running(owner)
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The process ID in a merge list's name, `convertit-merge-<pid>-<nanos>-<n>.ffconcat`.
fn list_owner(name: &str) -> Option<u32> {
    let rest = name.strip_prefix(LIST_PREFIX)?.strip_suffix(LIST_SUFFIX)?;
    let parts: Vec<&str> = rest.split('-').collect();
    let [pid, nanos, n] = parts[..] else {
        return None;
    };
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    if !(digits(pid) && digits(nanos) && digits(n)) {
        return None;
    }
    pid.parse().ok()
}

/// Whether process `pid` is running. One that cannot be asked about is taken to be running,
/// so its files are kept.
fn process_running(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: OpenProcess takes no pointers; the handle it returns is used once and closed.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            // No process has this ID; any other failure, such as access denied, means it exists.
            return GetLastError() != ERROR_INVALID_PARAMETER;
        }
        let mut code = 0;
        let asked = GetExitCodeProcess(handle, &mut code) != 0;
        CloseHandle(handle);
        !asked || code == STILL_ACTIVE as u32
    }
}

/// Removes the temporary output. The job ends as cancelled if cancellation was asked for,
/// otherwise as failed with `message`.
pub(crate) fn discard(reserved: ReservedOutput, cancel: &AtomicBool, message: String) -> JobEnd {
    let cleaned = reserved.discard().is_ok();
    if cancel.load(Ordering::SeqCst) {
        JobEnd::Cancelled { cleaned }
    } else {
        JobEnd::Failed { message, cleaned }
    }
}

/// The names already in `dir`, so planned names skip them. An unreadable folder gives an
/// empty list; publication still refuses to overwrite anything.
pub(crate) fn existing_names(dir: &Path) -> Vec<OsString> {
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name())
                .collect()
        })
        .unwrap_or_default()
}

/// Whether `text` holds something that looks like a local path or a file URL.
fn looks_like_path(text: &str) -> bool {
    text.contains("file:") || text.contains(":\\") || text.contains(":/") || text.contains(r"\\")
}

/// FFmpeg's last error line, which names the cause, or a general message. FFmpeg puts the
/// file it was working on before the cause (`file:C:\x\a.part: Permission denied`), so only
/// the part after the last `": "` is kept when the line mentions a file.
pub(crate) fn engine_failure(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    // FFmpeg names a full drive by its C library message as the cause of an error, on any
    // line before it gives up. A Windows path cannot hold ": ", so a file name with these
    // words is not taken for it.
    let full = text
        .lines()
        .any(|line| line.trim_end().ends_with(": No space left on device"));
    if full {
        let reason = crate::output_file::drive_full(io::ErrorKind::StorageFull);
        return format!("The conversion stopped. {}", reason.unwrap_or_default());
    }
    let Some(line) = text.lines().map(str::trim).rfind(|line| !line.is_empty()) else {
        return "The conversion failed.".into();
    };
    let names_a_file = looks_like_path(line);
    let cause = match line.rsplit_once(": ") {
        Some((_, cause)) if names_a_file => cause,
        _ if names_a_file => return "The conversion failed.".into(),
        _ => line,
    };
    // The path can also come last, as in `Error opening input: C:\x\a.mp4`.
    if looks_like_path(cause) {
        return "The conversion failed.".into();
    }
    let cause: String = cause.chars().take(300).collect();
    format!("The conversion failed: {cause}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine_locator;
    use crate::media_probe::StreamKind;
    use sha2::{Digest, Sha256};
    use std::ffi::OsString;
    use std::process::Command;

    #[test]
    fn one_job_runs_at_a_time_and_cancel_reaches_it() {
        let job = ActiveJob::default();
        assert!(!job.cancel(1), "nothing to cancel");
        let slot = job.begin(1).unwrap();
        let first = slot.id;
        assert!(job.begin(1).is_err());
        assert!(job.cancel(first));
        assert!(slot.cancel[0].load(Ordering::SeqCst));
        drop(slot);
        assert!(
            !job.cancel(first),
            "cancelling after completion does nothing"
        );
        let slot = job.begin(1).unwrap();
        // A cancel meant for the first job arrives late: the second keeps running.
        assert!(!job.cancel(first));
        assert!(
            !slot.cancel[0].load(Ordering::SeqCst),
            "a new job starts uncancelled"
        );
        assert!(!slot.release(), "nobody asked to close");

        // A close request during a job cancels it and is answered when the job ends.
        let slot = job.begin(1).unwrap();
        assert!(job.cancel_for_close());
        assert!(slot.cancel[0].load(Ordering::SeqCst));
        assert!(job.begin(1).is_err(), "still running until released");
        assert!(slot.release(), "the window waits to close");
        assert!(!job.cancel_for_close(), "no job: the window closes at once");
        let slot = job.begin(1).unwrap();
        assert!(
            !slot.release(),
            "a close request never carries over to the next job"
        );

        // Dropping a slot without releasing it (a panic) also frees it.
        drop(job.begin(1).unwrap());
        assert!(job.begin(1).is_ok());
    }

    #[test]
    fn one_item_of_a_batch_can_be_cancelled_on_its_own() {
        let job = ActiveJob::default();
        assert!(job.begin(0).is_err(), "an empty batch is refused");
        let slot = job.begin(3).unwrap();
        let flags = |slot: &JobSlot| -> Vec<bool> {
            slot.cancel
                .iter()
                .map(|flag| flag.load(Ordering::SeqCst))
                .collect()
        };
        assert!(job.cancel_item(slot.id, 1));
        assert_eq!(flags(&slot), [false, true, false]);
        assert!(!job.cancel_item(slot.id, 3), "no such item");
        assert!(!job.cancel_item(slot.id + 1, 0), "another job");
        assert!(job.cancel(slot.id));
        assert_eq!(flags(&slot), [true, true, true]);
        let id = slot.id;
        slot.release();
        assert!(!job.cancel_item(id, 0), "the job has ended");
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
        // Paths never reach the page; only FFmpeg's cause does.
        assert_eq!(
            engine_failure(br"[out] file:\\?\C:\Users\me\.convertit-1-2.part: Invalid argument"),
            "The conversion failed: Invalid argument"
        );
        // A full drive is said plainly, wherever FFmpeg reports it.
        assert_eq!(
            engine_failure(
                b"[out#0/mp4] Error writing trailer: No space left on device\nConversion failed!\n"
            ),
            "The conversion stopped. The drive is full. Free up some space and try again."
        );
        // Only as the cause: a file named with those words is not a full drive.
        assert_eq!(
            engine_failure(br"Error opening input file C:\In\No space left on device.mp3."),
            "The conversion failed."
        );
        assert_eq!(
            engine_failure(br"Error opening C:\x\a.mp4"),
            "The conversion failed."
        );
        assert_eq!(
            engine_failure(br"Error opening input: C:\Users\me\clip.mp4"),
            "The conversion failed."
        );
        assert_eq!(
            engine_failure(br"Error opening input file: file:C:\x\a.mp4"),
            "The conversion failed."
        );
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

    /// The verified development engine, when `CONVERTIT_ENGINE_DIR` is set.
    fn engine() -> Option<Engine> {
        let Some(dir) = std::env::var_os(engine_locator::ENGINE_DIR_VAR) else {
            eprintln!("skipped: CONVERTIT_ENGINE_DIR is not set");
            return None;
        };
        let candidates = engine_locator::candidate_dirs(|| None, Some(dir)).unwrap();
        let (version, pins) = engine_locator::pins().unwrap();
        Some(engine_locator::locate_in(&candidates, &version, &pins).unwrap())
    }

    /// The engine and the MP4 corpus, when both are configured.
    fn setup() -> Option<(Engine, PathBuf)> {
        let Some(corpus) = std::env::var_os("CONVERTIT_MP4_CORPUS") else {
            eprintln!("skipped: CONVERTIT_MP4_CORPUS is not set");
            return None;
        };
        Some((engine()?, PathBuf::from(corpus)))
    }

    /// Writes a sine tone of `seconds` to `output` with FFmpeg, encoded with `codec`.
    fn generate(engine: &Engine, output: &Path, seconds: u32, codec: &str) {
        let tone = format!("sine=frequency=440:sample_rate=44100:duration={seconds}");
        let args: Vec<OsString> = [
            "-hide_banner",
            "-v",
            "error",
            "-nostdin",
            "-f",
            "lavfi",
            "-i",
            &tone,
            "-ac",
            "2",
            "-c:a",
            codec,
            "-f",
            "mp4",
        ]
        .into_iter()
        .map(OsString::from)
        .chain([output.as_os_str().to_owned()])
        .collect();
        assert!(
            Command::new(engine.ffmpeg())
                .args(&args)
                .status()
                .unwrap()
                .success()
        );
    }

    fn convert(
        engine: &Engine,
        source: &Path,
        preset: Preset,
        track: Option<u32>,
        cancel: &AtomicBool,
    ) -> (JobEnd, Vec<JobUpdate>) {
        let mut updates = Vec::new();
        let end = run_job(
            engine,
            source,
            preset,
            track,
            cancel,
            &mut |_| Ok(()),
            &mut |update| updates.push(update),
        );
        (end, updates)
    }

    /// #19: a batch runs side by side, a file that is not media fails on its own, and no
    /// two outputs share a destination, even when sources would give the same name.
    #[test]
    fn a_batch_converts_side_by_side_without_sharing_outputs() {
        let Some((engine, corpus)) = setup() else {
            return;
        };
        let tmp = TempDir::new("batch");
        let other = tmp.0.join("other");
        fs::create_dir(&other).unwrap();
        let sources = [
            tmp.0.join("song.mp4"),
            tmp.0.join("broken.mp4"),
            // Same stem, same folder: both want song.mp3.
            tmp.0.join("song.m4a"),
            // Same name, another folder: its output stays there.
            other.join("song.mp4"),
        ];
        for source in [&sources[0], &sources[2], &sources[3]] {
            fs::copy(corpus.join("one_aac.mp4"), source).unwrap();
        }
        fs::write(&sources[1], "not media").unwrap();
        let before: Vec<_> = sources.iter().map(|source| sha256(source)).collect();

        let ends = Mutex::new(vec![None; sources.len()]);
        crate::batch::run_all(sources.len(), 3, |item| {
            let (end, _) = convert(
                &engine,
                &sources[item],
                Preset::Mp3,
                None,
                &AtomicBool::new(false),
            );
            ends.lock().unwrap()[item] = Some(end);
        });
        let ends: Vec<JobEnd> = ends.into_inner().unwrap().into_iter().flatten().collect();

        assert!(
            matches!(&ends[1], JobEnd::Failed { cleaned: true, .. }),
            "{:?}",
            ends[1]
        );
        let mut outputs: Vec<PathBuf> = ends
            .iter()
            .filter_map(|end| match end {
                JobEnd::Finished { output, .. } => Some(output.clone()),
                _ => None,
            })
            .collect();
        outputs.sort();
        let mut expected = vec![
            tmp.0.join("song (1).mp3"),
            tmp.0.join("song.mp3"),
            other.join("song.mp3"),
        ];
        expected.sort();
        assert_eq!(outputs, expected);
        assert_eq!(
            names(&tmp.0),
            [
                "broken.mp4",
                "other",
                "song (1).mp3",
                "song.m4a",
                "song.mp3",
                "song.mp4"
            ]
        );
        assert_eq!(names(&other), ["song.mp3", "song.mp4"]);
        let after: Vec<_> = sources.iter().map(|source| sha256(source)).collect();
        assert_eq!(after, before);
    }

    /// Makes `seconds` of pink noise at `output` with FFmpeg, using `codec_args`.
    fn noise(engine: &Engine, output: &Path, seconds: u32, codec_args: &[&str]) {
        let source =
            format!("anoisesrc=color=pink:amplitude=0.3:sample_rate=44100:duration={seconds}");
        let made = Command::new(engine.ffmpeg())
            .args([
                "-hide_banner",
                "-v",
                "error",
                "-nostdin",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg(&source)
            .args(["-ac", "2"])
            .args(codec_args)
            .arg(output)
            .status()
            .unwrap();
        assert!(made.success());
    }

    /// Whether FFmpeg decodes all of `path` without an error, as a player would.
    fn plays(engine: &Engine, path: &Path) -> bool {
        Command::new(engine.ffmpeg())
            .args(["-hide_banner", "-v", "error", "-nostdin", "-xerror", "-i"])
            .arg(path)
            .args(["-f", "null", "-"])
            .status()
            .unwrap()
            .success()
    }

    /// The samples FFmpeg decodes from `path`, as 16-bit PCM.
    fn samples(engine: &Engine, path: &Path) -> Vec<u8> {
        let output = Command::new(engine.ffmpeg())
            .args(["-hide_banner", "-v", "error", "-nostdin", "-i"])
            .arg(path)
            .args(["-map", "0:a:0", "-c:a", "pcm_s16le", "-f", "s16le", "-"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{path:?}");
        output.stdout
    }

    /// The SHA-256 of each packet of the first audio track in `path`, as FFprobe reads them.
    fn packets(engine: &Engine, path: &Path) -> Vec<String> {
        let output = Command::new(engine.ffprobe())
            .args(["-v", "error", "-select_streams", "a:0", "-show_entries"])
            .args([
                "packet=data_hash",
                "-show_data_hash",
                "sha256",
                "-of",
                "csv=p=0",
            ])
            .arg(path)
            .output()
            .unwrap();
        assert!(output.status.success(), "{path:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        text.lines().map(str::to_owned).collect()
    }

    /// #131: "Keep original" copies AAC, MP3, FLAC, ALAC and PCM tracks packet for packet into a
    /// file of their own type, leaving the source as it was, and converts AC-3 and
    /// big-endian PCM, which no file Convertit writes holds as they are, saying so.
    #[test]
    fn keep_original_copies_the_track_or_converts_with_a_note() {
        let Some((engine, corpus)) = setup() else {
            return;
        };
        let tmp = TempDir::new("original");
        let idle = AtomicBool::new(false);
        let aac = tmp.0.join("aac.mp4");
        fs::copy(corpus.join("one_aac.mp4"), &aac).unwrap();
        let mp3 = tmp.0.join("mp3.mp4");
        noise(&engine, &mp3, 2, &["-c:a", "libmp3lame", "-f", "mp4"]);
        let flac = tmp.0.join("flac.mp4");
        noise(&engine, &flac, 2, &["-c:a", "flac", "-f", "mp4"]);
        let wav = tmp.0.join("pcm.wav");
        noise(&engine, &wav, 2, &["-c:a", "pcm_s16le"]);
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("fixtures")
            .join("mp4");
        let alac = tmp.0.join("alac.m4a");
        fs::copy(fixtures.join("alac.m4a"), &alac).unwrap();
        for (source, extension) in [
            (&aac, "m4a"),
            (&mp3, "mp3"),
            (&flac, "flac"),
            (&wav, "wav"),
            (&alac, "m4a"),
        ] {
            let before = fs::read(source).unwrap();
            let (end, _) = convert(&engine, source, Preset::Original, None, &idle);
            let JobEnd::Finished { output, note, .. } = end else {
                panic!("{source:?}: {end:?}");
            };
            assert_eq!(output.extension().unwrap(), extension, "{output:?}");
            assert_eq!(note, None);
            let copied = packets(&engine, &output);
            assert!(!copied.is_empty());
            assert_eq!(copied, packets(&engine, source), "{output:?}");
            assert_eq!(fs::read(source).unwrap(), before);
        }

        for (name, extension, said) in [
            ("ac3.mp4", "mp3", "AC-3 audio cannot be kept as it is"),
            (
                "pcm_be.mov",
                "flac",
                "This PCM audio cannot be kept as it is",
            ),
        ] {
            let source = tmp.0.join(name);
            fs::copy(fixtures.join(name), &source).unwrap();
            let (end, _) = convert(&engine, &source, Preset::Original, None, &idle);
            let JobEnd::Finished { output, note, .. } = end else {
                panic!("{name}: {end:?}");
            };
            assert_eq!(output.extension().unwrap(), extension, "{output:?}");
            let note = note.unwrap();
            assert!(note.starts_with(said), "{note}");
            assert!(
                note.ends_with(&format!("converted to {}.", extension.to_uppercase())),
                "{note}"
            );
            assert!(plays(&engine, &output), "{output:?}");
        }
    }

    /// #131: WAV and FLAC are made from WAV and MP4 sources, checked and playable, and FLAC
    /// of a 16-bit WAV holds exactly the same samples.
    #[test]
    fn wav_and_flac_presets_keep_the_sound() {
        let Some((engine, corpus)) = setup() else {
            return;
        };
        let tmp = TempDir::new("lossless");
        let wav = tmp.0.join("noise.wav");
        noise(&engine, &wav, 5, &["-c:a", "pcm_s16le"]);
        let mp4 = tmp.0.join("clip.mp4");
        fs::copy(corpus.join("one_aac.mp4"), &mp4).unwrap();
        let idle = AtomicBool::new(false);
        for (preset, extension) in [(Preset::Wav, "wav"), (Preset::Flac, "flac")] {
            for source in [&wav, &mp4] {
                let (end, _) = convert(&engine, source, preset, None, &idle);
                let JobEnd::Finished { output, .. } = end else {
                    panic!("{preset:?} of {source:?}: {end:?}");
                };
                assert_eq!(output.extension().unwrap(), extension, "{output:?}");
                assert!(plays(&engine, &output), "{output:?}");
                if preset == Preset::Flac && source == &wav {
                    assert!(samples(&engine, &output) == samples(&engine, &wav));
                }
            }
        }
    }

    /// #25: every audio preset makes a playable file of the source's length from WAV, MP4
    /// and M4A sources, the smaller MP3 is smaller, and a result that ends up larger than
    /// its source says so.
    #[test]
    fn audio_presets_compress_and_report_a_larger_result() {
        let Some((engine, corpus)) = setup() else {
            return;
        };
        let tmp = TempDir::new("compress");
        let wav = tmp.0.join("noise.wav");
        noise(&engine, &wav, 20, &["-c:a", "pcm_s16le"]);
        let mp4 = tmp.0.join("clip.mp4");
        fs::copy(corpus.join("one_aac.mp4"), &mp4).unwrap();
        // Already small: AAC at 32 kbit/s.
        let small = tmp.0.join("small.m4a");
        noise(&engine, &small, 20, &["-c:a", "aac", "-b:a", "32k"]);
        let idle = AtomicBool::new(false);
        let size = |path: &Path| fs::metadata(path).unwrap().len();

        let mut sizes = Vec::new();
        for preset in [Preset::Mp3, Preset::Mp3Small, Preset::M4aSmall] {
            for source in [&wav, &mp4] {
                let (end, _) = convert(&engine, source, preset, None, &idle);
                let JobEnd::Finished { output, larger, .. } = end else {
                    panic!("{preset:?} of {source:?}: {end:?}");
                };
                // The corpus MP4 is tiny, so some results are larger: the flag must say so.
                assert_eq!(larger, size(&output) > size(source), "{output:?}");
                assert!(plays(&engine, &output), "{output:?}");
                if source == &wav {
                    sizes.push(size(&output));
                }
            }
        }
        // Every preset is far smaller than WAV, and the smaller MP3 beats the standard one.
        // AAC at a fixed 128 kbit/s is not always smaller than VBR MP3, so no claim is made.
        assert!(sizes.iter().all(|&made| made < size(&wav) / 4), "{sizes:?}");
        assert!(sizes[1] < sizes[0], "{sizes:?}");

        let (end, _) = convert(&engine, &small, Preset::Mp3, None, &idle);
        let JobEnd::Finished { output, larger, .. } = end else {
            panic!("{end:?}");
        };
        assert!(
            larger,
            "{} is not larger than {}",
            size(&output),
            size(&small)
        );
        assert!(plays(&engine, &output));

        // The comparison is with the source as it was converted: moving it away while the
        // result is checked changes nothing.
        let moved = tmp.0.join("moved.m4a");
        let end = run_job(
            &engine,
            &small,
            Preset::Mp3,
            None,
            &idle,
            &mut |_| Ok(()),
            &mut |update| {
                if update == JobUpdate::Validating {
                    fs::rename(&small, &moved).unwrap();
                }
            },
        );
        assert!(
            matches!(end, JobEnd::Finished { larger: true, .. }),
            "{end:?}"
        );
        assert!(moved.exists());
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
                output: tmp.0.join("one_aac.mp3"),
                larger: false,
                note: None,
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
                output: tmp.0.join("one_aac (1).mp3"),
                larger: false,
                note: None,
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
        let Some(engine) = engine() else { return };
        let tmp = TempDir::new("cancel");
        let source = tmp.0.join("long.mp4");
        // Ten minutes of stereo audio: encoding takes long enough to cancel mid-run.
        generate(&engine, &source, 600, "aac");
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
            &mut |_| Ok(()),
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

    #[test]
    fn cancelling_during_validation_keeps_nothing() {
        let Some(engine) = engine() else { return };
        let tmp = TempDir::new("validate");
        let source = tmp.0.join("short.mp4");
        generate(&engine, &source, 2, "aac");
        let cancel = AtomicBool::new(false);
        let end = run_job(
            &engine,
            &source,
            Preset::Mp3,
            None,
            &cancel,
            &mut |_| Ok(()),
            &mut |update| {
                if update == JobUpdate::Validating {
                    cancel.store(true, Ordering::SeqCst);
                }
            },
        );
        assert_eq!(end, JobEnd::Cancelled { cleaned: true });
        assert_eq!(names(&tmp.0), ["short.mp4"]);
    }

    #[test]
    fn a_reservation_that_cannot_be_recorded_is_removed_before_ffmpeg_runs() {
        let Some(engine) = engine() else { return };
        let tmp = TempDir::new("unrecorded");
        let source = tmp.0.join("short.mp4");
        generate(&engine, &source, 1, "aac");
        let mut seen = false;
        let mut updates = Vec::new();
        let end = run_job(
            &engine,
            &source,
            Preset::Mp3,
            None,
            &AtomicBool::new(false),
            &mut |reservation| {
                seen = reservation.temp_path().exists();
                Err("The job history could not be saved.".into())
            },
            &mut |update| updates.push(update),
        );
        assert_eq!(
            end,
            JobEnd::Failed {
                message: "The job history could not be saved.".into(),
                cleaned: true
            }
        );
        assert!(seen, "the hook saw the reserved file");
        assert!(updates.is_empty(), "FFmpeg never started");
        assert_eq!(names(&tmp.0), ["short.mp4"]);
    }

    #[test]
    fn incompatible_tracks_are_rejected_before_anything_is_written() {
        let Some(engine) = engine() else { return };
        let tmp = TempDir::new("incompatible");
        let source = tmp.0.join("mp3 audio.mp4");
        generate(&engine, &source, 1, "libmp3lame");
        let idle = AtomicBool::new(false);
        let (end, updates) = convert(&engine, &source, Preset::M4aCopy, None, &idle);
        match end {
            JobEnd::Failed { message, cleaned } => {
                assert!(cleaned);
                assert!(message.contains("AAC"), "{message}");
            }
            other => panic!("{other:?}"),
        }
        assert!(updates.is_empty());
        assert_eq!(names(&tmp.0), ["mp3 audio.mp4"]);
    }

    /// Denies everyone the right to add files to `dir` until dropped.
    struct WriteDenied<'a>(&'a Path);

    impl<'a> WriteDenied<'a> {
        fn new(dir: &'a Path) -> Self {
            let output = Command::new("icacls")
                .arg(dir)
                .args(["/deny", "*S-1-1-0:(WD,AD)"])
                .output()
                .unwrap();
            assert!(output.status.success());
            Self(dir)
        }
    }

    impl Drop for WriteDenied<'_> {
        fn drop(&mut self) {
            let _ = Command::new("icacls")
                .arg(self.0)
                .args(["/remove:d", "*S-1-1-0"])
                .output();
        }
    }

    #[test]
    fn an_unwritable_folder_fails_clearly_and_keeps_its_files() {
        let Some(engine) = engine() else { return };
        let tmp = TempDir::new("readonly");
        let source = tmp.0.join("song.mp4");
        generate(&engine, &source, 1, "aac");
        let before = sha256(&source);
        let idle = AtomicBool::new(false);
        let (end, updates) = {
            let _denied = WriteDenied::new(&tmp.0);
            convert(&engine, &source, Preset::Mp3, None, &idle)
        };
        match end {
            JobEnd::Failed { message, cleaned } => {
                assert!(cleaned);
                assert!(
                    message.starts_with("The output could not be created"),
                    "{message}"
                );
            }
            other => panic!("{other:?}"),
        }
        assert!(updates.is_empty());
        assert_eq!(names(&tmp.0), ["song.mp4"]);
        assert_eq!(sha256(&source), before);
    }

    /// Writes a `seconds` long 440 Hz tone sampled at `rate` Hz to `output`; `output_args`
    /// choose the codec and container.
    fn tone(engine: &Engine, output: &Path, seconds: u32, rate: u32, output_args: &[&str]) {
        pitched(engine, output, seconds, 440, rate, output_args);
    }

    /// Like [`tone`], at `frequency` Hz.
    fn pitched(
        engine: &Engine,
        output: &Path,
        seconds: u32,
        frequency: u32,
        rate: u32,
        output_args: &[&str],
    ) {
        let source = format!("sine=frequency={frequency}:sample_rate={rate}:duration={seconds}");
        let status = Command::new(engine.ffmpeg())
            .args([
                "-hide_banner",
                "-v",
                "error",
                "-nostdin",
                "-f",
                "lavfi",
                "-i",
                &source,
            ])
            .args(["-ac", "2"])
            .args(output_args)
            .arg(output)
            .status()
            .unwrap();
        assert!(status.success());
    }

    fn merge(
        engine: &Engine,
        sources: &[PathBuf],
        cancel: &AtomicBool,
    ) -> (JobEnd, Vec<JobUpdate>) {
        let mut updates = Vec::new();
        let end = run_join(engine, sources, cancel, &mut |_| Ok(()), &mut |update| {
            updates.push(update)
        });
        (end, updates)
    }

    const M4A: &[&str] = &["-c:a", "aac", "-f", "mp4"];

    /// The pitch of the first audio of `path` from `start` for half a second, in Hz, by
    /// counting zero crossings.
    fn pitch_at(engine: &Engine, path: &Path, start: f64) -> f64 {
        let output = Command::new(engine.ffmpeg())
            .args([
                "-hide_banner",
                "-v",
                "error",
                "-nostdin",
                "-ss",
                &start.to_string(),
            ])
            .arg("-i")
            .arg(path)
            .args(["-t", "0.5", "-map", "0:a:0", "-ac", "1", "-ar", "48000"])
            .args(["-f", "s16le", "pipe:1"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let samples: Vec<i16> = output
            .stdout
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| i16::from_le_bytes(pair))
            .collect();
        let crossings = samples
            .windows(2)
            .filter(|pair| (pair[0] < 0) != (pair[1] < 0))
            .count();
        crossings as f64 / 2.0 / (samples.len() as f64 / 48_000.0)
    }

    #[test]
    fn merges_matching_files_next_to_the_first_in_order() {
        let Some(engine) = engine() else {
            return;
        };
        let tmp = TempDir::new("merge");
        // Each file has its own pitch, so the order can be heard in the result.
        let sources: Vec<PathBuf> = [
            ("b.m4a", 2, 300),
            ("a.m4a", 1, 1200),
            ("c ü 音's.m4a", 1, 2400),
        ]
        .into_iter()
        .map(|(name, seconds, frequency)| {
            let path = tmp.0.join(name);
            pitched(&engine, &path, seconds, frequency, 44_100, M4A);
            path
        })
        .collect();
        let before: Vec<_> = sources.iter().map(|source| sha256(source)).collect();
        let idle = AtomicBool::new(false);

        let (end, updates) = merge(&engine, &sources, &idle);
        let output = tmp.0.join("b joined.m4a");
        assert_eq!(
            end,
            JobEnd::Finished {
                output: output.clone(),
                larger: false,
                note: None,
            }
        );
        assert_eq!(updates.first(), Some(&JobUpdate::Merging));
        assert!(updates.contains(&JobUpdate::Validating));
        let joined = media_inspect::inspect_file(&engine, &output).unwrap();
        assert_eq!(joined.streams.len(), 1);
        assert_eq!(joined.streams[0].codec.as_deref(), Some("aac"));
        let length = joined.duration_seconds.unwrap();
        assert!((length - 4.0).abs() < 0.3, "{length}");
        for (start, frequency) in [(0.7, 300.0), (2.25, 1200.0), (3.25, 2400.0)] {
            let found = pitch_at(&engine, &output, start);
            assert!(
                (found - frequency).abs() < frequency * 0.1,
                "{start}: {found} Hz"
            );
        }

        // A second merge never overwrites the first.
        let (end, _) = merge(&engine, &sources, &idle);
        assert_eq!(
            end,
            JobEnd::Finished {
                output: tmp.0.join("b joined (1).m4a"),
                larger: false,
                note: None,
            }
        );
        let after: Vec<_> = sources.iter().map(|source| sha256(source)).collect();
        assert_eq!(before, after);
        assert_eq!(
            names(&tmp.0),
            [
                "a.m4a",
                "b joined (1).m4a",
                "b joined.m4a",
                "b.m4a",
                "c ü 音's.m4a"
            ]
        );
    }

    #[test]
    fn merges_wav_and_video_files() {
        let Some((engine, corpus)) = setup() else {
            return;
        };
        let tmp = TempDir::new("merge-kinds");
        let wavs: Vec<PathBuf> = ["one.wav", "two.WAV"]
            .into_iter()
            .map(|name| {
                let path = tmp.0.join(name);
                tone(
                    &engine,
                    &path,
                    1,
                    48_000,
                    &["-c:a", "pcm_s16le", "-f", "wav"],
                );
                path
            })
            .collect();
        let idle = AtomicBool::new(false);
        let (end, _) = merge(&engine, &wavs, &idle);
        assert_eq!(
            end,
            JobEnd::Finished {
                output: tmp.0.join("one joined.wav"),
                larger: false,
                note: None,
            }
        );
        let joined = media_inspect::inspect_file(&engine, &tmp.0.join("one joined.wav")).unwrap();
        assert!((joined.duration_seconds.unwrap() - 2.0).abs() < 0.1);

        // A clip with video and audio, twice.
        let clips: Vec<PathBuf> = ["clip.mp4", "again.mp4"]
            .into_iter()
            .map(|name| {
                let path = tmp.0.join(name);
                fs::copy(corpus.join("one_aac.mp4"), &path).unwrap();
                path
            })
            .collect();
        let (end, _) = merge(&engine, &clips, &idle);
        let output = tmp.0.join("clip joined.mp4");
        assert_eq!(
            end,
            JobEnd::Finished {
                output: output.clone(),
                larger: false,
                note: None,
            }
        );
        let one = media_inspect::inspect_file(&engine, &clips[0]).unwrap();
        let joined = media_inspect::inspect_file(&engine, &output).unwrap();
        let kinds = |info: &MediaInfo| info.streams.iter().map(|s| s.kind).collect::<Vec<_>>();
        assert_eq!(kinds(&joined), kinds(&one));
        let expected = 2.0 * one.duration_seconds.unwrap();
        assert!((joined.duration_seconds.unwrap() - expected).abs() < 0.3);

        // Audio before video stays in that order.
        let first = tmp.0.join("audio first.mp4");
        let status = Command::new(engine.ffmpeg())
            .args(["-hide_banner", "-v", "error", "-nostdin"])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=1"])
            .args(["-f", "lavfi", "-i", "testsrc2=s=64x48:d=1"])
            .args([
                "-map", "0:a", "-map", "1:v", "-c:a", "aac", "-c:v", "mpeg4", "-f", "mp4",
            ])
            .arg(&first)
            .status()
            .unwrap();
        assert!(status.success());
        let second = tmp.0.join("audio second.mp4");
        fs::copy(&first, &second).unwrap();
        let (end, _) = merge(&engine, &[first.clone(), second], &idle);
        let JobEnd::Finished { output, .. } = end else {
            panic!("{end:?}");
        };
        let joined = media_inspect::inspect_file(&engine, &output).unwrap();
        let one = media_inspect::inspect_file(&engine, &first).unwrap();
        assert_eq!(kinds(&joined), kinds(&one));
        assert_eq!(kinds(&joined)[0], crate::media_probe::StreamKind::Audio);
    }

    #[test]
    fn refused_merges_name_the_reason_and_leave_nothing() {
        let Some(engine) = engine() else {
            return;
        };
        let tmp = TempDir::new("merge-refused");
        let a = tmp.0.join("a.m4a");
        let b = tmp.0.join("b.m4a");
        tone(&engine, &a, 1, 44_100, M4A);
        tone(&engine, &b, 1, 48_000, M4A);
        let idle = AtomicBool::new(false);
        let refused = |sources: &[PathBuf]| match merge(&engine, sources, &idle).0 {
            JobEnd::Failed {
                message,
                cleaned: true,
            } => message,
            end => panic!("{end:?}"),
        };
        let message = refused(&[a.clone(), b.clone()]);
        assert!(
            message.starts_with("b.m4a cannot be merged with a.m4a"),
            "{message}"
        );
        assert!(
            message.contains("sample rate is 48000 Hz, not 44100 Hz"),
            "{message}"
        );
        assert_eq!(
            refused(std::slice::from_ref(&a)),
            "Choose at least two files to merge."
        );
        let mp3 = tmp.0.join("song.mp3");
        tone(
            &engine,
            &mp3,
            1,
            44_100,
            &["-c:a", "libmp3lame", "-f", "mp3"],
        );
        assert_eq!(
            refused(&[mp3.clone(), mp3.clone()]),
            "Merged files can be MP4, M4A or WAV; the first file is MP3."
        );
        let missing = tmp.0.join("missing.m4a");
        assert!(refused(&[a.clone(), missing]).starts_with("missing.m4a: "));
        assert_eq!(names(&tmp.0), ["a.m4a", "b.m4a", "song.mp3"]);

        // Cancelled before it starts.
        let (end, updates) = merge(&engine, &[a.clone(), a], &AtomicBool::new(true));
        assert_eq!(end, JobEnd::Cancelled { cleaned: true });
        assert!(updates.is_empty());
        assert_eq!(names(&tmp.0), ["a.m4a", "b.m4a", "song.mp3"]);
    }

    #[test]
    fn lists_left_by_ended_processes_are_removed() {
        let tmp = TempDir::new("stale-lists");
        let own = std::process::id();
        let lists = [
            format!("convertit-merge-{own}-1-0.ffconcat"),
            "convertit-merge-7-1-0.ffconcat".to_string(),
            "convertit-merge-8-12-3.ffconcat".to_string(),
            "convertit-merge-7-1.ffconcat".to_string(),
            "convertit-merge-7-1-0.ffconcat.txt".to_string(),
            "notes.ffconcat".to_string(),
        ];
        for name in &lists {
            fs::write(tmp.0.join(name), "ffconcat version 1.0\n").unwrap();
        }
        // A folder or a link named like a list of an ended process is not a list.
        fs::create_dir(tmp.0.join("convertit-merge-7-2-0.ffconcat")).unwrap();
        let link = "convertit-merge-7-3-0.ffconcat";
        // Windows lets only some accounts create links; check it where it can.
        let linked =
            std::os::windows::fs::symlink_file(tmp.0.join("notes.ffconcat"), tmp.0.join(link))
                .is_ok();
        // Process 7 has ended; 8 is running.
        remove_stale_lists(&tmp.0, |pid| pid != 7);
        let mut left = lists.to_vec();
        left.remove(1);
        left.push("convertit-merge-7-2-0.ffconcat".into());
        if linked {
            left.push(link.into());
        }
        left.sort();
        assert_eq!(names(&tmp.0), left);
        assert_eq!(list_owner("convertit-merge-42-5-6.ffconcat"), Some(42));
        for name in [
            "convertit-merge--5-6.ffconcat",
            "convertit-merge-4x-5-6.ffconcat",
            "convertit-merge-1-2-3-4.ffconcat",
        ] {
            assert_eq!(list_owner(name), None, "{name}");
        }
    }

    #[test]
    fn a_process_that_ended_is_not_running() {
        assert!(process_running(std::process::id()));
        let mut child = Command::new("cmd").args(["/C", "exit"]).spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        drop(child);
        assert!(!process_running(pid));
    }

    #[test]
    fn the_list_file_is_removed_when_dropped() {
        let list = ListFile::create("ffconcat version 1.0\n").unwrap();
        let path = list.0.clone();
        assert!(path.is_absolute());
        assert_eq!(fs::read_to_string(&path).unwrap(), "ffconcat version 1.0\n");
        let other = ListFile::create("").unwrap();
        assert_ne!(other.0, path);
        drop(list);
        assert!(!path.exists());
    }

    fn cut(
        engine: &Engine,
        source: &Path,
        part: Part,
        mode: CutMode,
        cancel: &AtomicBool,
    ) -> (JobEnd, Vec<JobUpdate>) {
        let mut updates = Vec::new();
        let end = run_cut(
            engine,
            source,
            part,
            mode,
            None,
            cancel,
            &mut |_| Ok(()),
            &mut |update| updates.push(update),
        );
        (end, updates)
    }

    /// Writes `seconds` of 160x120 video at 25 frames a second, with a keyframe every two
    /// seconds, and an AAC tone, to `output`.
    fn sparse_keyframes(engine: &Engine, output: &Path, seconds: u32) {
        let status = Command::new(engine.ffmpeg())
            .args([
                "-hide_banner",
                "-v",
                "error",
                "-nostdin",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg(format!("testsrc=size=160x120:rate=25:duration={seconds}"))
            .args(["-f", "lavfi", "-i"])
            .arg(format!(
                "sine=frequency=440:sample_rate=48000:duration={seconds}"
            ))
            .args(["-c:v", "mpeg4", "-g", "50", "-c:a", "aac", "-f", "mp4"])
            .arg(output)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn a_fast_cut_starts_at_the_keyframe_before_and_says_so() {
        let Some(engine) = engine() else {
            return;
        };
        let tmp = TempDir::new("cut-fast");
        let source = tmp.0.join("talk ü 音.mp4");
        sparse_keyframes(&engine, &source, 6);
        let before = sha256(&source);
        let idle = AtomicBool::new(false);

        let part = Part {
            start_ms: 2_500,
            end_ms: 4_500,
        };
        let (end, updates) = cut(&engine, &source, part, CutMode::Fast, &idle);
        let output = tmp.0.join("talk ü 音 0m02.5s-0m04.5s.mp4");
        assert_eq!(
            end,
            JobEnd::Finished {
                output: output.clone(),
                larger: false,
                note: None,
            }
        );
        assert_eq!(updates.first(), Some(&JobUpdate::Cutting));
        assert!(updates.contains(&JobUpdate::Validating));
        // The keyframes are at 0, 2 and 4 seconds; without B-frames the end is as asked, to
        // within a frame.
        let Some(&JobUpdate::CutAt { start_ms, end_ms }) = updates.last() else {
            panic!("{updates:?}");
        };
        assert_eq!(start_ms, 2_000);
        assert!((4_480..=4_540).contains(&end_ms), "{end_ms}");
        let part = media_inspect::inspect_file(&engine, &output).unwrap();
        let kinds: Vec<_> = part.streams.iter().map(|stream| stream.kind).collect();
        assert_eq!(kinds, [StreamKind::Video, StreamKind::Audio]);
        let length = part.duration_seconds.unwrap();
        assert!((length - 2.5).abs() < 0.1, "{length}");

        // A part starting on a keyframe starts where asked.
        let part = Part {
            start_ms: 4_000,
            end_ms: 6_000,
        };
        let (_, updates) = cut(&engine, &source, part, CutMode::Fast, &idle);
        let Some(&JobUpdate::CutAt { start_ms, end_ms }) = updates.last() else {
            panic!("{updates:?}");
        };
        assert_eq!(start_ms, 4_000);
        assert!((5_980..=6_040).contains(&end_ms), "{end_ms}");
        assert_eq!(sha256(&source), before);
        assert_eq!(
            names(&tmp.0),
            [
                "talk ü 音 0m02.5s-0m04.5s.mp4",
                "talk ü 音 0m04s-0m06s.mp4",
                "talk ü 音.mp4"
            ]
        );
    }

    #[test]
    fn a_long_fast_cut_finds_its_end_in_its_last_seconds() {
        let Some(engine) = engine() else {
            return;
        };
        let tmp = TempDir::new("cut-long");
        // 60 frames a second with two B-frames and a keyframe every 2 seconds.
        let source = tmp.0.join("talk.mp4");
        let status = Command::new(engine.ffmpeg())
            .args([
                "-hide_banner",
                "-v",
                "error",
                "-nostdin",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg("testsrc=size=160x120:rate=60:duration=12")
            .args(["-f", "lavfi", "-i"])
            .arg("sine=frequency=440:sample_rate=48000:duration=12")
            .args([
                "-c:v", "mpeg4", "-g", "120", "-bf", "2", "-c:a", "aac", "-f", "mp4",
            ])
            .arg(&source)
            .status()
            .unwrap();
        assert!(status.success());
        let idle = AtomicBool::new(false);

        // Over 8 seconds, so only the first packets and those from the keyframe at or
        // before 3 seconds from the end are read.
        let part = Part {
            start_ms: 2_500,
            end_ms: 10_500,
        };
        let (end, updates) = cut(&engine, &source, part, CutMode::Fast, &idle);
        let output = tmp.0.join("talk 0m02.5s-0m10.5s.mp4");
        assert_eq!(
            end,
            JobEnd::Finished {
                output: output.clone(),
                larger: false,
                note: None,
            }
        );
        let Some(&JobUpdate::CutAt { start_ms, end_ms }) = updates.last() else {
            panic!("{updates:?}");
        };
        assert_eq!(start_ms, 2_000);
        // The same end as from every packet, and B-frames keep a frame or more past 10.5 s.
        let args = media_split::shown_span_args(&output, 0, None).unwrap();
        let every = Command::new(engine.ffprobe()).args(&args).output().unwrap();
        assert!(every.status.success());
        let shown = media_split::parse_shown_span(&every.stdout).unwrap();
        let expected = 2_000 + (shown * 1000.0).round() as u64;
        assert!(
            end_ms.abs_diff(expected) <= 1,
            "{end_ms}, every packet: {expected}"
        );
        assert!((10_510..=10_600).contains(&end_ms), "{end_ms}");
    }

    #[test]
    fn an_accurate_cut_starts_and_ends_where_asked() {
        let Some(engine) = engine() else {
            return;
        };
        let tmp = TempDir::new("cut-accurate");
        // 440 Hz for two seconds, then 1760 Hz: the pitch shows where the part starts.
        let source = tmp.0.join("tone.wav");
        let status = Command::new(engine.ffmpeg())
            .args([
                "-hide_banner",
                "-v",
                "error",
                "-nostdin",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg("aevalsrc=sin(2*PI*if(lt(t\\,2)\\,440\\,1760)*t):s=48000:d=4")
            .args(["-c:a", "pcm_s16le", "-f", "wav"])
            .arg(&source)
            .status()
            .unwrap();
        assert!(status.success());
        let idle = AtomicBool::new(false);

        let part = Part {
            start_ms: 2_000,
            end_ms: 3_234,
        };
        let (end, updates) = cut(
            &engine,
            &source,
            part,
            CutMode::Accurate(Preset::M4aSmall),
            &idle,
        );
        let output = tmp.0.join("tone 0m02s-0m03.234s.m4a");
        assert_eq!(
            end,
            JobEnd::Finished {
                output: output.clone(),
                larger: false,
                note: None,
            }
        );
        assert!(
            !updates
                .iter()
                .any(|update| matches!(update, JobUpdate::CutAt { .. })),
            "an accurate cut starts where asked"
        );
        let length = media_inspect::inspect_file(&engine, &output)
            .unwrap()
            .duration_seconds
            .unwrap();
        // Within one AAC frame, 21 ms at 48 kHz.
        assert!((length - 1.234).abs() < 0.025, "{length}");
        let found = pitch_at(&engine, &output, 0.0);
        assert!((found - 1760.0).abs() < 50.0, "{found} Hz");
        // MP3 works too, within one MP3 frame (24 ms) and the encoder's padding.
        let mp3 = CutMode::Accurate(Preset::Mp3Small);
        let (end, _) = cut(&engine, &source, part, mp3, &idle);
        let JobEnd::Finished { output, .. } = end else {
            panic!("{end:?}");
        };
        assert_eq!(output, tmp.0.join("tone 0m02s-0m03.234s.mp3"));
        let length = media_inspect::inspect_file(&engine, &output)
            .unwrap()
            .duration_seconds
            .unwrap();
        assert!((length - 1.234).abs() < 0.06, "{length}");

        // A fast cut of PCM audio starts within a packet of the request.
        let part = Part {
            start_ms: 1_500,
            end_ms: 2_500,
        };
        let (end, updates) = cut(&engine, &source, part, CutMode::Fast, &idle);
        assert!(matches!(end, JobEnd::Finished { .. }), "{end:?}");
        let Some(&JobUpdate::CutAt { start_ms, end_ms }) = updates.last() else {
            panic!("{updates:?}");
        };
        assert!((1_450..=1_500).contains(&start_ms), "{start_ms}");
        assert!((2_480..=2_530).contains(&end_ms), "{end_ms}");
    }

    #[test]
    fn parts_outside_the_file_and_cancelled_cuts_leave_nothing() {
        let Some(engine) = engine() else {
            return;
        };
        let tmp = TempDir::new("cut-refused");
        let source = tmp.0.join("short.m4a");
        tone(&engine, &source, 2, 44_100, M4A);
        let idle = AtomicBool::new(false);
        let late = Part {
            start_ms: 1_000,
            end_ms: 2_500,
        };
        let (end, updates) = cut(&engine, &source, late, CutMode::Fast, &idle);
        let JobEnd::Failed { message, cleaned } = end else {
            panic!("{end:?}");
        };
        assert!(message.contains("goes past the end"), "{message}");
        assert!(cleaned);
        assert!(updates.is_empty(), "nothing ran: {updates:?}");
        let copy = CutMode::Accurate(Preset::M4aCopy);
        let part = Part {
            start_ms: 0,
            end_ms: 1_000,
        };
        let (end, _) = cut(&engine, &source, part, copy, &idle);
        assert!(matches!(end, JobEnd::Failed { .. }), "{end:?}");

        let stopped = AtomicBool::new(true);
        let (end, _) = cut(&engine, &source, part, CutMode::Fast, &stopped);
        assert_eq!(end, JobEnd::Cancelled { cleaned: true });
        let (end, _) = cut(
            &engine,
            &tmp.0.join("short.ogg"),
            part,
            CutMode::Fast,
            &idle,
        );
        assert!(matches!(end, JobEnd::Failed { .. }), "{end:?}");
        assert_eq!(names(&tmp.0), ["short.m4a"]);
    }
}
