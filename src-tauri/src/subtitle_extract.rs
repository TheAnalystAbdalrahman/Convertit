//! Lists a video's subtitle tracks and plans saving one as a text file (#132,
//! docs/architecture/subtitles.md section 7).
//!
//! Everything here is pure, like `video_convert`: it sorts the tracks, names the output and
//! builds the fixed FFmpeg argument vector. Running FFmpeg, counting the output's cues and
//! publishing it are separate steps.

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
}
