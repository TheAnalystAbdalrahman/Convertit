//! Lists a video's subtitle tracks and plans saving one as a text file (#132,
//! docs/architecture/subtitles.md section 7).
//!
//! Everything here is pure, like `video_convert`: it sorts the tracks, names the output,
//! builds the fixed FFmpeg and FFprobe argument vectors and compares the cues. Running them
//! and publishing the output is `subtitle_job`.

// The extraction job uses this module in a later PR.
#![cfg_attr(not(test), allow(dead_code))]

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::media_convert::prefixed;
use crate::media_probe::{MediaInfo, StreamInfo, StreamKind};
use crate::output_path::{OutputPlanner, PlanError};

/// A text subtitle file Convertit writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TextFormat {
    Srt,
    Ass,
    Vtt,
}

impl TextFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Srt => "srt",
            Self::Ass => "ass",
            Self::Vtt => "vtt",
        }
    }

    /// FFmpeg's muxer for the file.
    fn muxer(self) -> &'static str {
        match self {
            Self::Srt => "srt",
            Self::Ass => "ass",
            Self::Vtt => "webvtt",
        }
    }

    /// The codec FFprobe reports when it reads the file back.
    fn codec(self) -> &'static str {
        match self {
            Self::Srt => "subrip",
            Self::Ass => "ass",
            Self::Vtt => "webvtt",
        }
    }
}

/// What can be done with a subtitle track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum TrackKind {
    /// Text, saved as `format`. `converted` when the track's own format is not a file
    /// format, as for MP4's `mov_text`, so its styling is lost.
    Text { format: TextFormat, converted: bool },
    /// Pictures (PGS, DVD, DVB): they can be burned in, but not saved as text.
    Picture,
    /// A format Convertit cannot read, such as closed captions, TTML or WebVTT inside MP4.
    Unreadable,
}

/// One subtitle track, as a list of tracks shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleTrack {
    /// FFprobe's absolute stream index.
    pub index: u32,
    pub codec: Option<String>,
    /// The container's tag, for a track FFmpeg reads as data with no codec (`wvtt`).
    pub codec_tag: Option<String>,
    pub language: Option<String>,
    pub title: Option<String>,
    pub default: bool,
    pub forced: bool,
    #[serde(flatten)]
    pub kind: TrackKind,
}

/// The file's subtitle tracks in stream order, with any WebVTT track in MP4, which FFmpeg
/// reads only as data.
pub fn subtitle_tracks(info: &MediaInfo) -> Vec<SubtitleTrack> {
    info.streams
        .iter()
        .filter_map(|stream| {
            let kind = match stream.kind {
                StreamKind::Subtitle => classify(stream.codec.as_deref()),
                StreamKind::Data if stream.labels.codec_tag.as_deref() == Some("wvtt") => {
                    TrackKind::Unreadable
                }
                _ => return None,
            };
            Some(track(stream, kind))
        })
        .collect()
}

fn track(stream: &StreamInfo, kind: TrackKind) -> SubtitleTrack {
    SubtitleTrack {
        index: stream.index,
        codec: stream.codec.clone(),
        codec_tag: stream.labels.codec_tag.clone(),
        language: stream.language.clone(),
        title: stream.labels.title.clone(),
        default: stream.labels.default,
        forced: stream.labels.forced,
        kind,
    }
}

fn classify(codec: Option<&str>) -> TrackKind {
    let text = |format, converted| TrackKind::Text { format, converted };
    match codec {
        Some("subrip") => text(TextFormat::Srt, false),
        Some("ass" | "ssa") => text(TextFormat::Ass, false),
        Some("webvtt") => text(TextFormat::Vtt, false),
        Some("mov_text") => text(TextFormat::Srt, true),
        Some("hdmv_pgs_subtitle" | "dvd_subtitle" | "dvb_subtitle") => TrackKind::Picture,
        _ => TrackKind::Unreadable,
    }
}

/// Why a track cannot be saved as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtractError {
    /// The file has no subtitle track with that index.
    NoSuchTrack(u32),
    Picture,
    /// Carries the codec, or the container's tag when there is no codec.
    Unreadable(String),
    RelativePath,
    /// The track holds no cues, so there is nothing to save.
    NoCues,
}

