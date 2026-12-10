//! Runs one video conversion from start to finish (#23), as `convert_job::run_job` does for
//! audio: it probes the source, plans the conversion (`video_convert`), reserves a temporary
//! output in the source's folder, runs FFmpeg with progress and cancellation, checks the
//! result with FFprobe and only then publishes it under a free `.mp4` name. Any failure or
//! cancellation removes the temporary output. The source is only ever read.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::convert_job::{self, CancelWatch, JobEnd, JobUpdate};
use crate::engine_locator::Engine;
use crate::engine_process::{self, Limits, Watch};
use crate::free_space;
use crate::media_convert::ProgressParser;
use crate::media_inspect;
use crate::output_file::{PublishError, ReservedOutput};
use crate::output_path::OutputPlanner;
use crate::video_convert::{self, VideoPreset};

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
    let plan = match video_convert::plan(&info, preset, source_len) {
        Ok(plan) => plan,
        Err(error) => return stop(error.to_string()),
    };
    if cancelled() {
        return JobEnd::Cancelled { cleaned: true };
    }
    let Some(dir) = source.parent() else {
        return stop("The source file has no folder.".into());
    };
    if let Err(message) =
        free_space::check(dir, video_convert::size_estimate(&plan, &info, source_len))
    {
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
    let args = match video_convert::ffmpeg_args(&plan, source, reserved.temp_path()) {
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
                video_convert::validate_output(&plan, &info, &output)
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
}
