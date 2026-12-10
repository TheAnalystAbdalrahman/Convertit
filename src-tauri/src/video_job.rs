//! Runs one video conversion from start to finish (#23), as `convert_job::run_job` does for
//! audio: it probes the source, plans the conversion (`video_convert`), reserves a temporary
//! output in the source's folder, runs FFmpeg with progress and cancellation, checks the
//! result with FFprobe and only then publishes it under a free `.mp4` name. Any failure or
//! cancellation removes the temporary output. The source is only ever read.
//!
//! A burn-in (#132, docs/architecture/subtitles.md section 8) is the same conversion with
//! subtitles drawn into the picture (`subtitle_burn`). An external subtitle file is read
//! here, in whatever encoding it has, and FFmpeg is given a UTF-8 copy reserved next to the
//! output, which is removed when the job ends. The copy is recorded in the job history's
//! ledger while it exists, so one a crash leaves behind is removed at the next launch.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::convert_job::{self, CancelWatch, JobEnd, JobUpdate};
use crate::engine_locator::Engine;
use crate::engine_process::{self, Limits, Watch};
use crate::free_space;
use crate::job_history::Ledger;
use crate::job_store::Partial;
use crate::media_convert::ProgressParser;
use crate::media_inspect;
use crate::output_file::{PublishError, ReservedOutput};
use crate::output_path::OutputPlanner;
use crate::subtitle_burn::{self, BurnPlan, BurnSource, Burned};
use crate::subtitle_text;
use crate::video_convert::{self, Picture, VideoPreset};

/// Long films take a while to encode in software; anything longer is stuck.
const VIDEO_LIMITS: Limits = Limits {
    timeout: Duration::from_secs(12 * 60 * 60),
    // `-progress` writes about 300 bytes twice a second: some 2 MB an hour.
    max_stdout: 64 * 1024 * 1024,
    max_stderr: 256 * 1024,
};

/// FFmpeg's lines when Windows has no Media Foundation, or no H.264 encoder in it.
const NO_ENCODER: [&str; 4] = [
    "DLL mfplat.dll failed to open",
    "could not initialize MediaFoundation",
    "could not find any MFT for the given media type",
    "could not create MFT",
];

/// Feeds FFmpeg's progress output to the parser and reports cancellation.
struct VideoWatch<'a> {
    parser: ProgressParser,
    cancel: &'a AtomicBool,
    report: &'a mut dyn FnMut(JobUpdate),
}

impl Watch for VideoWatch<'_> {
    fn stdout(&mut self, new: &[u8]) {
        for progress in self.parser.feed(new) {
            (self.report)(JobUpdate::Progress(progress));
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
}

/// Subtitles to burn into the picture.
#[derive(Clone, Copy)]
pub struct Burn<'a> {
    pub source: BurnSource,
    /// The external `.srt` or `.ass` file, for `BurnSource::File`.
    pub file: Option<&'a Path>,
    /// The Windows code page to read that file in when it is neither UTF-8 nor UTF-16.
    pub code_page: u32,
    /// Where the UTF-8 copy of that file is recorded while it exists.
    pub ledger: &'a dyn Ledger,
}

/// The UTF-8 copy of an external subtitle file. Dropping it removes the file and, once it
/// is gone, its record in the ledger.
struct Copy<'a> {
    file: Option<ReservedOutput>,
    partial: Partial,
    ledger: &'a dyn Ledger,
}

impl Copy<'_> {
    fn path(&self) -> Option<&Path> {
        self.file.as_ref().map(ReservedOutput::temp_path)
    }
}

impl Drop for Copy<'_> {
    fn drop(&mut self) {
        // A copy that cannot be removed now stays recorded and goes at the next launch.
        if let Some(file) = self.file.take()
            && file.discard().is_ok()
        {
            self.ledger.forget(&self.partial);
        }
    }
}

/// Reserves the copy in `dir`, records it, keeps it and writes `text` into it.
fn make_copy<'a>(dir: &Path, text: &str, ledger: &'a dyn Ledger) -> Result<Copy<'a>, String> {
    let file = ReservedOutput::create(dir).map_err(|error| {
        format!("The subtitles could not be prepared next to the video. {error}")
    })?;
    let partial = Partial::reserved(&file);
    // Not yet recorded, so not yet kept: dropping it removes it.
    ledger
        .record(&partial)
        .map_err(|error| format!("The subtitles could not be prepared. {error}"))?;
    let mut copy = Copy {
        file: Some(file),
        partial,
        ledger,
    };
    let file = copy.file.as_mut().expect("just set");
    file.keep()
        .map_err(|error| format!("The subtitles could not be prepared. {error}"))?;
    write_copy(file, text)
        .map_err(|error| format!("The subtitles could not be prepared. {error}"))?;
    Ok(copy)
}