impl fmt::Display for ExtractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSuchTrack(index) => {
                write!(f, "This file has no subtitle track {index}.")
            }
            Self::Picture => f.write_str(
                "This subtitle track is made of pictures, which cannot be saved as text. \
                 It can be burned into the video instead.",
            ),
            Self::Unreadable(name) => write!(
                f,
                "Convertit cannot read this subtitle track ({}).",
                name.to_uppercase()
            ),
            Self::RelativePath => f.write_str("The file path is not absolute."),
            Self::NoCues => {
                f.write_str("This subtitle track holds no cues, so there is nothing to save.")
            }
        }
    }
}

impl std::error::Error for ExtractError {}

/// One track saved as one text file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractPlan {
    pub index: u32,
    pub format: TextFormat,
    pub converted: bool,
    /// The language added to the file name, as in `film.ar.srt`.
    pub tag: Option<String>,
}

/// Plans saving the subtitle track with FFprobe index `index` as text.
pub fn plan_extract(info: &MediaInfo, index: u32) -> Result<ExtractPlan, ExtractError> {
    let track = subtitle_tracks(info)
        .into_iter()
        .find(|track| track.index == index)
        .ok_or(ExtractError::NoSuchTrack(index))?;
    match track.kind {
        TrackKind::Text { format, converted } => Ok(ExtractPlan {
            index,
            format,
            converted,
            tag: track.language.as_deref().and_then(name_tag),
        }),
        TrackKind::Picture => Err(ExtractError::Picture),
        TrackKind::Unreadable => Err(ExtractError::Unreadable(
            track
                .codec
                .or(track.codec_tag)
                .unwrap_or_else(|| "unknown".into()),
        )),
    }
}

/// A language tag safe in a file name: letters, digits and hyphens, lowercased.
fn name_tag(language: &str) -> Option<String> {
    let valid = (1..=16).contains(&language.len())
        && language
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-');
    valid.then(|| language.to_ascii_lowercase())
}

/// The next free name for the file next to `source`: `film.ar.srt`, then
/// `film.ar (1).srt`, and so on; `film.srt` without a language.
pub fn output_name(
    planner: &mut OutputPlanner,
    plan: &ExtractPlan,
    source: &Path,
) -> Result<PathBuf, PlanError> {
    planner.plan_tagged(source, plan.tag.as_deref(), plan.format.extension())
}

/// The complete FFmpeg argument vector: the track is copied, or converted to SubRip for
/// `mov_text`, into `output`, which already exists as Convertit's reserved file.
pub fn ffmpeg_args(
    plan: &ExtractPlan,
    input: &Path,
    output: &Path,
) -> Result<Vec<OsString>, ExtractError> {
    if !input.is_absolute() || !output.is_absolute() {
        return Err(ExtractError::RelativePath);
    }
    let mut args: Vec<OsString> = [
        "-hide_banner",
        "-nostdin",
        "-v",
        "error",
        "-nostats",
        "-protocol_whitelist",
        "file",
        "-i",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    args.push(prefixed(input));
    let codec = if plan.converted { "subrip" } else { "copy" };
    let map = format!("0:{}", plan.index);
    args.extend(
        ["-map", &map, "-c:s", codec, "-f", plan.format.muxer(), "-y"]
            .into_iter()
            .map(OsString::from),
    );
    args.push(prefixed(output));
    Ok(args)
}

/// Why an extracted file is not what was planned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckError {
    /// The file does not hold exactly one subtitle stream.
    WrongStreams,
    WrongFormat {
        expected: &'static str,
        found: Option<String>,
    },
    NotUtf8,
    /// FFprobe's list of cues could not be read.
    UnreadableCues,
    /// The saved file holds a different number of cues than the source track.
    CueCount {
        expected: usize,
        found: usize,
    },
    /// A source cue has no saved cue with its timing and, when the track was copied, its
    /// bytes. `start_ms` is the source cue's start.
    CueChanged {
        start_ms: Option<i64>,
    },
}

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongStreams => {
                f.write_str("The saved subtitles did not hold exactly one track.")
            }
            Self::WrongFormat { expected, found } => write!(
                f,
                "The saved subtitles were {} instead of {}.",
                found.as_deref().unwrap_or("unknown").to_uppercase(),
                expected.to_uppercase()
            ),
            Self::NotUtf8 => f.write_str("The saved subtitles were not UTF-8 text."),
            Self::UnreadableCues => f.write_str("The subtitles' cues could not be read."),
            Self::CueCount { expected, found } => write!(
                f,
                "The saved subtitles held {found} cues instead of the track's {expected}."
            ),
            Self::CueChanged { start_ms } => match start_ms {
                Some(ms) => write!(
                    f,
                    "The track's cue at {} is not in the saved subtitles as it was.",
                    clock(*ms)
                ),
                None => f.write_str("A cue of the track is not in the saved subtitles as it was."),
            },
        }
    }
}

