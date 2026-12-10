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
/// A track's title, as shown in a list of tracks.
const MAX_TITLE_LEN: usize = 256;
const MAX_CONTAINER_LEN: usize = 256;

/// Long enough for any channel layout FFmpeg names, up to 64 channels.
const MAX_DETAIL_LEN: usize = 512;
/// Side data longer than this, as compact JSON, is not kept: a stream's display matrix
/// and HDR metadata take a few hundred bytes.
const MAX_SIDE_DATA_LEN: usize = 4096;

const SHOW_ENTRIES: &str = "format=format_name,duration:stream=index,codec_type,codec_name,codec_tag_string,channels,duration,profile,sample_rate,channel_layout,width,height,pix_fmt,sample_aspect_ratio,r_frame_rate,avg_frame_rate,time_base,bit_rate,extradata_size,extradata_hash,color_range,color_space,color_transfer,color_primaries,chroma_location,field_order:stream_tags=language,alpha_mode,title,DURATION:stream_disposition=attached_pic,default,forced:stream_side_data_list";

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
        "-show_data_hash",
        "SHA256",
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
    /// The length a Matroska muxer wrote in the track's `DURATION` tag, for tracks that
    /// have no length of their own there. Only a check of a conversion's length reads it.
    pub tagged_duration_seconds: Option<f64>,
    /// What joining files without re-encoding must find equal in each.
    pub details: StreamDetails,
    /// What tells tracks apart in a list, which joining does not compare.
    pub labels: StreamLabels,
}

/// A track's title, its codec tag and its default and forced flags.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamLabels {
    pub title: Option<String>,
    /// The four-character tag the container gives, such as `wvtt` for a WebVTT track in
    /// MP4, which FFmpeg reads as data with no codec.
    pub codec_tag: Option<String>,
    pub default: bool,
    pub forced: bool,
}

/// A ratio such as a frame rate (30000/1001) or a time base (1/90000), as FFprobe prints
/// it, kept unreduced. Zero denominators are never stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Ratio {
    pub num: u32,
    pub den: u32,
}

/// Encoding parameters of a stream. Each is `None` when FFprobe does not report it or
/// reports something unusable; audio streams have no picture fields and video no sound
/// fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamDetails {
    pub profile: Option<String>,
    pub sample_rate: Option<u32>,
    pub channel_layout: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub pixel_format: Option<String>,
    pub sample_aspect_ratio: Option<Ratio>,
    pub frame_rate: Option<Ratio>,
    /// The average frame rate, which a variable-rate video reports more usefully than
    /// `frame_rate`.
    pub average_frame_rate: Option<Ratio>,
    pub time_base: Option<Ratio>,
    /// Bits a second, when the container records it. Many Matroska files do not.
    pub bit_rate: Option<u64>,
    /// The size of the codec's setup data (extradata), such as H.264 parameter sets, an
    /// AAC configuration or Vorbis codebooks; 0 when there is none.
    pub extradata_size: u32,
    /// `SHA256:` and the hex digest of the setup data, when there is some and FFprobe
    /// reports it. Two streams can agree in every other field and still need different
    /// setup data to decode.
    pub extradata_hash: Option<String>,
    /// A cover picture stored as a video stream, rather than moving video.
    pub attached_picture: bool,
    /// How a video's colours are to be read: range, matrix, transfer and primaries, as
    /// FFprobe names them, such as `tv`, `bt709` or `smpte2084`.
    pub color_range: Option<String>,
    pub color_space: Option<String>,
    pub color_transfer: Option<String>,
    pub color_primaries: Option<String>,
    pub chroma_location: Option<String>,
    /// Progressive or which field comes first, for interlaced video.
    pub field_order: Option<String>,
    /// The stream's side data, such as a display matrix that rotates or mirrors the
    /// picture, or HDR mastering metadata, as compact JSON: empty when there is none, and
    /// `None` when it is too long to keep, so that it cannot be compared.
    pub side_data: Option<String>,
    /// WebM's `alpha_mode` tag: `1` when a VP8 or VP9 stream carries transparency.
    pub alpha_mode: Option<String>,
    /// Whether FFprobe printed a detail too long to keep. Such a stream's details are
    /// incomplete, so it cannot be shown to match another.
    pub truncated: bool,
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
    codec_tag_string: Option<String>,
    channels: Option<u32>,
    duration: Option<String>,
    profile: Option<String>,
    sample_rate: Option<String>,
    channel_layout: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    pix_fmt: Option<String>,
    sample_aspect_ratio: Option<String>,
    r_frame_rate: Option<String>,
    avg_frame_rate: Option<String>,
    time_base: Option<String>,
    bit_rate: Option<String>,
    extradata_size: Option<u32>,
    extradata_hash: Option<String>,
    #[serde(default)]
    tags: RawTags,
    #[serde(default)]
    disposition: RawDisposition,
    color_range: Option<String>,
    color_space: Option<String>,
    color_transfer: Option<String>,
    color_primaries: Option<String>,
    chroma_location: Option<String>,
    field_order: Option<String>,
    side_data_list: Option<serde_json::Value>,
}