/// Converts `source` to MP4 with `preset`. Setting `cancel` stops the job at the next step,
/// including while FFprobe or FFmpeg runs, and FFmpeg within its poll interval; a job
/// cancelled before it ends always ends as cancelled. `reserved` and `report` work as in
/// `convert_job::run_job`. A finished job's note lists the streams the output does not carry.
pub fn run_video(
    engine: &Engine,
    source: &Path,
    preset: VideoPreset,
    cancel: &AtomicBool,
    reserved: &mut dyn FnMut(&ReservedOutput) -> Result<(), String>,
    report: &mut dyn FnMut(JobUpdate),
) -> JobEnd {
    convert(engine, source, preset, None, cancel, reserved, report)
}

/// Converts `source` as `run_video` does, with `burn`'s subtitles drawn into the picture.
pub fn run_burn(
    engine: &Engine,
    source: &Path,
    preset: VideoPreset,
    burn: Burn<'_>,
    cancel: &AtomicBool,
    reserved: &mut dyn FnMut(&ReservedOutput) -> Result<(), String>,
    report: &mut dyn FnMut(JobUpdate),
) -> JobEnd {
    convert(engine, source, preset, Some(burn), cancel, reserved, report)
}

/// The text of an external subtitle file, read in its own encoding.
fn read_subtitles(path: &Path, code_page: u32) -> Result<String, String> {
    // The choices are Windows-1250 to 1258 and Windows' own code page.
    if !subtitle_text::CODE_PAGES.contains(&code_page)
        && code_page != subtitle_text::ansi_code_page()
    {
        return Err(format!(
            "Windows-{code_page} is not one of the encodings Convertit reads."
        ));
    }
    let unreadable = |error: io::Error| format!("The subtitle file could not be read. {error}");
    let length = fs::metadata(path).map_err(unreadable)?.len();
    if length > subtitle_text::MAX_SUBTITLE_BYTES as u64 {
        return Err(subtitle_text::DecodeError::TooLarge.to_string());
    }
    let bytes = fs::read(path).map_err(unreadable)?;
    subtitle_text::decode(&bytes, code_page)
        .map(|(text, _)| text)
        .map_err(|error| error.to_string())
}