impl std::error::Error for CheckError {}

/// Checks FFprobe's reading of the extracted file: one subtitle stream, in the planned
/// format.
pub fn check_output(plan: &ExtractPlan, output: &MediaInfo) -> Result<(), CheckError> {
    let [stream] = output.streams.as_slice() else {
        return Err(CheckError::WrongStreams);
    };
    if stream.kind != StreamKind::Subtitle {
        return Err(CheckError::WrongStreams);
    }
    let expected = plan.format.codec();
    if stream.codec.as_deref() != Some(expected) {
        return Err(CheckError::WrongFormat {
            expected,
            found: stream.codec.clone(),
        });
    }
    Ok(())
}

/// Checks that the extracted file is UTF-8 text.
pub fn check_text(bytes: &[u8]) -> Result<(), CheckError> {
    std::str::from_utf8(bytes)
        .map(|_| ())
        .map_err(|_| CheckError::NotUtf8)
}

/// One cue as FFprobe reads it: when it starts and how long it shows, in milliseconds, its
/// size in bytes and the SHA-256 of its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cue {
    pub start_ms: Option<i64>,
    pub duration_ms: Option<i64>,
    pub size: u64,
    pub hash: String,
}

/// ASS keeps times in hundredths of a second; SubRip and WebVTT in thousandths.
const TIME_TOLERANCE_MS: u64 = 10;

/// The largest time, in seconds, read from FFprobe.
const MAX_SECONDS: f64 = 1e9;

/// MP4's `mov_text` clears the screen with a sample holding only its two-byte text length.
const EMPTY_MOV_TEXT_SIZE: u64 = 2;

/// FFprobe's arguments to list the cues of stream `index` of `input`, or of its first
/// subtitle stream: one `start,duration,size,SHA256:hash` line each.
pub fn cue_args(input: &Path, index: Option<u32>) -> Result<Vec<OsString>, ExtractError> {
    if !input.is_absolute() {
        return Err(ExtractError::RelativePath);
    }
    let stream = index.map_or_else(|| "s:0".to_string(), |index| index.to_string());
    let mut args: Vec<OsString> = [
        "-hide_banner",
        "-v",
        "error",
        "-protocol_whitelist",
        "file",
        "-select_streams",
        &stream,
        "-show_data_hash",
        "SHA256",
        "-show_entries",
        "packet=pts_time,duration_time,size,data_hash",
        "-of",
        "csv=p=0",
        "-i",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    args.push(prefixed(input));
    Ok(args)
}

/// Reads the cues `cue_args` lists.
pub fn parse_cues(stdout: &[u8]) -> Result<Vec<Cue>, CheckError> {
    let text = std::str::from_utf8(stdout).map_err(|_| CheckError::UnreadableCues)?;
    let ms = |value: &str| -> Result<Option<i64>, CheckError> {
        if value == "N/A" {
            return Ok(None);
        }
        let seconds: f64 = value.parse().map_err(|_| CheckError::UnreadableCues)?;
        // Over a million hours is no real time, and its milliseconds might not fit in i64.
        if !seconds.is_finite() || seconds.abs() > MAX_SECONDS {
            return Err(CheckError::UnreadableCues);
        }
        Ok(Some((seconds * 1000.0).round() as i64))
    };
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let [start, duration, size, hash] = line
                .trim()
                .split(',')
                .collect::<Vec<_>>()
                .try_into()
                .map_err(|_| CheckError::UnreadableCues)?;
            let hash = hash
                .strip_prefix("SHA256:")
                .ok_or(CheckError::UnreadableCues)?;
            Ok(Cue {
                start_ms: ms(start)?,
                duration_ms: ms(duration)?,
                size: size.parse().map_err(|_| CheckError::UnreadableCues)?,
                hash: hash.to_string(),
            })
        })
        .collect()
}

/// The source track's cues the saved file must hold: all of them, but for MP4's empty
/// samples when the track is converted.
pub fn expected_cues<'a>(plan: &ExtractPlan, source: &'a [Cue]) -> Vec<&'a Cue> {
    source
        .iter()
        .filter(|cue| !(plan.converted && cue.size <= EMPTY_MOV_TEXT_SIZE))
        .collect()
}