#[derive(Deserialize, Default)]
struct RawDisposition {
    attached_pic: Option<u8>,
    default: Option<u8>,
    forced: Option<u8>,
}

#[derive(Deserialize, Default)]
struct RawTags {
    language: Option<String>,
    alpha_mode: Option<String>,
    title: Option<String>,
    #[serde(rename = "DURATION")]
    duration: Option<String>,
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
        let mut truncated = false;
        streams.push(StreamInfo {
            index: stream.index,
            kind: stream_kind(stream.codec_type.as_deref()),
            codec: bounded(stream.codec_name, MAX_CODEC_LEN),
            channels: stream.channels.filter(|&channels| channels > 0),
            language: bounded(stream.tags.language, MAX_LANGUAGE_LEN)
                .filter(|language| !language.eq_ignore_ascii_case("und")),
            duration_seconds: stream.duration.as_deref().and_then(parse_duration),
            tagged_duration_seconds: stream.tags.duration.as_deref().and_then(parse_clock),
            details: StreamDetails {
                profile: detail(stream.profile, &mut truncated),
                sample_rate: stream
                    .sample_rate
                    .and_then(|rate| rate.trim().parse().ok())
                    .filter(|&rate| rate > 0),
                channel_layout: detail(stream.channel_layout, &mut truncated),
                width: stream.width.filter(|&width| width > 0),
                height: stream.height.filter(|&height| height > 0),
                pixel_format: detail(stream.pix_fmt, &mut truncated),
                sample_aspect_ratio: stream.sample_aspect_ratio.as_deref().and_then(parse_ratio),
                frame_rate: stream.r_frame_rate.as_deref().and_then(parse_ratio),
                average_frame_rate: stream.avg_frame_rate.as_deref().and_then(parse_ratio),
                time_base: stream.time_base.as_deref().and_then(parse_ratio),
                bit_rate: stream
                    .bit_rate
                    .and_then(|rate| rate.trim().parse().ok())
                    .filter(|&rate| rate > 0),
                extradata_size: stream.extradata_size.unwrap_or(0),
                extradata_hash: stream.extradata_hash.filter(|hash| is_sha256(hash)),
                attached_picture: stream.disposition.attached_pic == Some(1),
                color_range: detail(stream.color_range, &mut truncated),
                color_space: detail(stream.color_space, &mut truncated),
                color_transfer: detail(stream.color_transfer, &mut truncated),
                color_primaries: detail(stream.color_primaries, &mut truncated),
                chroma_location: detail(stream.chroma_location, &mut truncated),
                field_order: detail(stream.field_order, &mut truncated),
                alpha_mode: detail(stream.tags.alpha_mode, &mut truncated),
                side_data: match stream.side_data_list {
                    None => Some(String::new()),
                    // serde_json orders object keys, so equal side data prints equally.
                    Some(list) => {
                        Some(list.to_string()).filter(|json| json.len() <= MAX_SIDE_DATA_LEN)
                    }
                },
                truncated,
            },
            labels: StreamLabels {
                title: bounded(stream.tags.title, MAX_TITLE_LEN),
                // FFprobe prints a missing tag as `[0][0][0][0]`.
                codec_tag: bounded(stream.codec_tag_string, MAX_CODEC_LEN)
                    .filter(|tag| tag.bytes().all(|b| b.is_ascii_alphanumeric())),
                default: stream.disposition.default == Some(1),
                forced: stream.disposition.forced == Some(1),
            },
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

/// A non-empty detail, trimmed. One longer than [`MAX_DETAIL_LEN`] is dropped and noted in
/// `truncated`, so that it counts as unknown rather than absent.
fn detail(value: Option<String>, truncated: &mut bool) -> Option<String> {
    let value = value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())?;
    if value.len() > MAX_DETAIL_LEN {
        *truncated = true;
        return None;
    }
    Some(value)
}

/// Whether `hash` is FFprobe's `SHA256:` followed by 64 lowercase hex digits.
fn is_sha256(hash: &str) -> bool {
    hash.strip_prefix("SHA256:").is_some_and(|digest| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

/// FFprobe prints ratios as `num/den` (`30000/1001`) or, for aspect ratios, `num:den`.
/// Zero on either side means unknown, as in `0/0` for an audio stream's frame rate.
fn parse_ratio(value: &str) -> Option<Ratio> {
    let (num, den) = value.trim().split_once(['/', ':'])?;
    let ratio = Ratio {
        num: num.parse().ok()?,
        den: den.parse().ok()?,
    };
    (ratio.num > 0 && ratio.den > 0).then_some(ratio)
}

/// FFprobe prints duration as a decimal string, or `N/A` when unknown.
fn parse_duration(value: &str) -> Option<f64> {
    value
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
}

/// A length written as `h:mm:ss.fraction`, as Matroska muxers tag each track.
fn parse_clock(value: &str) -> Option<f64> {
    let [hours, minutes, seconds] = value.trim().split(':').collect::<Vec<_>>()[..] else {
        return None;
    };
    let digits = |part: &str, dot: bool| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_digit() || (dot && b == b'.'))
    };
    if !(digits(hours, false) && digits(minutes, false) && digits(seconds, true)) {
        return None;
    }
    let (hours, minutes) = (hours.parse::<u32>().ok()?, minutes.parse::<u32>().ok()?);
    let seconds = parse_duration(seconds)?;
    (minutes < 60 && seconds < 60.0)
        .then(|| f64::from(hours) * 3600.0 + f64::from(minutes) * 60.0 + seconds)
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
    fn reads_the_details_a_join_compares() {
        // The shape the pinned FFprobe prints for an H.264 video and an AAC audio stream.
        let info = parse_probe_output(
            br#"{"streams":[
                {"index":0,"codec_name":"h264","codec_type":"video","profile":"High",
                 "width":1280,"height":720,"pix_fmt":"yuv420p","sample_aspect_ratio":"1:1",
                 "r_frame_rate":"30000/1001","avg_frame_rate":"24000/1001",
                 "time_base":"1/30000","bit_rate":"2500000"},
                {"index":1,"codec_name":"aac","codec_type":"audio","profile":"LC",
                 "sample_rate":"48000","channels":2,"channel_layout":"stereo",
                 "r_frame_rate":"0/0","avg_frame_rate":"0/0","time_base":"1/48000",
                 "bit_rate":"N/A"}],
                "format":{"format_name":"mov,mp4,m4a,3gp,3g2,mj2","duration":"2.0"}}"#,
        )
        .unwrap();
        let video = &info.streams[0].details;
        assert_eq!(video.profile.as_deref(), Some("High"));
        assert_eq!((video.width, video.height), (Some(1280), Some(720)));
        assert_eq!(video.pixel_format.as_deref(), Some("yuv420p"));
        assert_eq!(video.sample_aspect_ratio, Some(Ratio { num: 1, den: 1 }));
        assert_eq!(
            video.frame_rate,
            Some(Ratio {
                num: 30000,
                den: 1001
            })
        );
        assert_eq!(video.time_base, Some(Ratio { num: 1, den: 30000 }));
        assert_eq!(
            video.average_frame_rate,
            Some(Ratio {
                num: 24000,
                den: 1001
            })
        );
        assert_eq!(video.bit_rate, Some(2_500_000));
        assert_eq!(video.sample_rate, None);
        let audio = &info.streams[1].details;
        assert_eq!(audio.sample_rate, Some(48_000));
        assert_eq!(audio.channel_layout.as_deref(), Some("stereo"));
        assert_eq!(audio.frame_rate, None, "0/0 is unknown");
        assert_eq!(audio.average_frame_rate, None);
        assert_eq!(audio.bit_rate, None, "N/A is unknown");
        assert_eq!(
            audio.time_base,
            Some(Ratio {
                num: 1,
                den: 48_000
            })
        );
        assert_eq!(audio.width, None);
        assert_eq!(audio.extradata_size, 0);
        assert_eq!(audio.extradata_hash, None);
        assert!(!audio.attached_picture);
    }

