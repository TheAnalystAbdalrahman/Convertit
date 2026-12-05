//! Typed FFprobe inspection results (#14).
//!
//! This module fixes the FFprobe argument vector and turns its JSON output into
//! typed media properties. Running the process with a timeout, an output limit and
//! the verified engine path is a separate step; nothing here spawns a process.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Largest FFprobe stdout accepted. The narrow entry list keeps real output far smaller.
pub const MAX_PROBE_OUTPUT_BYTES: usize = 1 << 20;
const MAX_CODEC_LEN: usize = 64;
const MAX_LANGUAGE_LEN: usize = 16;
const MAX_CONTAINER_LEN: usize = 256;

const SHOW_ENTRIES: &str = "format=format_name,duration:stream=index,codec_type,codec_name,channels,duration:stream_tags=language";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeError {
    /// Inputs must be absolute paths chosen on the native side.
    RelativeInput,
    /// FFprobe printed more than `MAX_PROBE_OUTPUT_BYTES`.
    OutputTooLarge,
    /// The output was not the expected JSON shape.
    Malformed(String),
    /// FFprobe recognised no container, as for a corrupt or unsupported file.
    NoContainer,
}

impl fmt::Display for ProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RelativeInput => f.write_str("The file path is not absolute."),
            Self::OutputTooLarge => f.write_str("The media engine returned too much information."),
            Self::Malformed(detail) => {
                write!(f, "The media engine returned unreadable details: {detail}")
            }
            Self::NoContainer => f.write_str("This file is not a readable media file."),
        }
    }
}

impl std::error::Error for ProbeError {}