/// Checks that the saved file holds every expected cue with its timing, to ASS's
/// hundredth of a second, and, when the track was copied, with the same bytes. Each source
/// cue is paired with its own saved cue, so rounding cannot pair two cues that start
/// together the wrong way round.
pub fn check_cues(plan: &ExtractPlan, source: &[Cue], saved: &[Cue]) -> Result<(), CheckError> {
    let mut expected = expected_cues(plan, source);
    if expected.len() != saved.len() {
        return Err(CheckError::CueCount {
            expected: expected.len(),
            found: saved.len(),
        });
    }
    let close = |a: Option<i64>, b: Option<i64>| match (a, b) {
        (Some(a), Some(b)) => a.abs_diff(b) <= TIME_TOLERANCE_MS,
        (None, None) => true,
        _ => false,
    };
    // A saved cue can stand for a source cue when its start and duration are close and,
    // for a copy, its bytes are the same. Several can stand for one another, such as a
    // line repeated in ASS, whose rounding moves each by a different amount, so the cues
    // are paired by a maximum matching (augmenting paths), which finds a pairing whenever
    // one exists. Saved cues are sorted by start, and only those within the tolerance of a
    // source cue's start are candidates; a cue without a start sorts first.
    let start = |cue: &Cue| cue.start_ms.unwrap_or(i64::MIN);
    let mut found: Vec<&Cue> = saved.iter().collect();
    found.sort_by_key(|cue| start(cue));
    expected.sort_by_key(|cue| start(cue));
    let candidates: Vec<Vec<usize>> = expected
        .iter()
        .map(|want| {
            let from = found.partition_point(|cue| {
                start(cue) < start(want).saturating_sub(TIME_TOLERANCE_MS as i64)
            });
            (from..found.len())
                .take_while(|&j| {
                    start(found[j]) <= start(want).saturating_add(TIME_TOLERANCE_MS as i64)
                })
                .filter(|&j| {
                    let got = found[j];
                    close(want.start_ms, got.start_ms)
                        && close(want.duration_ms, got.duration_ms)
                        && (plan.converted || want.hash == got.hash)
                })
                .collect()
        })
        .collect();
    // `owner[j]` is the source cue saved cue `j` is paired with; `visited[j]` is the round
    // that last tried it.
    let mut owner: Vec<Option<usize>> = vec![None; found.len()];
    let mut visited: Vec<usize> = vec![usize::MAX; found.len()];
    for (round, want) in expected.iter().enumerate() {
        if !augment(round, round, &candidates, &mut owner, &mut visited) {
            return Err(CheckError::CueChanged {
                start_ms: want.start_ms,
            });
        }
    }
    Ok(())
}

/// Pairs source cue `i` with a saved cue, moving earlier pairs to other candidates when
/// that frees one (Kuhn's algorithm). `round` marks the saved cues tried in this search.
fn augment(
    i: usize,
    round: usize,
    candidates: &[Vec<usize>],
    owner: &mut [Option<usize>],
    visited: &mut [usize],
) -> bool {
    for &j in &candidates[i] {
        if visited[j] == round {
            continue;
        }
        visited[j] = round;
        let free = match owner[j] {
            None => true,
            Some(other) => augment(other, round, candidates, owner, visited),
        };
        if free {
            owner[j] = Some(i);
            return true;
        }
    }
    false
}

