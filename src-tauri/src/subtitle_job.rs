//! Saves one subtitle track of a video as a text file next to it (#132,
//! docs/architecture/subtitles.md section 7). Like `video_job`, it probes the source, plans
//! the output (`subtitle_extract`), reserves a temporary file in the source's folder, runs
//! FFmpeg with cancellation, checks the result with FFprobe and only then publishes it under
//! a free name. The check compares every cue with the source track's. Any failure or
//! cancellation removes the temporary file. The source is only ever read.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::convert_job::{self, CancelWatch, JobEnd, JobUpdate};
use crate::engine_locator::Engine;
use crate::engine_process::{self, Limits};
use crate::free_space;
use crate::media_inspect;
use crate::media_probe::{MediaInfo, StreamKind};
use crate::output_file::{PublishError, ReservedOutput};
use crate::output_path::OutputPlanner;
use crate::subtitle_extract::{self, Cue, ExtractError, ExtractPlan, TextFormat};

/// Listing a track's cues reads the whole file, which for a long film on a slow disk takes
/// minutes. A film's few thousand cues print well under a megabyte.
const CUE_LIMITS: Limits = Limits {
    timeout: Duration::from_secs(60 * 60),
    max_stdout: 32 * 1024 * 1024,
    max_stderr: 256 * 1024,
};

/// Extracting reads the whole file too, and prints nothing but errors.
const EXTRACT_LIMITS: Limits = Limits {
    timeout: Duration::from_secs(60 * 60),
    max_stdout: 64 * 1024,
    max_stderr: 256 * 1024,
};

/// SubRip and WebVTT add a timing line of about 40 bytes to each cue's text.
const BYTES_PER_CUE: u64 = 64;

/// What the result says beside the saved file, if anything.
fn note(plan: &ExtractPlan, has_fonts: bool) -> Option<String> {
    let mut notes = Vec::new();
    if plan.converted {
        notes.push(
            "MP4 subtitles were saved as SubRip, which keeps their text and timing but not \
             their styling.",
        );
    }
    if has_fonts && plan.format == TextFormat::Ass {
        notes.push(
            "The fonts stored in the video were not saved with the subtitles; players use \
             installed fonts instead.",
        );
    }
    (!notes.is_empty()).then(|| notes.join(" "))
}

/// The cues of stream `index` of `path`, or of its first subtitle stream, as FFprobe lists
/// them.
fn read_cues(
    engine: &Engine,
    path: &Path,
    index: Option<u32>,
    cancel: &AtomicBool,
) -> Result<Vec<Cue>, String> {
    let args = subtitle_extract::cue_args(path, index).map_err(|error| error.to_string())?;
    let run = engine_process::run_engine_watched(
        &engine.ffprobe(),
        &args,
        &CUE_LIMITS,
        &mut CancelWatch(cancel),
    )
    .map_err(|error| error.to_string())?;
    if !run.status.success() {
        return Err(subtitle_extract::CheckError::UnreadableCues.to_string());
    }
    subtitle_extract::parse_cues(&run.stdout).map_err(|error| error.to_string())
}