/// The complete FFprobe argument vector for one local file.
///
/// The `file:` prefix and protocol whitelist stop the path from being read as an
/// option, a URL or another protocol such as `concat:`.
pub fn probe_args(input: &Path) -> Result<Vec<OsString>, ProbeError> {
    if !input.is_absolute() {
        return Err(ProbeError::RelativeInput);
    }
    let mut args: Vec<OsString> = [
        "-hide_banner",
        "-v",
        "error",
        "-protocol_whitelist",
        "file",
        "-print_format",
        "json=compact=1",
        "-show_entries",
        SHOW_ENTRIES,
        "-i",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    let mut target = OsString::from("file:");
    target.push(input.as_os_str());
    args.push(target);
    Ok(args)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamKind {
    Video,
    Audio,
    Subtitle,
    Data,
    Attachment,
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamInfo {
    /// FFprobe's absolute stream index, used later to select an audio track.
    pub index: u32,
    pub kind: StreamKind,
    pub codec: Option<String>,
    pub channels: Option<u32>,
    /// ISO 639 language tag; `None` when missing or `und` (undetermined).
    pub language: Option<String>,
    /// The stream's own length, which can differ from the file's.
    pub duration_seconds: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaInfo {
    /// FFprobe's demuxer name list, such as `mov,mp4,m4a,3gp,3g2,mj2`.
    pub container: String,
    pub duration_seconds: Option<f64>,
    pub streams: Vec<StreamInfo>,
}

impl MediaInfo {
    pub fn audio_streams(&self) -> impl Iterator<Item = &StreamInfo> {
        self.streams
            .iter()
            .filter(|stream| stream.kind == StreamKind::Audio)
    }
}

#[derive(Deserialize)]
struct RawOutput {
    #[serde(default)]
    streams: Vec<RawStream>,
    format: Option<RawFormat>,
}

#[derive(Deserialize)]
struct RawStream {
    index: u32,
    codec_type: Option<String>,
    codec_name: Option<String>,
    channels: Option<u32>,
    duration: Option<String>,
    #[serde(default)]
    tags: RawTags,
}

#[derive(Deserialize, Default)]
struct RawTags {
    language: Option<String>,
}

#[derive(Deserialize)]
struct RawFormat {
    format_name: Option<String>,
    duration: Option<String>,
}

/// Parses FFprobe stdout produced with `probe_args`.
pub fn parse_probe_output(stdout: &[u8]) -> Result<MediaInfo, ProbeError> {
    if stdout.len() > MAX_PROBE_OUTPUT_BYTES {
        return Err(ProbeError::OutputTooLarge);
    }
    let raw: RawOutput =
        serde_json::from_slice(stdout).map_err(|error| ProbeError::Malformed(error.to_string()))?;
    let format = raw.format.ok_or(ProbeError::NoContainer)?;
    let container = format
        .format_name
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .ok_or(ProbeError::NoContainer)?;
    if container.len() > MAX_CONTAINER_LEN {
        return Err(ProbeError::Malformed("container name is too long".into()));
    }

    let mut seen = HashSet::new();
    let mut streams = Vec::with_capacity(raw.streams.len());
    for stream in raw.streams {
        if !seen.insert(stream.index) {
            return Err(ProbeError::Malformed(format!(
                "stream index {} appears twice",
                stream.index
            )));
        }
        streams.push(StreamInfo {
            index: stream.index,
            kind: stream_kind(stream.codec_type.as_deref()),
            codec: bounded(stream.codec_name, MAX_CODEC_LEN),
            channels: stream.channels.filter(|&channels| channels > 0),
            language: bounded(stream.tags.language, MAX_LANGUAGE_LEN)
                .filter(|language| !language.eq_ignore_ascii_case("und")),
            duration_seconds: stream.duration.as_deref().and_then(parse_duration),
        });
    }

    Ok(MediaInfo {
        container,
        duration_seconds: format.duration.as_deref().and_then(parse_duration),
        streams,
    })
}

fn stream_kind(codec_type: Option<&str>) -> StreamKind {
    match codec_type {
        Some("video") => StreamKind::Video,
        Some("audio") => StreamKind::Audio,
        Some("subtitle") => StreamKind::Subtitle,
        Some("data") => StreamKind::Data,
        Some("attachment") => StreamKind::Attachment,
        _ => StreamKind::Other,
    }
}

/// Keeps short, non-empty values; drops anything else rather than failing the file.
fn bounded(value: Option<String>, max_len: usize) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty() && value.len() <= max_len)
}

/// FFprobe prints duration as a decimal string, or `N/A` when unknown.
fn parse_duration(value: &str) -> Option<f64> {
    value
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    // Recorded from the pinned development FFprobe in PROBE-EVIDENCE.md.
    const TWO_AAC: &str = r#"{
        "streams": [
            { "index": 0, "codec_name": "mpeg4", "codec_type": "video",
                "tags": { "language": "und" } },
            { "index": 1, "codec_name": "aac", "codec_type": "audio", "channels": 1,
                "tags": { "language": "und" } },
            { "index": 2, "codec_name": "aac", "codec_type": "audio", "channels": 2,
                "duration": "0.998000", "tags": { "language": "und" } }
        ],
        "format": { "format_name": "mov,mp4,m4a,3gp,3g2,mj2", "duration": "1.000000" }
    }"#;

    #[test]
    fn parses_recorded_multi_track_output() {
        let info = parse_probe_output(TWO_AAC.as_bytes()).unwrap();
        assert_eq!(info.container, "mov,mp4,m4a,3gp,3g2,mj2");
        assert_eq!(info.duration_seconds, Some(1.0));
        let audio: Vec<_> = info
            .audio_streams()
            .map(|s| (s.index, s.channels))
            .collect();
        assert_eq!(audio, [(1, Some(1)), (2, Some(2))]);
        assert_eq!(info.streams[1].duration_seconds, None);
        assert_eq!(info.streams[2].duration_seconds, Some(0.998));
        assert!(info.streams.iter().all(|s| s.language.is_none()));
        assert_eq!(info.streams[0].kind, StreamKind::Video);
    }

    #[test]
    fn keeps_optional_fields_optional() {
        let info = parse_probe_output(
            br#"{"streams":[{"index":3,"codec_type":"subtitle"},{"index":4}],
                 "format":{"format_name":"matroska,webm","duration":"N/A"}}"#,
        )
        .unwrap();
        assert_eq!(info.duration_seconds, None);
        assert_eq!(info.streams[0].kind, StreamKind::Subtitle);
        assert_eq!(info.streams[1].kind, StreamKind::Other);
        assert_eq!(info.streams[1].codec, None);
        assert_eq!(info.audio_streams().count(), 0);
    }

    #[test]
    fn keeps_real_languages_and_drops_bad_values() {
        let info = parse_probe_output(
            br#"{"streams":[
                {"index":1,"codec_type":"audio","codec_name":" ","channels":0,
                 "tags":{"language":"eng"}},
                {"index":2,"codec_type":"audio","tags":{"language":"UND"}},
                {"index":3,"codec_type":"audio","tags":{"language":"xxxxxxxxxxxxxxxxxxxxx"}}],
                "format":{"format_name":"mp4","duration":"-5"}}"#,
        )
        .unwrap();
        let languages: Vec<_> = info.streams.iter().map(|s| s.language.as_deref()).collect();
        assert_eq!(languages, [Some("eng"), None, None]);
        assert_eq!(
            (info.streams[0].codec.as_deref(), info.streams[0].channels),
            (None, None)
        );
        assert_eq!(info.duration_seconds, None);
    }

    #[test]
    fn ignores_unknown_fields() {
        let info = parse_probe_output(
            br#"{"programs":[],"streams":[{"index":0,"codec_type":"audio","profile":"LC"}],
                 "format":{"format_name":"wav","probe_score":99}}"#,
        )
        .unwrap();
        assert_eq!(info.audio_streams().count(), 1);
    }

    #[test]
    fn rejects_corrupt_and_hostile_output() {
        // FFprobe prints `{}` for a file it cannot open.
        assert_eq!(parse_probe_output(b"{\n\n}"), Err(ProbeError::NoContainer));
        assert_eq!(
            parse_probe_output(br#"{"format":{"format_name":"  "}}"#),
            Err(ProbeError::NoContainer)
        );
        assert!(matches!(
            parse_probe_output(b"not json"),
            Err(ProbeError::Malformed(_))
        ));
        assert!(matches!(
            parse_probe_output(br#"{"streams":[{"index":-1}],"format":{"format_name":"mp4"}}"#),
            Err(ProbeError::Malformed(_))
        ));
        let duplicate = br#"{"streams":[{"index":1},{"index":1}],"format":{"format_name":"mp4"}}"#;
        assert!(matches!(
            parse_probe_output(duplicate),
            Err(ProbeError::Malformed(_))
        ));
        let huge = vec![b' '; MAX_PROBE_OUTPUT_BYTES + 1];
        assert_eq!(parse_probe_output(&huge), Err(ProbeError::OutputTooLarge));
    }

    #[test]
    fn builds_a_fixed_file_only_argument_vector() {
        let input = PathBuf::from(r"C:\Media\-two aac ü 音.mp4");
        let args = probe_args(&input).unwrap();
        assert_eq!(args.last().unwrap(), r"file:C:\Media\-two aac ü 音.mp4");
        let before_input = &args[args.len() - 2..args.len() - 1];
        assert_eq!(before_input, ["-i"]);
        assert!(
            args.windows(2)
                .any(|w| w == ["-protocol_whitelist", "file"])
        );
        assert_eq!(
            probe_args(Path::new("relative.mp4")),
            Err(ProbeError::RelativeInput)
        );
    }

    /// Runs the real development engine when both variables are set, for example:
    /// `CONVERTIT_FFPROBE=<engine>\ffprobe.exe CONVERTIT_MP4_CORPUS=<corpus dir>`.
    /// It is skipped otherwise, so CI does not need the engine.
    #[test]
    fn inspects_the_generated_corpus_with_the_dev_engine() {
        let (Some(ffprobe), Some(corpus)) = (
            std::env::var_os("CONVERTIT_FFPROBE"),
            std::env::var_os("CONVERTIT_MP4_CORPUS"),
        ) else {
            eprintln!("skipped: CONVERTIT_FFPROBE and CONVERTIT_MP4_CORPUS are not set");
            return;
        };
        let corpus = PathBuf::from(corpus);
        let probe = |name: &str| {
            let output = std::process::Command::new(&ffprobe)
                .args(probe_args(&corpus.join(name)).unwrap())
                .output()
                .unwrap();
            (output.status.success(), parse_probe_output(&output.stdout))
        };
        for (name, audio_tracks) in [
            ("one_aac.mp4", 1),
            ("two aac tracks ü 音.mp4", 2),
            ("video_only.mp4", 0),
        ] {
            let (ok, info) = probe(name);
            let info = info.unwrap();
            assert!(ok, "{name}");
            assert_eq!(info.audio_streams().count(), audio_tracks, "{name}");
            assert!(
                info.duration_seconds
                    .is_some_and(|d| (0.75..=1.25).contains(&d))
            );
        }
        let (ok, info) = probe("invalid_not_mp4.mp4");
        assert!(!ok);
        assert_eq!(info, Err(ProbeError::NoContainer));
    }
}