/// `ms` as `h:mm:ss.mmm`.
fn clock(ms: i64) -> String {
    let sign = if ms < 0 { "-" } else { "" };
    let ms = ms.unsigned_abs();
    format!(
        "{sign}{}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_probe::{StreamDetails, StreamLabels};

    fn stream(index: u32, kind: StreamKind, codec: Option<&str>) -> StreamInfo {
        StreamInfo {
            index,
            kind,
            codec: codec.map(Into::into),
            channels: None,
            language: None,
            duration_seconds: None,
            tagged_duration_seconds: None,
            details: StreamDetails::default(),
            labels: StreamLabels::default(),
        }
    }

    fn subtitle(index: u32, codec: &str, language: Option<&str>) -> StreamInfo {
        StreamInfo {
            language: language.map(Into::into),
            ..stream(index, StreamKind::Subtitle, Some(codec))
        }
    }

    fn media(streams: Vec<StreamInfo>) -> MediaInfo {
        MediaInfo {
            container: "matroska,webm".into(),
            duration_seconds: Some(10.0),
            streams,
        }
    }

    fn film() -> MediaInfo {
        let mut forced = subtitle(3, "ass", Some("en"));
        forced.labels = StreamLabels {
            title: Some("Signs".into()),
            codec_tag: None,
            default: false,
            forced: true,
        };
        let mut wvtt = stream(7, StreamKind::Data, None);
        wvtt.labels.codec_tag = Some("wvtt".into());
        media(vec![
            stream(0, StreamKind::Video, Some("h264")),
            stream(1, StreamKind::Audio, Some("aac")),
            subtitle(2, "subrip", Some("ar")),
            forced,
            subtitle(4, "mov_text", None),
            subtitle(5, "hdmv_pgs_subtitle", Some("fr")),
            subtitle(6, "eia_608", None),
            wvtt,
            stream(8, StreamKind::Data, Some("bin_data")),
            subtitle(9, "webvtt", Some("pt-BR")),
        ])
    }

    #[test]
    fn lists_text_picture_and_unreadable_tracks_in_order() {
        let tracks = subtitle_tracks(&film());
        let kinds: Vec<_> = tracks.iter().map(|t| (t.index, t.kind)).collect();
        let text = |format, converted| TrackKind::Text { format, converted };
        assert_eq!(
            kinds,
            [
                (2, text(TextFormat::Srt, false)),
                (3, text(TextFormat::Ass, false)),
                (4, text(TextFormat::Srt, true)),
                (5, TrackKind::Picture),
                (6, TrackKind::Unreadable),
                (7, TrackKind::Unreadable),
                (9, text(TextFormat::Vtt, false)),
            ]
        );
        let forced = &tracks[1];
        assert_eq!(forced.title.as_deref(), Some("Signs"));
        assert!(forced.forced && !forced.default);
        assert_eq!(tracks[5].codec_tag.as_deref(), Some("wvtt"));
        for codec in ["ssa", "dvd_subtitle", "dvb_subtitle", "ttml"] {
            let kind = subtitle_tracks(&media(vec![subtitle(0, codec, None)]))[0].kind;
            let expected = match codec {
                "ssa" => text(TextFormat::Ass, false),
                "ttml" => TrackKind::Unreadable,
                _ => TrackKind::Picture,
            };
            assert_eq!(kind, expected, "{codec}");
        }
    }

    #[test]
    fn plans_text_tracks_and_explains_the_others() {
        let info = film();
        assert_eq!(
            plan_extract(&info, 2),
            Ok(ExtractPlan {
                index: 2,
                format: TextFormat::Srt,
                converted: false,
                tag: Some("ar".into()),
            })
        );
        let movtext = plan_extract(&info, 4).unwrap();
        assert!(movtext.converted);
        assert_eq!(movtext.tag, None);
        assert_eq!(
            plan_extract(&info, 9).unwrap().tag.as_deref(),
            Some("pt-br")
        );
        assert_eq!(plan_extract(&info, 5), Err(ExtractError::Picture));
        assert_eq!(
            plan_extract(&info, 6),
            Err(ExtractError::Unreadable("eia_608".into()))
        );
        assert_eq!(
            plan_extract(&info, 7),
            Err(ExtractError::Unreadable("wvtt".into()))
        );
        // Audio, data and missing streams are not subtitle tracks.
        for index in [1, 8, 42] {
            assert_eq!(
                plan_extract(&info, index),
                Err(ExtractError::NoSuchTrack(index))
            );
        }
        assert!(
            ExtractError::Picture
                .to_string()
                .contains("burned into the video")
        );
        assert_eq!(
            ExtractError::Unreadable("wvtt".into()).to_string(),
            "Convertit cannot read this subtitle track (WVTT)."
        );
    }

    #[test]
    fn language_tags_are_kept_only_when_safe_in_a_name() {
        assert_eq!(name_tag("AR"), Some("ar".into()));
        assert_eq!(name_tag("zh-Hant"), Some("zh-hant".into()));
        for unsafe_tag in ["", "a.b", "en us", "../x", "ar:1", "abcdefghijklmnopq"] {
            assert_eq!(name_tag(unsafe_tag), None, "{unsafe_tag:?}");
        }
    }

    #[test]
    fn names_follow_the_video_and_skip_taken_ones() {
        let dir = Path::new(r"C:\films");
        let source = dir.join("Night [2024], cut.mkv");
        let mut planner = OutputPlanner::new(dir, ["Night [2024], cut.ar.srt"]);
        let arabic = plan_extract(&film(), 2).unwrap();
        assert_eq!(
            output_name(&mut planner, &arabic, &source).unwrap(),
            dir.join("Night [2024], cut.ar (1).srt")
        );
        assert_eq!(
            output_name(&mut planner, &arabic, &source).unwrap(),
            dir.join("Night [2024], cut.ar (2).srt")
        );
        let untagged = plan_extract(&film(), 4).unwrap();
        assert_eq!(
            output_name(&mut planner, &untagged, &source).unwrap(),
            dir.join("Night [2024], cut.srt")
        );
    }

    #[test]
    fn arguments_copy_or_convert_one_track_into_the_reserved_file() {
        let input = Path::new(r"C:\films\-i film.mkv");
        let output = Path::new(r"C:\films\film.ar.srt.convertit-tmp");
        let args = |plan: &ExtractPlan| -> Vec<String> {
            ffmpeg_args(plan, input, output)
                .unwrap()
                .into_iter()
                .map(|arg| arg.into_string().unwrap())
                .collect()
        };
        let head = [
            "-hide_banner",
            "-nostdin",
            "-v",
            "error",
            "-nostats",
            "-protocol_whitelist",
            "file",
            "-i",
            r"file:C:\films\-i film.mkv",
            "-map",
        ];
        let copied = args(&plan_extract(&film(), 3).unwrap());
        assert_eq!(&copied[..head.len()], head);
        assert_eq!(
            &copied[head.len()..],
            [
                "0:3",
                "-c:s",
                "copy",
                "-f",
                "ass",
                "-y",
                r"file:C:\films\film.ar.srt.convertit-tmp"
            ]
        );
        let converted = args(&plan_extract(&film(), 4).unwrap());
        assert_eq!(
            &converted[head.len()..head.len() + 5],
            ["0:4", "-c:s", "subrip", "-f", "srt"]
        );
        let vtt = args(&plan_extract(&film(), 9).unwrap());
        assert_eq!(&vtt[head.len() + 3..head.len() + 5], ["-f", "webvtt"]);
        let relative = ffmpeg_args(
            &plan_extract(&film(), 2).unwrap(),
            Path::new("film.mkv"),
            output,
        );
        assert_eq!(relative, Err(ExtractError::RelativePath));
    }

    #[test]
    fn checks_the_saved_file() {
        let srt = plan_extract(&film(), 4).unwrap();
        assert_eq!(
            check_output(&srt, &media(vec![subtitle(0, "subrip", None)])),
            Ok(())
        );
        assert_eq!(
            check_output(&srt, &media(vec![subtitle(0, "ass", None)])),
            Err(CheckError::WrongFormat {
                expected: "subrip",
                found: Some("ass".into())
            })
        );
        for streams in [
            vec![],
            vec![subtitle(0, "subrip", None), subtitle(1, "subrip", None)],
            vec![stream(0, StreamKind::Data, Some("subrip"))],
        ] {
            assert_eq!(
                check_output(&srt, &media(streams)),
                Err(CheckError::WrongStreams)
            );
        }
        assert_eq!(
            check_text("1\n00:00:00,000 --> 00:00:01,000\nمرحبا\n".as_bytes()),
            Ok(())
        );
        assert_eq!(check_text(b"\xef\xbb\xbf1\n"), Ok(()));
        assert_eq!(check_text(b"caf\xe9\n"), Err(CheckError::NotUtf8));
        assert_eq!(
            CheckError::WrongFormat {
                expected: "webvtt",
                found: None
            }
            .to_string(),
            "The saved subtitles were UNKNOWN instead of WEBVTT."
        );
    }

    /// The committed Matroska clip (fixtures/video/make_fixtures.py) read by the real
    /// FFprobe: its SubRip and ASS tracks are text, saved as `.srt` and `.ass`.
    #[test]
    fn lists_the_tracks_of_a_real_matroska_file() {
        use crate::engine_locator;
        let Some(dir) = std::env::var_os(engine_locator::ENGINE_DIR_VAR) else {
            eprintln!("skipped: CONVERTIT_ENGINE_DIR is not set");
            return;
        };
        let candidates = engine_locator::candidate_dirs(|| None, Some(dir)).unwrap();
        let (version, pins) = engine_locator::pins().unwrap();
        let engine = engine_locator::locate_in(&candidates, &version, &pins).unwrap();
        let clip = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/video/tracks.mkv");
        let info =
            crate::media_inspect::inspect_file(&engine, &clip.canonicalize().unwrap()).unwrap();
        let formats: Vec<_> = subtitle_tracks(&info)
            .into_iter()
            .map(|track| track.kind)
            .collect();
        let text = |format| TrackKind::Text {
            format,
            converted: false,
        };
        assert_eq!(formats, [text(TextFormat::Srt), text(TextFormat::Ass)]);
    }

    fn cue(start_ms: i64, duration_ms: i64, size: u64, hash: &str) -> Cue {
        Cue {
            start_ms: Some(start_ms),
            duration_ms: Some(duration_ms),
            size,
            hash: hash.into(),
        }
    }

    fn plan(format: TextFormat, converted: bool) -> ExtractPlan {
        ExtractPlan {
            index: 2,
            format,
            converted,
            tag: None,
        }
    }

    #[test]
    fn lists_the_cues_of_one_stream_with_their_hashes() {
        let args = cue_args(Path::new(r"C:\v\a,b.mkv"), Some(3)).unwrap();
        let args: Vec<_> = args.iter().map(|a| a.to_str().unwrap()).collect();
        assert_eq!(args[5..7], ["-select_streams", "3"]);
        assert_eq!(args[7..9], ["-show_data_hash", "SHA256"]);
        assert_eq!(
            args[9..13],
            [
                "-show_entries",
                "packet=pts_time,duration_time,size,data_hash",
                "-of",
                "csv=p=0"
            ]
        );
        assert_eq!(args.last(), Some(&r"file:C:\v\a,b.mkv"));
        let args = cue_args(Path::new(r"C:\v\a.srt"), None).unwrap();
        assert_eq!(args[6], "s:0");
        assert_eq!(
            cue_args(Path::new("a.mkv"), None),
            Err(ExtractError::RelativePath)
        );

        let stdout = b"0.500000,0.750000,10,SHA256:ab\r\n4.000000,N/A,11,SHA256:cd\n\n";
        assert_eq!(
            parse_cues(stdout),
            Ok(vec![
                cue(500, 750, 10, "ab"),
                Cue {
                    duration_ms: None,
                    ..cue(4000, 0, 11, "cd")
                },
            ])
        );
        assert_eq!(parse_cues(b""), Ok(vec![]));
        for bad in [
            &b"0.5,0.75,10"[..],
            b"0.5,0.75,10,ab",
            b"x,0.75,10,SHA256:ab",
            b"0.5,0.75,-1,SHA256:ab",
            b"inf,0.75,10,SHA256:ab",
            b"1e300,0.75,10,SHA256:ab",
            b"0.5,-1e12,10,SHA256:ab",
        ] {
            assert_eq!(parse_cues(bad), Err(CheckError::UnreadableCues), "{bad:?}");
        }
    }

    #[test]
    fn a_copy_keeps_every_cue_its_bytes_and_its_timing() {
        let srt = plan(TextFormat::Srt, false);
        let source = [
            cue(9000, 3000, 16, "d"),
            cue(500, 750, 10, "a"),
            cue(1000, 1000, 27, "b"),
        ];
        // Order does not matter; ASS rounds to hundredths of a second.
        let saved = [
            cue(500, 750, 10, "a"),
            cue(1000, 1000, 27, "b"),
            cue(9000, 2990, 16, "d"),
        ];
        assert_eq!(check_cues(&srt, &source, &saved), Ok(()));
        assert_eq!(
            check_cues(&srt, &source, &saved[..2]),
            Err(CheckError::CueCount {
                expected: 3,
                found: 2
            })
        );
        let changed_text = [saved[0].clone(), cue(1000, 1000, 27, "x"), saved[2].clone()];
        assert_eq!(
            check_cues(&srt, &source, &changed_text),
            Err(CheckError::CueChanged {
                start_ms: Some(1000)
            })
        );
        let moved = [saved[0].clone(), saved[1].clone(), cue(9011, 3000, 16, "d")];
        assert_eq!(
            check_cues(&srt, &source, &moved),
            Err(CheckError::CueChanged {
                start_ms: Some(9000)
            })
        );
        assert_eq!(
            CheckError::CueChanged {
                start_ms: Some(3_723_004)
            }
            .to_string(),
            "The track's cue at 1:02:03.004 is not in the saved subtitles as it was."
        );
    }

    #[test]
    fn cues_that_start_together_are_paired_by_their_bytes() {
        let ass = plan(TextFormat::Ass, false);
        // ASS rounds both durations to 1120 ms, which no longer tells the two cues apart.
        let source = [cue(1000, 1120, 10, "b"), cue(1000, 1123, 10, "a")];
        let saved = [cue(1000, 1120, 10, "a"), cue(1000, 1120, 10, "b")];
        assert_eq!(check_cues(&ass, &source, &saved), Ok(()));
        // The same text twice at once is two cues, and both must be there.
        let twice = [cue(1000, 500, 10, "a"), cue(1000, 500, 10, "a")];
        assert_eq!(check_cues(&ass, &twice, &twice), Ok(()));
        let swapped = [cue(1000, 500, 10, "a"), cue(1000, 500, 10, "b")];
        assert_eq!(
            check_cues(&ass, &twice, &swapped),
            Err(CheckError::CueChanged {
                start_ms: Some(1000)
            })
        );
        // Identical cues 10 ms apart pair one to one, whatever order FFprobe lists them in.
        let close_together = [
            cue(20, 500, 10, "a"),
            cue(10, 500, 10, "a"),
            cue(0, 500, 10, "a"),
        ];
        let in_order = [
            cue(0, 500, 10, "a"),
            cue(10, 500, 10, "a"),
            cue(20, 500, 10, "a"),
        ];
        assert_eq!(check_cues(&ass, &close_together, &in_order), Ok(()));
        assert_eq!(check_cues(&ass, &close_together, &close_together), Ok(()));
        let movtext = plan(TextFormat::Srt, true);
        assert_eq!(check_cues(&movtext, &close_together, &in_order), Ok(()));
        // A line repeated in ASS: rounding moves each copy by a different amount, and only
        // one pairing keeps every cue within the tolerance.
        let repeated = [
            cue(6, 98, 10, "r"),
            cue(6, 100, 10, "r"),
            cue(6, 108, 10, "r"),
        ];
        let rounded = [
            cue(10, 90, 10, "r"),
            cue(10, 100, 10, "r"),
            cue(10, 100, 10, "r"),
        ];
        assert_eq!(check_cues(&ass, &repeated, &rounded), Ok(()));
        let too_far = [
            cue(10, 80, 10, "r"),
            cue(10, 100, 10, "r"),
            cue(10, 100, 10, "r"),
        ];
        assert!(check_cues(&ass, &repeated, &too_far).is_err());
        // Cues without a time are compared too.
        let untimed = [Cue {
            start_ms: None,
            duration_ms: None,
            size: 3,
            hash: "c".into(),
        }];
        assert_eq!(check_cues(&ass, &untimed, &untimed), Ok(()));
        assert!(check_cues(&ass, &untimed, &[cue(0, 0, 3, "c")]).is_err());
    }

    #[test]
    fn mov_text_converted_to_subrip_drops_only_its_empty_samples() {
        let movtext = plan(TextFormat::Srt, true);
        // As FFprobe reads an MP4 made from four cues: empty samples clear the screen.
        let source = [
            cue(0, 500, 2, "e"),
            cue(500, 500, 12, "a"),
            cue(1000, 1000, 44, "b"),
            cue(2000, 2000, 2, "e"),
            cue(4000, 1123, 13, "c"),
        ];
        assert_eq!(expected_cues(&movtext, &source).len(), 3);
        // The text is converted, so only the timing is compared.
        let saved = [
            cue(500, 500, 10, "x"),
            cue(1000, 1000, 27, "y"),
            cue(4000, 1123, 11, "z"),
        ];
        assert_eq!(check_cues(&movtext, &source, &saved), Ok(()));
        assert_eq!(
            check_cues(&movtext, &source, &saved[1..]),
            Err(CheckError::CueCount {
                expected: 3,
                found: 2
            })
        );
        // A track of empty samples only has nothing to save, which the job says.
        assert!(expected_cues(&movtext, &source[..1]).is_empty());
        assert_eq!(
            ExtractError::NoCues.to_string(),
            "This subtitle track holds no cues, so there is nothing to save."
        );
        // A copied track keeps even two-byte cues.
        assert_eq!(
            expected_cues(&plan(TextFormat::Srt, false), &source).len(),
            5
        );
    }
}