/// Writes `text` into the reserved copy, which already exists and is kept.
fn write_copy(copy: &ReservedOutput, text: &str) -> io::Result<()> {
    use std::io::Write;
    // The reservation created the file; it is opened, never created or replaced.
    let mut file = fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(copy.temp_path())?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

// One argument per piece of the job, as in run_job.
#[allow(clippy::too_many_arguments)]
fn convert(
    engine: &Engine,
    source: &Path,
    preset: VideoPreset,
    burn: Option<Burn<'_>>,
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
    let planned = match burn {
        Some(burn) => subtitle_burn::plan_burn(&info, preset, source_len, burn.source)
            .map_err(|error| error.to_string()),
        None => video_convert::plan(&info, preset, source_len)
            .map(|video| BurnPlan {
                video,
                subtitles: Burned::Text { ordinal: None },
            })
            .map_err(|error| error.to_string()),
    };
    let burn_plan = match planned {
        Ok(plan) => plan,
        Err(message) => return stop(message),
    };
    let plan = &burn_plan.video;
    // An external file is read before anything is written, so a bad file fails at once.
    let text = match burn {
        Some(Burn {
            source: BurnSource::File,
            file,
            code_page,
            ..
        }) => match file {
            Some(file) => match read_subtitles(file, code_page) {
                Ok(text) => Some(text),
                Err(message) => return stop(message),
            },
            None => return stop(subtitle_burn::BurnError::NoFile.to_string()),
        },
        _ => None,
    };
    if cancelled() {
        return JobEnd::Cancelled { cleaned: true };
    }
    let Some(dir) = source.parent() else {
        return stop("The source file has no folder.".into());
    };
    let copy_bytes = text.as_ref().map_or(0, |text| text.len() as u64);
    if let Err(message) = free_space::check(
        dir,
        video_convert::size_estimate(plan, &info, source_len)
            .map(|bytes| bytes.saturating_add(copy_bytes)),
    ) {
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
        return convert_job::discard(reservation, cancel, message);
    }
    if let Err(error) = reservation.keep() {
        return convert_job::discard(reservation, cancel, not_created(error));
    }
    let reserved = reservation;
    // The UTF-8 copy of an external file, removed when this function returns, whatever
    // happens.
    let copy = match (&text, burn) {
        (Some(text), Some(burn)) => match make_copy(dir, text, burn.ledger) {
            Ok(copy) => Some(copy),
            Err(message) => return convert_job::discard(reserved, cancel, message),
        },
        _ => None,
    };
    let picture = match burn {
        Some(_) => {
            match subtitle_burn::picture(&burn_plan, source, copy.as_ref().and_then(Copy::path)) {
                Ok(picture) => picture,
                Err(error) => return convert_job::discard(reserved, cancel, error.to_string()),
            }
        }
        None => Picture::Scaled,
    };
    let args = match video_convert::ffmpeg_args_with(plan, source, reserved.temp_path(), &picture) {
        Ok(args) => args,
        Err(error) => return convert_job::discard(reserved, cancel, error.to_string()),
    };

    report(JobUpdate::Started { track: plan.video });
    let mut watch = VideoWatch {
        parser: ProgressParser::new(info.duration_seconds),
        cancel,
        report,
    };
    let run =
        engine_process::run_engine_watched(&engine.ffmpeg(), &args, &VIDEO_LIMITS, &mut watch);
    let report = watch.report;
    match run {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            return convert_job::discard(reserved, cancel, video_failure(&output.stderr));
        }
        Err(error) => return convert_job::discard(reserved, cancel, error.to_string()),
    }

    if cancelled() {
        return convert_job::discard(reserved, cancel, String::new());
    }
    report(JobUpdate::Validating);
    let checked =
        media_inspect::inspect_file_watched(engine, reserved.temp_path(), &mut CancelWatch(cancel))
            .and_then(|output| {
                video_convert::validate_output(plan, &info, &output)
                    .map_err(|error| error.to_string())
            });
    if let Err(message) = checked {
        return convert_job::discard(reserved, cancel, message);
    }
    if cancelled() {
        return convert_job::discard(reserved, cancel, String::new());
    }

    let temp = reserved.temp_path().to_path_buf();
    // The checked result's size, before publication can be affected by anything else.
    let larger = matches!(
        (fs::metadata(&temp).map(|metadata| metadata.len()), source_len),
        (Ok(made), Some(original)) if made > original
    );
    let mut planner = OutputPlanner::new(dir, convert_job::existing_names(dir));
    let candidates = std::iter::from_fn(|| planner.plan(source, "mp4").ok());
    match reserved.publish_first_free(candidates) {
        Ok(output) => JobEnd::Finished {
            output,
            larger,
            note: video_convert::dropped_note(&plan.dropped),
        },
        // As in `run_job`: after these two errors the reserved file cannot be proven to be
        // Convertit's own, so it stays.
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

/// Why FFmpeg failed: a missing Windows encoder in words the user can act on, otherwise
/// FFmpeg's own last error line, as for audio.
fn video_failure(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    if text
        .lines()
        .any(|line| NO_ENCODER.iter().any(|marker| line.contains(marker)))
    {
        return "Windows' H.264 video encoder is not available on this PC. On Windows N \
                editions, install Microsoft's Media Feature Pack, then convert again."
            .into();
    }
    convert_job::engine_failure(stderr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine_locator;
    use crate::media_probe::MediaInfo;
    use crate::video_convert::{Quality, SizeCap};
    use sha2::{Digest, Sha256};
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::Instant;

    const BALANCED: VideoPreset = VideoPreset {
        video: Quality::Balanced,
        max_size: None,
    };

    #[test]
    fn a_missing_windows_encoder_is_named() {
        let missing = b"[h264_mf @ 0000] could not find any MFT for the given media type\n\
            [vost#0:0/h264_mf @ 0000] Error while opening encoder - maybe incorrect parameters\n";
        assert!(video_failure(missing).contains("Media Feature Pack"));
        let other = b"[out#0/mp4 @ 0000] Error writing trailer: Invalid argument\n";
        assert_eq!(
            video_failure(other),
            "The conversion failed: [out#0/mp4 @ 0000] Error writing trailer: Invalid argument"
        );
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "convertit-video-{name}-{}-{}",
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

    /// The verified engine, when `CONVERTIT_ENGINE_DIR` is set.
    fn engine() -> Option<Engine> {
        let Some(dir) = std::env::var_os(engine_locator::ENGINE_DIR_VAR) else {
            eprintln!("skipped: CONVERTIT_ENGINE_DIR is not set");
            return None;
        };
        let candidates = engine_locator::candidate_dirs(|| None, Some(dir)).unwrap();
        let (version, pins) = engine_locator::pins().unwrap();
        Some(engine_locator::locate_in(&candidates, &version, &pins).unwrap())
    }

    fn ffmpeg(engine: &Engine, args: &[&str], output: &Path) {
        let status = Command::new(engine.ffmpeg())
            .args(["-hide_banner", "-v", "error", "-nostdin"])
            .args(args)
            .arg(output)
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    }

    fn sha256(path: &Path) -> Vec<u8> {
        Sha256::digest(fs::read(path).unwrap()).to_vec()
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn probe(engine: &Engine, path: &Path) -> MediaInfo {
        media_inspect::inspect_file_watched(engine, path, &mut CancelWatch(&AtomicBool::new(false)))
            .unwrap()
    }

    /// The number of video frames in `path`, counted by FFprobe.
    fn frames(engine: &Engine, path: &Path) -> u32 {
        let output = Command::new(engine.ffprobe())
            .args(["-v", "error", "-select_streams", "v:0", "-count_packets"])
            .args(["-show_entries", "stream=nb_read_packets", "-of", "csv=p=0"])
            .arg(path)
            .output()
            .unwrap();
        String::from_utf8(output.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    fn convert(engine: &Engine, source: &Path, preset: VideoPreset) -> (JobEnd, Vec<JobUpdate>) {
        let mut updates = Vec::new();
        let end = run_video(
            engine,
            source,
            preset,
            &AtomicBool::new(false),
            &mut |_| Ok(()),
            &mut |update| updates.push(update),
        );
        (end, updates)
    }

    fn finished(end: JobEnd) -> (PathBuf, bool, Option<String>) {
        match end {
            JobEnd::Finished {
                output,
                larger,
                note,
            } => (output, larger, note),
            other => panic!("{other:?}"),
        }
    }

    /// Matroska with VP8 at odd sides, Opus and Vorbis, and two subtitle tracks
    /// (fixtures/video/make_fixtures.py): the sides are rounded down to even, both audio
    /// tracks become AAC, and the subtitles are dropped with a notice.
    #[test]
    fn converts_matroska_with_odd_sides_and_two_audio_tracks() {
        let Some(engine) = engine() else { return };
        let tmp = TempDir::new("mkv");
        let source = tmp.0.join("tracks ü 音.mkv");
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/video");
        fs::copy(fixtures.join("tracks.mkv"), &source).unwrap();
        let before = sha256(&source);

        let (end, updates) = convert(&engine, &source, BALANCED);
        let (output, _, note) = finished(end);
        assert_eq!(output, tmp.0.join("tracks ü 音.mp4"));
        assert_eq!(
            note.as_deref(),
            Some("Not carried over: 2 subtitle tracks (SUBRIP, ASS).")
        );
        assert!(updates.contains(&JobUpdate::Started { track: 0 }));
        assert!(updates.contains(&JobUpdate::Validating));
        let made = probe(&engine, &output);
        let codecs: Vec<_> = made.streams.iter().map(|s| s.codec.as_deref()).collect();
        assert_eq!(codecs, [Some("h264"), Some("aac"), Some("aac")]);
        let picture = &made.streams[0].details;
        assert_eq!((picture.width, picture.height), (Some(64), Some(36)));
        assert_eq!(sha256(&source), before);
        assert_eq!(names(&tmp.0), ["tracks ü 音.mkv", "tracks ü 音.mp4"]);
    }

    /// Matroska whose subtitles outlast the video: the file runs to the last cue, but the
    /// output is checked against the video's own tagged length, so it passes.
    #[test]
    fn converts_matroska_whose_subtitles_outlast_the_video() {
        let Some(engine) = engine() else { return };
        let tmp = TempDir::new("outlast");
        let cues = tmp.0.join("cues.srt");
        fs::write(&cues, "1\r\n00:00:01,000 --> 00:00:04,000\r\nLate\r\n").unwrap();
        let source = tmp.0.join("late.mkv");
        #[rustfmt::skip]
        let args = [
            "-f", "lavfi", "-i", "color=c=black:s=64x36:r=25:d=2",
            "-f", "lavfi", "-i", "sine=f=440:d=2", "-i", cues.to_str().unwrap(),
            "-map", "0", "-map", "1", "-map", "2",
            "-c:v", "mpeg4", "-c:a", "aac", "-c:s", "subrip", "-f", "matroska",
        ];
        ffmpeg(&engine, &args, &source);
        let info = probe(&engine, &source);
        assert!(info.duration_seconds.unwrap() > 3.9);
        assert_eq!(info.streams[0].tagged_duration_seconds, Some(2.0));

        let (end, _) = convert(&engine, &source, BALANCED);
        let (output, _, note) = finished(end);
        assert_eq!(
            note.as_deref(),
            Some("Not carried over: 1 subtitle track (SUBRIP).")
        );
        let length = probe(&engine, &output).streams[0].duration_seconds.unwrap();
        assert!((length - 2.0).abs() < 0.1, "{length}");
    }

    /// A turned MOV with AAC and MP3 tracks and a timecode: upright output at the cap,
    /// both tracks copied, and the timecode dropped with a notice.
    #[test]
    fn stands_a_turned_video_upright_and_copies_its_audio() {
        let Some(engine) = engine() else { return };
        let tmp = TempDir::new("mov");
        let plain = tmp.0.join("plain.mov");
        #[rustfmt::skip]
        let args = [
            "-f", "lavfi", "-i", "testsrc2=s=1280x720:r=30:d=3", "-f", "lavfi", "-i",
            "sine=d=3:sample_rate=48000", "-f", "lavfi", "-i",
            "sine=f=600:d=3:sample_rate=44100", "-map", "0", "-map", "1", "-map", "2", "-c:v",
            "mpeg4", "-q:v", "3", "-c:a:0", "aac", "-c:a:1", "libmp3lame", "-timecode",
            "01:00:00:00", "-f", "mov",
        ];
        ffmpeg(&engine, &args, &plain);
        let source = tmp.0.join("turned.mov");
        let file = format!("file:{}", plain.display());
        #[rustfmt::skip]
        let args = [
            "-display_rotation:v:0", "90", "-i", &file, "-map", "0", "-c", "copy", "-f", "mov",
        ];
        ffmpeg(&engine, &args, &source);
        let preset = VideoPreset {
            video: Quality::Balanced,
            max_size: Some(SizeCap::P480),
        };
        let (output, _, note) = finished(convert(&engine, &source, preset).0);
        assert_eq!(note.as_deref(), Some("Not carried over: 1 data track."));
        let made = probe(&engine, &output);
        let codecs: Vec<_> = made.streams.iter().map(|s| s.codec.as_deref()).collect();
        assert_eq!(codecs, [Some("h264"), Some("aac"), Some("mp3")]);
        let picture = &made.streams[0].details;
        assert_eq!((picture.width, picture.height), (Some(480), Some(852)));
        assert_eq!(
            picture.side_data.as_deref(),
            Some(""),
            "no rotation is left"
        );
    }

    /// Variable frame rate stays variable: a one-second gap keeps every frame, and no frame
    /// is added to fill it. A file without audio gives one without audio.
    #[test]
    fn keeps_a_variable_frame_rate_and_a_silent_file_silent() {
        let Some(engine) = engine() else { return };
        let tmp = TempDir::new("vfr");
        let source = tmp.0.join("gap.mp4");
        #[rustfmt::skip]
        let args = [
            "-f", "lavfi", "-i", "testsrc2=s=320x180:r=30:d=3", "-vf",
            "setpts='(N+if(gte(N,30),30,0))/30/TB'", "-fps_mode", "passthrough", "-c:v",
            "mpeg4", "-f", "mp4",
        ];
        ffmpeg(&engine, &args, &source);
        let (output, _, note) = finished(convert(&engine, &source, BALANCED).0);
        assert_eq!(note, None);
        assert_eq!(frames(&engine, &output), frames(&engine, &source));
        let made = probe(&engine, &output);
        assert_eq!(made.streams.len(), 1);
        let length = made.duration_seconds.unwrap();
        assert!((length - 4.0).abs() < 0.25, "{length}");
    }

    /// A detailed picture at a very low bitrate can only grow at the bitrate floor; the
    /// result is kept and flagged. (A flat colour would not grow: the encoder spends nothing
    /// on it.)
    #[test]
    fn flags_an_output_larger_than_its_source() {
        let Some(engine) = engine() else { return };
        let tmp = TempDir::new("larger");
        let source = tmp.0.join("still.mp4");
        #[rustfmt::skip]
        let args = [
            "-f", "lavfi", "-i", "testsrc2=s=320x240:r=10:d=4", "-c:v", "mpeg4",
            "-q:v", "31", "-f", "mp4",
        ];
        ffmpeg(&engine, &args, &source);
        let smaller = VideoPreset {
            video: Quality::Smaller,
            max_size: None,
        };
        let (output, larger, _) = finished(convert(&engine, &source, smaller).0);
        assert!(larger);
        assert!(fs::metadata(output).unwrap().len() > fs::metadata(&source).unwrap().len());
    }

    /// A file with no video fails before anything is written.
    #[test]
    fn refuses_a_file_without_video() {
        let Some(engine) = engine() else { return };
        let tmp = TempDir::new("audio");
        let source = tmp.0.join("tone.m4a");
        ffmpeg(
            &engine,
            &["-f", "lavfi", "-i", "sine=d=1", "-c:a", "aac", "-f", "ipod"],
            &source,
        );
        let (end, updates) = convert(&engine, &source, BALANCED);
        assert_eq!(
            end,
            JobEnd::Failed {
                message: "This file has no video to convert.".into(),
                cleaned: true
            }
        );
        assert!(updates.is_empty());
        assert_eq!(names(&tmp.0), ["tone.m4a"]);
    }

    /// Cancelling stops FFmpeg within two seconds and removes the partial output.
    #[test]
    fn cancelling_stops_within_two_seconds_and_keeps_nothing() {
        let Some(engine) = engine() else { return };
        let tmp = TempDir::new("cancel");
        let source = tmp.0.join("long.mp4");
        // Two minutes of 720p: encoding takes far longer than the test waits.
        #[rustfmt::skip]
        let args = [
            "-f", "lavfi", "-i", "testsrc2=s=1280x720:r=30:d=120", "-c:v", "mpeg4", "-q:v",
            "5", "-f", "mp4",
        ];
        ffmpeg(&engine, &args, &source);
        let before = sha256(&source);
        let cancel = AtomicBool::new(false);
        let mut asked = None;
        let end = run_video(
            &engine,
            &source,
            BALANCED,
            &cancel,
            &mut |_| Ok(()),
            &mut |update| {
                if matches!(update, JobUpdate::Progress(_)) && asked.is_none() {
                    cancel.store(true, Ordering::SeqCst);
                    asked = Some(Instant::now());
                }
            },
        );
        let waited = asked.expect("FFmpeg reported progress").elapsed();
        assert_eq!(end, JobEnd::Cancelled { cleaned: true });
        assert!(waited < Duration::from_secs(2), "{waited:?}");
        assert_eq!(names(&tmp.0), ["long.mp4"]);
        assert_eq!(sha256(&source), before);
    }

    fn burn(engine: &Engine, source: &Path, burn: Burn<'_>, cancel: &AtomicBool) -> JobEnd {
        run_burn(
            engine,
            source,
            BALANCED,
            burn,
            cancel,
            &mut |_| Ok(()),
            &mut |_| {},
        )
    }

    /// Records what a job keeps in the ledger: (recorded, forgotten) paths.
    #[derive(Default)]
    struct Book(std::sync::Mutex<(Vec<PathBuf>, Vec<PathBuf>)>);

    impl Ledger for Book {
        fn record(&self, partial: &Partial) -> Result<(), String> {
            assert!(partial.path.exists());
            self.0.lock().unwrap().0.push(partial.path.clone());
            Ok(())
        }

        fn forget(&self, partial: &Partial) {
            assert!(!partial.path.exists());
            self.0.lock().unwrap().1.push(partial.path.clone());
        }
    }

    impl Book {
        /// The paths recorded, after checking each was forgotten again.
        fn settled(&self) -> usize {
            let book = self.0.lock().unwrap();
            assert_eq!(book.0, book.1);
            book.0.len()
        }
    }

    static NO_FILE: std::sync::LazyLock<Book> = std::sync::LazyLock::new(Book::default);

    fn track(index: u32) -> Burn<'static> {
        Burn {
            source: BurnSource::Track(index),
            file: None,
            code_page: 0,
            ledger: &*NO_FILE,
        }
    }

    fn file<'a>(path: &'a Path, code_page: u32, ledger: &'a Book) -> Burn<'a> {
        Burn {
            source: BurnSource::File,
            file: Some(path),
            code_page,
            ledger,
        }
    }

    /// The bottom third of the frame at `seconds`, encoded alone as an MPEG-4 picture at
    /// the finest quantizer: its size and SHA-256. A black area is a few bytes; drawn text
    /// or a bar costs far more, and the same pixels give the same bytes.
    fn bottom(engine: &Engine, video: &Path, seconds: f64) -> (u64, String) {
        let tmp = TempDir::new("frame");
        let frame = tmp.0.join("frame.mkv");
        let at = seconds.to_string();
        #[rustfmt::skip]
        let args = [
            "-ss", &at, "-i", video.to_str().unwrap(), "-frames:v", "1", "-an",
            "-vf", "crop=iw:ih/3:0:ih*2/3", "-c:v", "mpeg4", "-q:v", "1",
            "-fflags", "+bitexact", "-flags", "+bitexact", "-f", "matroska",
        ];
        ffmpeg(engine, &args, &frame);
        let output = Command::new(engine.ffprobe())
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_data_hash",
                "SHA256",
            ])
            .args(["-show_entries", "packet=size,data_hash", "-of", "csv=p=0"])
            .arg(&frame)
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        let (size, hash) = text.trim().split_once(',').unwrap();
        (size.parse().unwrap(), hash.to_owned())
    }

    /// Whether something is drawn in the bottom third at `seconds`: that part of the frame
    /// costs a quarter more than it does at `blank`, when nothing is shown. One short word
    /// at this size costs about 1.7 times a black area (441 bytes against 253), and a black
    /// area costs the same at any moment.
    fn drawn(engine: &Engine, video: &Path, seconds: f64, blank: f64) -> bool {
        bottom(engine, video, seconds).0 * 4 > bottom(engine, video, blank).0 * 5
    }

    /// The output's audio codecs and its video stream's length in seconds.
    fn audio_and_length(engine: &Engine, video: &Path) -> (Vec<String>, f64) {
        let made = probe(engine, video);
        let audio = made
            .streams
            .iter()
            .filter(|stream| stream.kind == crate::media_probe::StreamKind::Audio)
            .filter_map(|stream| stream.codec.clone())
            .collect();
        let output = Command::new(engine.ffprobe())
            .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
            .args(["stream=duration", "-of", "csv=p=0"])
            .arg(video)
            .output()
            .unwrap();
        let length = String::from_utf8(output.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        (audio, length)
    }

    fn srt(text: &str, from: &str, to: &str) -> String {
        format!("1\r\n00:00:{from} --> 00:00:{to}\r\n{text}\r\n")
    }

    /// Two SubRip tracks, one shown in the first half and one in the second, in a folder
    /// whose name needs escaping at both filter levels; then external files in Windows-1256
    /// and UTF-16, and the same Arabic word with its letters kept apart.
    #[test]
    fn burns_the_chosen_text_track_or_file_through_an_awkward_path() {
        let Some(engine) = engine() else { return };
        let tmp = TempDir::new("burn-text");
        let dir = tmp.0.join("فيلم's [1], v2; final");
        fs::create_dir(&dir).unwrap();
        let first = dir.join("first.srt");
        let second = dir.join("second.srt");
        fs::write(&first, srt("FIRST HALF", "00,000", "01,500")).unwrap();
        fs::write(&second, srt("SECOND HALF", "01,500", "03,000")).unwrap();
        let source = dir.join("clip.mkv");
        #[rustfmt::skip]
        let args = [
            "-f", "lavfi", "-i", "color=c=black:s=320x180:r=25:d=3",
            "-f", "lavfi", "-i", "sine=f=440:d=3",
            "-i", first.to_str().unwrap(), "-i", second.to_str().unwrap(),
            "-map", "0", "-map", "1", "-map", "2", "-map", "3",
            "-c:v", "mpeg4", "-c:a", "aac", "-c:s", "subrip", "-f", "matroska",
        ];
        ffmpeg(&engine, &args, &source);
        let before = sha256(&source);
        let no = AtomicBool::new(false);

        // Stream 2 is the first subtitle track, so si=0; stream 3 is si=1. Each output shows
        // its own track's half only.
        for (index, shown, hidden) in [(2, 0.7, 2.2), (3, 2.2, 0.7)] {
            let (output, _, note) = finished(burn(&engine, &source, track(index), &no));
            assert!(drawn(&engine, &output, shown, hidden), "track {index}");
            let (audio, length) = audio_and_length(&engine, &output);
            assert_eq!(audio, ["aac"]);
            assert!((length - 3.0).abs() < 0.1, "{length}");
            assert_eq!(
                note.as_deref(),
                Some("Not carried over: 1 subtitle track (SUBRIP).")
            );
        }

        // مرحبا in Windows-1256, in UTF-16LE without a mark, and in UTF-8 with a zero-width
        // non-joiner between its letters.
        let word = "مرحبا";
        let windows = dir.join("windows-1256.srt");
        let mut bytes = srt("", "00,500", "03,000").into_bytes();
        bytes.truncate(bytes.len() - 2);
        bytes.extend([0xE3, 0xD1, 0xCD, 0xC8, 0xC7, b'\r', b'\n']);
        fs::write(&windows, bytes).unwrap();
        let utf16 = dir.join("utf-16.srt");
        let text = srt(word, "00,500", "03,000");
        fs::write(
            &utf16,
            text.encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let apart = dir.join("apart.srt");
        let letters: Vec<String> = word.chars().map(String::from).collect();
        fs::write(&apart, srt(&letters.join("\u{200C}"), "00,500", "03,000")).unwrap();

        let mut frames = Vec::new();
        let book = Book::default();
        for (subtitles, code_page) in [(&windows, 1256), (&utf16, 1256), (&apart, 1256)] {
            let (output, _, note) = finished(burn(
                &engine,
                &source,
                file(subtitles, code_page, &book),
                &no,
            ));
            assert!(drawn(&engine, &output, 1.0, 0.2), "{subtitles:?}");
            assert_eq!(
                note.as_deref(),
                Some("Not carried over: 2 subtitle tracks (SUBRIP).")
            );
            frames.push(bottom(&engine, &output, 1.0).1);
        }
        // The same word read from either encoding draws the same picture; with its letters
        // kept apart it does not, so the joined word was shaped. The two copies are the same
        // UTF-8 text, so the frames differ only if one encoder run differs from another: a
        // false failure, never a false pass.
        // Each UTF-8 copy was recorded while it existed, then removed and forgotten.
        assert_eq!(book.settled(), 3);
        assert_eq!(frames[0], frames[1]);
        assert_ne!(frames[0], frames[2]);

        assert_eq!(sha256(&source), before);
        // Only the outputs were added: each UTF-8 copy is gone.
        let mut expected = vec![
            "apart.srt",
            "clip (1).mp4",
            "clip (2).mp4",
            "clip (3).mp4",
            "clip (4).mp4",
            "clip.mkv",
            "clip.mp4",
            "first.srt",
            "second.srt",
            "utf-16.srt",
            "windows-1256.srt",
        ];
        expected.sort();
        assert_eq!(names(&dir), expected);
    }

    /// A Blu-ray picture track (fixtures/video/make_picture_fixture.py) is overlaid; its
    /// second bar runs past the end of the video, which keeps its own length and its audio.
    #[test]
    fn overlays_a_picture_track_and_keeps_the_video_length() {
        let Some(engine) = engine() else { return };
        let tmp = TempDir::new("burn-picture");
        let source = tmp.0.join("picture.mkv");
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/video");
        fs::copy(fixtures.join("picture.mkv"), &source).unwrap();
        let no = AtomicBool::new(false);
        let (output, _, note) = finished(burn(&engine, &source, track(2), &no));
        assert_eq!(note, None);
        // Against the blank start: the bar shows, goes, and shows again until the end.
        for (seconds, shown) in [(1.0, true), (2.0, false), (2.8, true)] {
            assert_eq!(drawn(&engine, &output, seconds, 0.2), shown, "{seconds}");
        }
        let (audio, length) = audio_and_length(&engine, &output);
        assert_eq!(audio, ["aac"]);
        assert!((length - 3.0).abs() < 0.1, "{length}");
        assert_eq!(names(&tmp.0), ["picture.mkv", "picture.mp4"]);
    }

    /// A file in an encoding Convertit does not offer, one that cannot be read, and none
    /// at all are refused before anything is written.
    #[test]
    fn refuses_a_subtitle_file_it_cannot_read() {
        let Some(engine) = engine() else { return };
        let tmp = TempDir::new("burn-refused");
        let source = tmp.0.join("clip.mkv");
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/video");
        fs::copy(fixtures.join("picture.mkv"), &source).unwrap();
        let subtitles = tmp.0.join("cues.srt");
        fs::write(
            &subtitles,
            b"1\r\n00:00:00,000 --> 00:00:01,000\r\ncaf\xE9\r\n",
        )
        .unwrap();
        let no = AtomicBool::new(false);
        let book = Book::default();
        let failed = |end: JobEnd| match end {
            JobEnd::Failed { message, cleaned } => {
                assert!(cleaned);
                message
            }
            other => panic!("{other:?}"),
        };
        let other_page = failed(burn(&engine, &source, file(&subtitles, 932, &book), &no));
        if other_page != "Windows-932 is not one of the encodings Convertit reads." {
            // Windows' own code page is offered too, so 932 is read on a Japanese system.
            assert_eq!(subtitle_text::ansi_code_page(), 932);
        }
        let missing = tmp.0.join("missing.srt");
        assert!(
            failed(burn(&engine, &source, file(&missing, 1252, &book), &no))
                .starts_with("The subtitle file could not be read.")
        );
        let none = Burn {
            source: BurnSource::File,
            file: None,
            code_page: 1252,
            ledger: &book,
        };
        assert_eq!(
            failed(burn(&engine, &source, none, &no)),
            "Choose a subtitle file to burn in."
        );
        assert_eq!(names(&tmp.0), ["clip.mkv", "cues.srt"]);
        assert_eq!(book.settled(), 0);
    }

    /// Cancelling a burn-in from a file removes both the output and the UTF-8 copy.
    #[test]
    fn cancelling_a_burn_in_keeps_neither_the_output_nor_the_copy() {
        let Some(engine) = engine() else { return };
        let tmp = TempDir::new("burn-cancel");
        let source = tmp.0.join("long.mp4");
        #[rustfmt::skip]
        let args = [
            "-f", "lavfi", "-i", "testsrc2=s=1280x720:r=30:d=120", "-c:v", "mpeg4", "-q:v",
            "5", "-f", "mp4",
        ];
        ffmpeg(&engine, &args, &source);
        let subtitles = tmp.0.join("cues.srt");
        fs::write(&subtitles, srt("Hello", "00,000", "59,000")).unwrap();
        let cancel = AtomicBool::new(false);
        let book = Book::default();
        let end = run_burn(
            &engine,
            &source,
            BALANCED,
            file(&subtitles, 1252, &book),
            &cancel,
            &mut |_| Ok(()),
            &mut |update| {
                if matches!(update, JobUpdate::Progress(_)) {
                    cancel.store(true, Ordering::SeqCst);
                }
            },
        );
        assert_eq!(end, JobEnd::Cancelled { cleaned: true });
        assert_eq!(names(&tmp.0), ["cues.srt", "long.mp4"]);
        assert_eq!(book.settled(), 1);
    }
}