    #[test]
    fn long_details_are_kept_or_marked_unknown() {
        // 17-channel layouts as FFmpeg names them: 72 bytes, differing in the last name.
        let named = |last: &str| {
            format!("17 channels (FL+FR+FC+LFE+BL+BR+FLC+FRC+BC+SL+SR+TC+TFL+TFC+TFR+TBL+{last})")
        };
        let output = format!(
            r#"{{"streams":[
                {{"index":0,"codec_type":"audio","channel_layout":"{}"}},
                {{"index":1,"codec_type":"audio","channel_layout":"{}"}},
                {{"index":2,"codec_type":"video","profile":"{}","tags":{{"alpha_mode":"1"}}}}],
                "format":{{"format_name":"wav"}}}}"#,
            named("TBC"),
            named("TBR"),
            "x".repeat(MAX_DETAIL_LEN + 1)
        );
        let info = parse_probe_output(output.as_bytes()).unwrap();
        let details: Vec<_> = info.streams.iter().map(|stream| &stream.details).collect();
        assert_eq!(
            details[0].channel_layout.as_deref(),
            Some(named("TBC").as_str())
        );
        assert_ne!(details[0].channel_layout, details[1].channel_layout);
        assert!(!details[0].truncated);
        assert_eq!(details[2].profile, None);
        assert!(details[2].truncated);
        assert_eq!(details[2].alpha_mode.as_deref(), Some("1"));
    }

    #[test]
    fn reads_the_length_a_matroska_muxer_tags_on_each_track() {
        let json = r#"{"streams":[
            {"index":0,"codec_type":"video","tags":{"DURATION":"00:00:03.000000000"}},
            {"index":1,"codec_type":"subtitle","duration":"1.5",
             "tags":{"DURATION":"01:02:03.500000000"}},
            {"index":2,"codec_type":"audio","tags":{"DURATION":"3.0"}}],
            "format":{"format_name":"matroska,webm","duration":"4.0"}}"#;
        let info = parse_probe_output(json.as_bytes()).unwrap();
        let tagged: Vec<_> = info
            .streams
            .iter()
            .map(|s| s.tagged_duration_seconds)
            .collect();
        assert_eq!(tagged, [Some(3.0), Some(3723.5), None]);
        assert_eq!(info.streams[0].duration_seconds, None);
        assert_eq!(info.streams[1].duration_seconds, Some(1.5));
        for refused in [
            "",
            "1:2",
            "0:60:00",
            "0:00:60",
            "-1:00:00",
            "0:0:1e3",
            "a:00:01",
            "0:00:01:0",
        ] {
            assert_eq!(parse_clock(refused), None, "{refused}");
        }
        assert_eq!(parse_clock(" 0:00:00.5 "), Some(0.5));
    }

    #[test]
    fn reads_colour_and_side_data() {
        let output = br#"{"streams":[
            {"index":0,"codec_type":"video","color_range":"tv","color_space":"bt2020nc",
             "color_transfer":"smpte2084","color_primaries":"bt2020","chroma_location":"left",
             "field_order":"progressive","side_data_list":[{"side_data_type":"Display Matrix",
             "rotation":90,"displaymatrix":"\n00000000: 0 -65536 0\n"}]},
            {"index":1,"codec_type":"video","side_data_list":[{"rotation":-90,
             "side_data_type":"Display Matrix"}]},
            {"index":2,"codec_type":"video"}],
            "format":{"format_name":"mp4"}}"#;
        let info = parse_probe_output(output).unwrap();
        let rotated = &info.streams[0].details;
        assert_eq!(rotated.color_range.as_deref(), Some("tv"));
        assert_eq!(rotated.color_space.as_deref(), Some("bt2020nc"));
        assert_eq!(rotated.color_transfer.as_deref(), Some("smpte2084"));
        assert_eq!(rotated.color_primaries.as_deref(), Some("bt2020"));
        assert_eq!(rotated.chroma_location.as_deref(), Some("left"));
        assert_eq!(rotated.field_order.as_deref(), Some("progressive"));
        let side_data = rotated.side_data.as_deref().unwrap();
        assert!(side_data.contains(r#""rotation":90"#), "{side_data}");
        // Keys are ordered, so the same side data always reads the same.
        assert!(side_data.find("displaymatrix") < side_data.find("side_data_type"));
        assert_ne!(info.streams[1].details.side_data, rotated.side_data);
        assert_eq!(info.streams[2].details.side_data.as_deref(), Some(""));
        // Side data too long to compare is unknown.
        let long = format!(
            r#"{{"streams":[{{"index":0,"codec_type":"video","side_data_list":[{{"x":"{}"}}]}}],
                "format":{{"format_name":"mp4"}}}}"#,
            "a".repeat(MAX_SIDE_DATA_LEN)
        );
        let info = parse_probe_output(long.as_bytes()).unwrap();
        assert_eq!(info.streams[0].details.side_data, None);
    }

    #[test]
    fn reads_titles_codec_tags_and_default_and_forced_flags() {
        let output = br#"{"streams":[
            {"index":0,"codec_name":"subrip","codec_type":"subtitle","codec_tag_string":"[0][0][0][0]",
             "tags":{"language":"ara","title":" Arabic, forced "},
             "disposition":{"default":0,"forced":1,"attached_pic":0}},
            {"index":1,"codec_type":"data","codec_tag_string":"wvtt",
             "disposition":{"default":1,"forced":0}},
            {"index":2,"codec_name":"ass","codec_type":"subtitle","tags":{"title":""}}],
            "format":{"format_name":"mov,mp4,m4a,3gp,3g2,mj2"}}"#;
        let info = parse_probe_output(output).unwrap();
        let labels: Vec<_> = info.streams.iter().map(|stream| &stream.labels).collect();
        assert_eq!(
            labels[0],
            &StreamLabels {
                title: Some("Arabic, forced".into()),
                codec_tag: None,
                default: false,
                forced: true,
            }
        );
        assert_eq!(info.streams[1].kind, StreamKind::Data);
        assert_eq!(labels[1].codec_tag.as_deref(), Some("wvtt"));
        assert!(labels[1].default && !labels[1].forced);
        assert_eq!(labels[2], &StreamLabels::default());
        // Labels tell tracks apart; joining compares only the details.
        assert!(SHOW_ENTRIES.contains("stream_disposition=attached_pic,default,forced"));
    }

    #[test]
    fn reads_setup_data_and_cover_pictures() {
        let hash = format!("SHA256:{}", "0123456789abcdef".repeat(4));
        let output = format!(
            r#"{{"streams":[
                {{"index":0,"codec_name":"aac","codec_type":"audio","extradata_size":5,
                 "extradata_hash":"{hash}","disposition":{{"attached_pic":0}}}},
                {{"index":1,"codec_name":"mjpeg","codec_type":"video",
                 "disposition":{{"attached_pic":1}}}},
                {{"index":2,"codec_name":"h264","codec_type":"video","extradata_size":40,
                 "extradata_hash":"MD5:0123"}},
                {{"index":3,"codec_name":"h264","codec_type":"video","extradata_size":40,
                 "extradata_hash":"SHA256:0123456789ABCDEF"}}],
                "format":{{"format_name":"mov,mp4,m4a,3gp,3g2,mj2"}}}}"#
        );
        let info = parse_probe_output(output.as_bytes()).unwrap();
        let details: Vec<_> = info.streams.iter().map(|stream| &stream.details).collect();
        assert_eq!(details[0].extradata_size, 5);
        assert_eq!(details[0].extradata_hash.as_deref(), Some(hash.as_str()));
        assert!(!details[0].attached_picture);
        assert_eq!(
            (
                details[1].extradata_size,
                details[1].extradata_hash.as_deref()
            ),
            (0, None)
        );
        assert!(details[1].attached_picture);
        // Setup data whose hash is missing or not a SHA-256 digest is unknown.
        assert_eq!(
            (
                details[2].extradata_size,
                details[2].extradata_hash.as_deref()
            ),
            (40, None)
        );
        assert_eq!(details[3].extradata_hash, None);
    }

    #[test]
    fn unusable_details_are_left_out() {
        let info = parse_probe_output(
            br#"{"streams":[{"index":0,"codec_type":"video","width":0,"height":-1,
                 "sample_rate":"N/A","r_frame_rate":"30/0","time_base":"x/y",
                 "sample_aspect_ratio":"0:1","pix_fmt":"  ",
                 "profile":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"}],
                 "format":{"format_name":"mp4"}}"#,
        );
        // A negative height is not a u32, so the whole output is malformed.
        assert!(matches!(info, Err(ProbeError::Malformed(_))));
        let info = parse_probe_output(
            br#"{"streams":[{"index":0,"codec_type":"video","width":0,
                 "sample_rate":"N/A","r_frame_rate":"30/0","time_base":"x/y",
                 "sample_aspect_ratio":"0:1","pix_fmt":"  "}],
                 "format":{"format_name":"mp4"}}"#,
        )
        .unwrap();
        // Blank and unusable values are unknown; none of them was too long to keep.
        assert_eq!(
            info.streams[0].details,
            StreamDetails {
                side_data: Some(String::new()),
                ..StreamDetails::default()
            }
        );
        assert_eq!(parse_ratio("16:9"), Some(Ratio { num: 16, den: 9 }));
        assert_eq!(parse_ratio("25"), None);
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
        assert!(args.windows(2).any(|w| w == ["-show_data_hash", "SHA256"]));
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
            // Every stream reports the parameters a join compares.
            for stream in &info.streams {
                let details = &stream.details;
                assert!(details.time_base.is_some(), "{name}: {details:?}");
                match stream.kind {
                    StreamKind::Audio => {
                        assert!(details.sample_rate.is_some(), "{name}: {details:?}");
                        // AAC always has setup data (its AudioSpecificConfig).
                        assert!(details.extradata_size > 0, "{name}: {details:?}");
                        assert!(details.extradata_hash.is_some(), "{name}: {details:?}");
                    }
                    StreamKind::Video => {
                        assert!(details.width.is_some() && details.height.is_some());
                        assert!(details.pixel_format.is_some() && details.frame_rate.is_some());
                    }
                    _ => {}
                }
            }
            assert!(
                info.duration_seconds
                    .is_some_and(|d| (0.75..=1.25).contains(&d))
            );
        }
        let (ok, info) = probe("invalid_not_mp4.mp4");
        assert!(!ok);
        assert_eq!(info, Err(ProbeError::NoContainer));

        // Two FLAC files with the same format, sample rate and channels but different
        // setup data (FLAC's STREAMINFO holds the length and a checksum of the audio):
        // only the setup data hash tells them apart.
        let ffmpeg = Path::new(&ffprobe).with_file_name("ffmpeg.exe");
        let dir = std::env::temp_dir().join(format!("convertit-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut details = Vec::new();
        for (name, tone) in [
            ("a.flac", "sine=f=440:d=0.5"),
            ("b.flac", "sine=f=880:d=0.7"),
        ] {
            let output = dir.join(name);
            let status = std::process::Command::new(&ffmpeg)
                .args([
                    "-v", "error", "-nostdin", "-f", "lavfi", "-i", tone, "-c:a", "flac", "-y",
                ])
                .arg(&output)
                .status()
                .unwrap();
            assert!(status.success());
            let probed = std::process::Command::new(&ffprobe)
                .args(probe_args(&output).unwrap())
                .output()
                .unwrap();
            let info = parse_probe_output(&probed.stdout).unwrap();
            details.push(info.streams[0].details.clone());
        }
        let _ = std::fs::remove_dir_all(&dir);
        let [first, second] = &details[..] else {
            unreachable!()
        };
        assert!(first.extradata_hash.is_some() && second.extradata_hash.is_some());
        assert_ne!(first.extradata_hash, second.extradata_hash);
        let without_hash = |details: &StreamDetails| StreamDetails {
            extradata_hash: None,
            ..details.clone()
        };
        assert_eq!(without_hash(first), without_hash(second));

        // A rotated copy differs only in its side data; a colour-tagged clip in its colour.
        let dir = std::env::temp_dir().join(format!("convertit-probe-v-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let status = std::process::Command::new(&ffmpeg)
                .args(["-v", "error", "-nostdin"])
                .args(args)
                .current_dir(&dir)
                .status()
                .unwrap();
            assert!(status.success(), "{args:?}");
        };
        let clip = "testsrc2=s=64x48:d=0.3";
        run(&[
            "-f",
            "lavfi",
            "-i",
            clip,
            "-c:v",
            "mpeg4",
            "-y",
            "plain.mp4",
        ]);
        run(&[
            "-display_rotation",
            "90",
            "-i",
            "plain.mp4",
            "-c",
            "copy",
            "-y",
            "turned.mp4",
        ]);
        run(&[
            "-f",
            "lavfi",
            "-i",
            clip,
            "-c:v",
            "mpeg4",
            "-color_range",
            "tv",
            "-colorspace",
            "bt2020nc",
            "-movflags",
            "+write_colr",
            "-y",
            "tagged.mp4",
        ]);
        let video = |name: &str| {
            let probed = std::process::Command::new(&ffprobe)
                .args(probe_args(&dir.join(name)).unwrap())
                .output()
                .unwrap();
            parse_probe_output(&probed.stdout).unwrap().streams[0]
                .details
                .clone()
        };
        let (plain, turned, tagged) =
            (video("plain.mp4"), video("turned.mp4"), video("tagged.mp4"));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            turned
                .side_data
                .as_deref()
                .unwrap()
                .contains(r#""rotation":90"#)
        );
        assert_eq!(plain.side_data.as_deref(), Some(""));
        let without_side_data = |details: &StreamDetails| StreamDetails {
            side_data: None,
            ..details.clone()
        };
        assert_eq!(without_side_data(&plain), without_side_data(&turned));
        assert_eq!(tagged.color_range.as_deref(), Some("tv"));
        assert_eq!(tagged.color_space.as_deref(), Some("bt2020nc"));
        assert_ne!(plain.color_space, tagged.color_space);

        // Transparent and opaque VP9 clips: only WebM's alpha_mode tag tells them apart,
        // and the join check refuses them in either order. Convertit's engine cannot encode
        // VP9, so they are committed fixtures (fixtures/webm/make_fixtures.py).
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("fixtures")
            .join("webm");
        let info = |name: &str| {
            let probed = std::process::Command::new(&ffprobe)
                .args(probe_args(&dir.join(name)).unwrap())
                .output()
                .unwrap();
            parse_probe_output(&probed.stdout).unwrap()
        };
        let (clear, solid) = (info("clear.webm"), info("solid.webm"));
        assert_eq!(clear.streams[0].details.alpha_mode.as_deref(), Some("1"));
        assert_eq!(solid.streams[0].details.alpha_mode, None);
        use crate::media_join::check;
        assert!(check(&[("clear.webm", &clear), ("solid.webm", &solid)]).is_err());
        assert!(check(&[("solid.webm", &solid), ("clear.webm", &clear)]).is_err());
        assert_eq!(check(&[("a.webm", &clear), ("b.webm", &clear)]), Ok(()));
    }
}