/// Saves subtitle stream `index` of `source` as text. Setting `cancel` stops the job at the
/// next step, including while FFprobe or FFmpeg runs; a job cancelled before it ends always
/// ends as cancelled. `reserved` and `report` work as in `convert_job::run_job`.
pub fn run_extract(
    engine: &Engine,
    source: &Path,
    index: u32,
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
    let info = match media_inspect::inspect_file_watched(engine, source, &mut CancelWatch(cancel)) {
        Ok(info) => info,
        Err(message) => return stop(message),
    };
    let plan = match subtitle_extract::plan_extract(&info, index) {
        Ok(plan) => plan,
        Err(error) => return stop(error.to_string()),
    };
    let has_fonts = has_fonts(&info);
    report(JobUpdate::Started { track: index });
    let source_cues = match read_cues(engine, source, Some(index), cancel) {
        Ok(cues) => cues,
        Err(message) => return stop(message),
    };
    let expected = subtitle_extract::expected_cues(&plan, &source_cues);
    if expected.is_empty() {
        return stop(ExtractError::NoCues.to_string());
    }
    let needed = expected
        .iter()
        .map(|cue| cue.size.saturating_add(BYTES_PER_CUE))
        .fold(64 * 1024, u64::saturating_add);
    if cancelled() {
        return JobEnd::Cancelled { cleaned: true };
    }
    let Some(dir) = source.parent() else {
        return stop("The source file has no folder.".into());
    };
    if let Err(message) = free_space::check(dir, Some(needed)) {
        return stop(message);
    }
    let not_created = |error: PublishError| {
        format!("The subtitles could not be saved next to the video. {error}")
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
    let args = match subtitle_extract::ffmpeg_args(&plan, source, reserved.temp_path()) {
        Ok(args) => args,
        Err(error) => return convert_job::discard(reserved, cancel, error.to_string()),
    };
    let run = engine_process::run_engine_watched(
        &engine.ffmpeg(),
        &args,
        &EXTRACT_LIMITS,
        &mut CancelWatch(cancel),
    );
    match run {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            let message = convert_job::engine_failure(&output.stderr);
            return convert_job::discard(reserved, cancel, message);
        }
        Err(error) => return convert_job::discard(reserved, cancel, error.to_string()),
    }

    if cancelled() {
        return convert_job::discard(reserved, cancel, String::new());
    }
    report(JobUpdate::Validating);
    let temp = reserved.temp_path().to_path_buf();
    let checked = media_inspect::inspect_file_watched(engine, &temp, &mut CancelWatch(cancel))
        .and_then(|output| {
            subtitle_extract::check_output(&plan, &output).map_err(|error| error.to_string())
        })
        .and_then(|()| read_cues(engine, &temp, None, cancel))
        .and_then(|saved| {
            subtitle_extract::check_cues(&plan, &source_cues, &saved)
                .map_err(|error| error.to_string())
        })
        .and_then(|()| {
            let bytes = fs::read(&temp).map_err(|error| error.to_string())?;
            subtitle_extract::check_text(&bytes).map_err(|error| error.to_string())
        });
    if let Err(message) = checked {
        return convert_job::discard(reserved, cancel, message);
    }
    if cancelled() {
        return convert_job::discard(reserved, cancel, String::new());
    }

    let mut planner = OutputPlanner::new(dir, convert_job::existing_names(dir));
    let candidates =
        std::iter::from_fn(|| subtitle_extract::output_name(&mut planner, &plan, source).ok());
    match reserved.publish_first_free(candidates) {
        Ok(output) => JobEnd::Finished {
            output,
            larger: false,
            note: note(&plan, has_fonts),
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

/// Whether the file stores fonts. FFmpeg reads Matroska's TrueType and OpenType font
/// attachments as `ttf` and `otf`, newer font types with no codec, and any other file as
/// `bin_data`; cover pictures are video streams, not attachments.
fn has_fonts(info: &MediaInfo) -> bool {
    info.streams.iter().any(|stream| {
        stream.kind == StreamKind::Attachment
            && matches!(stream.codec.as_deref(), None | Some("ttf" | "otf"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine_locator;
    use crate::media_probe::parse_probe_output;
    use std::path::PathBuf;
    use std::process::Command;

    #[test]
    fn only_font_attachments_count_as_fonts() {
        let with = |attachment: &str| {
            let json = format!(
                r#"{{"streams":[{{"index":0,"codec_type":"subtitle","codec_name":"ass"}},
                    {{"index":1,"codec_type":"attachment"{attachment}}}],
                    "format":{{"format_name":"matroska,webm"}}}}"#
            );
            has_fonts(&parse_probe_output(json.as_bytes()).unwrap())
        };
        assert!(with(r#","codec_name":"ttf""#));
        assert!(with(r#","codec_name":"otf""#));
        // A font type FFmpeg does not name, such as font/ttf.
        assert!(with(""));
        assert!(!with(r#","codec_name":"bin_data""#));
        let none = r#"{"streams":[{"index":0,"codec_type":"subtitle","codec_name":"ass"}],
            "format":{"format_name":"matroska,webm"}}"#;
        assert!(!has_fonts(&parse_probe_output(none.as_bytes()).unwrap()));
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "convertit-subs-{name}-{}-{}",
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

    /// Four cues: Arabic, two that overlap with styling and two lines, one after a gap, and
    /// one after the 6-second video ends.
    const CUES: &str = "1\r\n00:00:00,500 --> 00:00:01,250\r\nمرحبا بالعالم\r\n\r\n\
        2\r\n00:00:01,000 --> 00:00:02,000\r\nOverlap <i>two</i>\r\nline two\r\n\r\n\
        3\r\n00:00:04,000 --> 00:00:05,123\r\nAfter a gap\r\n\r\n\
        4\r\n00:00:09,000 --> 00:00:12,000\r\nBeyond the video\r\n\r\n";

    /// A 6-second video at `path` with the cues as a `codec` subtitle track in `language`.
    fn video(engine: &Engine, dir: &Path, path: &Path, codec: &str, language: &str) {
        let srt = dir.join("cues.srt");
        fs::write(&srt, CUES).unwrap();
        let metadata = format!("language={language}");
        let status = Command::new(engine.ffmpeg())
            .args(["-hide_banner", "-v", "error", "-nostdin"])
            .args(["-f", "lavfi", "-i", "color=s=64x36:d=6", "-i"])
            .arg(&srt)
            .args(["-map", "0", "-map", "1", "-c:v", "mpeg4", "-c:s", codec])
            .args(["-metadata:s:s:0", &metadata])
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success(), "{codec}");
        fs::remove_file(srt).unwrap();
    }

    fn extract(engine: &Engine, source: &Path, index: u32) -> (JobEnd, Vec<JobUpdate>) {
        let mut updates = Vec::new();
        let end = run_extract(
            engine,
            source,
            index,
            &AtomicBool::new(false),
            &mut |_| Ok(()),
            &mut |update| updates.push(update),
        );
        (end, updates)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn copies_subrip_ass_and_webvtt_tracks_with_every_cue() {
        let Some(engine) = engine() else { return };
        // A folder name FFmpeg's filter syntax would trip over, in Arabic.
        let dir = TempDir::new("copy");
        let folder = dir.0.join("فيلم's [1], v2; final");
        fs::create_dir(&folder).unwrap();
        for (codec, language, expected) in [
            ("subrip", "ara", "فيلم.ara.srt"),
            ("ass", "eng", "فيلم.eng.ass"),
            ("webvtt", "und", "فيلم.vtt"),
        ] {
            let source = folder.join("فيلم.mkv");
            video(&engine, &folder, &source, codec, language);
            let (end, updates) = extract(&engine, &source, 1);
            let JobEnd::Finished { output, note, .. } = end else {
                panic!("{codec}: {end:?}");
            };
            assert_eq!(output, folder.join(expected));
            assert_eq!(note, None, "{codec}");
            assert_eq!(
                updates,
                [JobUpdate::Started { track: 1 }, JobUpdate::Validating]
            );
            let text = fs::read_to_string(&output).unwrap();
            assert!(text.contains("مرحبا بالعالم"), "{codec}: {text}");
            assert!(text.contains("Beyond the video"), "{codec}");
            let mut both = [expected, "فيلم.mkv"];
            both.sort();
            assert_eq!(names(&folder), both, "{codec}");
            fs::remove_file(output).unwrap();
            fs::remove_file(source).unwrap();
        }
    }

    #[test]
    fn converts_mov_text_to_subrip_without_the_empty_samples() {
        let Some(engine) = engine() else { return };
        let dir = TempDir::new("movtext");
        let source = dir.0.join("clip.mp4");
        video(&engine, &dir.0, &source, "mov_text", "ara");
        // A name already taken gets a number.
        fs::write(dir.0.join("clip.ara.srt"), "mine").unwrap();
        let (end, _) = extract(&engine, &source, 1);
        let JobEnd::Finished { output, note, .. } = end else {
            panic!("{end:?}");
        };
        assert_eq!(output, dir.0.join("clip.ara (1).srt"));
        assert!(note.unwrap().contains("not their styling"));
        let text = fs::read_to_string(&output).unwrap();
        // MP4 cannot show two cues at once, so the overlap is cut where the next begins.
        assert!(
            text.starts_with("1\n00:00:00,500 --> 00:00:01,000\n"),
            "{text}"
        );
        assert!(text.contains("00:00:09,000 --> 00:00:12,000\nBeyond the video"));
        assert_eq!(text.matches(" --> ").count(), 4);
        assert_eq!(
            fs::read_to_string(dir.0.join("clip.ara.srt")).unwrap(),
            "mine"
        );
    }

    #[test]
    fn refuses_other_streams_and_cleans_up_after_a_cancel() {
        let Some(engine) = engine() else { return };
        let dir = TempDir::new("refuse");
        let source = dir.0.join("clip.mkv");
        video(&engine, &dir.0, &source, "subrip", "eng");
        // Stream 0 is the video.
        let (end, _) = extract(&engine, &source, 0);
        assert_eq!(
            end,
            JobEnd::Failed {
                message: "This file has no subtitle track 0.".into(),
                cleaned: true
            }
        );
        // Cancelled once the output is reserved: nothing is left behind.
        let cancel = AtomicBool::new(false);
        let end = run_extract(
            &engine,
            &source,
            1,
            &cancel,
            &mut |_| {
                cancel.store(true, Ordering::SeqCst);
                Ok(())
            },
            &mut |_| {},
        );
        assert_eq!(end, JobEnd::Cancelled { cleaned: true });
        assert_eq!(names(&dir.0), ["clip.mkv"]);
    }

    #[test]
    fn keeps_the_committed_clips_tracks() {
        let Some(engine) = engine() else { return };
        let dir = TempDir::new("fixture");
        let source = dir.0.join("tracks.mkv");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/video/tracks.mkv");
        fs::copy(fixture, &source).unwrap();
        let (srt, _) = extract(&engine, &source, 3);
        let (ass, _) = extract(&engine, &source, 4);
        for (end, name) in [(srt, "tracks.srt"), (ass, "tracks.ass")] {
            let JobEnd::Finished { output, .. } = end else {
                panic!("{end:?}");
            };
            assert_eq!(output, dir.0.join(name));
            assert!(fs::read_to_string(output).unwrap().contains("Hello"));
        }
    }

    #[test]
    fn notes_converted_tracks_and_fonts_left_behind() {
        let plan = |format, converted| ExtractPlan {
            index: 2,
            format,
            converted,
            tag: None,
        };
        assert_eq!(note(&plan(TextFormat::Srt, false), true), None);
        assert!(
            note(&plan(TextFormat::Ass, false), true)
                .unwrap()
                .contains("fonts stored in the video")
        );
        assert!(
            note(&plan(TextFormat::Srt, true), false)
                .unwrap()
                .starts_with("MP4 subtitles")
        );
    }
}
