//! Plans one video conversion: MP4 with H.264 from Windows' own encoder, and the source's
//! audio copied or encoded to AAC (#23, docs/architecture/video-encoding.md).
//!
//! Everything here is pure, like `media_convert`: it picks the streams, sizes the picture,
//! sets the bitrate and builds the fixed FFmpeg argument vector. Running FFmpeg, checking
//! the output and publishing it are separate steps.

use std::ffi::OsString;
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::media_convert::prefixed;
use crate::media_probe::{MediaInfo, Ratio, StreamInfo, StreamKind};

/// How hard a conversion compresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Quality {
    /// 0.08 bits per pixel per frame, at most 85% of the source's video bitrate.
    Balanced,
    /// 0.045 bits per pixel per frame, at most 60% of the source's video bitrate.
    Smaller,
}

/// The largest picture a conversion makes, by its shorter side, so a portrait video is
/// capped like a landscape one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SizeCap {
    #[serde(rename = "1080p")]
    P1080,
    #[serde(rename = "720p")]
    P720,
    #[serde(rename = "480p")]
    P480,
}

impl SizeCap {
    fn lines(self) -> u64 {
        match self {
            Self::P1080 => 1080,
            Self::P720 => 720,
            Self::P480 => 480,
        }
    }
}

/// A video conversion's settings, stored as `{"video":"balanced"}` or
/// `{"video":"smaller","maxSize":"720p"}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VideoPreset {
    pub video: Quality,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_size: Option<SizeCap>,
}

/// Video codecs the engine decodes. FFmpeg's own AV1 decoder needs a hardware accelerator.
const DECODABLE: [&str; 5] = ["h264", "hevc", "mpeg4", "vp8", "vp9"];
/// Audio an MP4 file holds as it is, and that common players read. MP3 also needs a sample
/// rate of at least 16 kHz, which FFmpeg's MP4 muxer requires.
const COPIED_AUDIO: [&str; 4] = ["aac", "mp3", "ac3", "eac3"];
const MP3_MIN_RATE: u32 = 16_000;
const MIN_BITRATE: u64 = 250_000;
const MAX_BITRATE: u64 = 20_000_000;
/// Used for a source whose audio bitrate is unknown, when estimating its video bitrate.
const ASSUMED_AUDIO_BITRATE: u64 = 160_000;

/// What happens to one audio track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodec {
    Copy,
    /// Encoded to AAC at this many kbit/s.
    Aac(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioPlan {
    pub index: u32,
    pub codec: AudioCodec,
}

/// A source stream the output does not carry, for the notice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dropped {
    pub index: u32,
    pub kind: StreamKind,
    pub codec: Option<String>,
    /// A cover picture stored as a video stream.
    pub cover: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoPlan {
    /// The video stream converted.
    pub video: u32,
    /// The output picture, upright, with both sides even.
    pub width: u32,
    pub height: u32,
    /// The H.264 target, in bits a second.
    pub bitrate: u64,
    /// Every audio track, in the source's order.
    pub audio: Vec<AudioPlan>,
    pub dropped: Vec<Dropped>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {
    RelativePath,
    /// The file has no video stream other than cover art.
    NoVideo,
    /// The engine cannot decode this video codec.
    UnsupportedVideo(Option<String>),
    /// FFprobe gave no usable picture size, or a side under two pixels.
    UnknownSize,
    /// The stream's side data was too long to keep, so whether it is turned is unknown.
    UnknownRotation,
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RelativePath => f.write_str("The file path is not absolute."),
            Self::NoVideo => f.write_str("This file has no video to convert."),
            Self::UnsupportedVideo(codec) => write!(
                f,
                "Convertit cannot read {} video.",
                codec.as_deref().map_or("this".into(), str::to_uppercase)
            ),
            Self::UnknownSize => f.write_str("The video's picture size is unknown."),
            Self::UnknownRotation => {
                f.write_str("Convertit cannot tell which way up this video is.")
            }
        }
    }
}

impl std::error::Error for PlanError {}

/// Plans the conversion of `info`'s first video stream with `preset`. `source_bytes`, the
/// source file's size, estimates the video bitrate when the container does not record it.
pub fn plan(
    info: &MediaInfo,
    preset: VideoPreset,
    source_bytes: Option<u64>,
) -> Result<VideoPlan, PlanError> {
    let video = info
        .streams
        .iter()
        .find(|stream| stream.kind == StreamKind::Video && !stream.details.attached_picture)
        .ok_or(PlanError::NoVideo)?;
    let codec = video.codec.as_deref().unwrap_or_default();
    if !DECODABLE.contains(&codec) {
        return Err(PlanError::UnsupportedVideo(video.codec.clone()));
    }
    let (Some(width), Some(height)) = (video.details.width, video.details.height) else {
        return Err(PlanError::UnknownSize);
    };
    // An even side under two pixels would be an upscale.
    if width < 2 || height < 2 {
        return Err(PlanError::UnknownSize);
    }
    let (width, height) = if quarter_turned(video)? {
        (height, width)
    } else {
        (width, height)
    };
    let (width, height) = fit(width, height, preset.max_size);

    let audio: Vec<AudioPlan> = info
        .audio_streams()
        .map(|stream| AudioPlan {
            index: stream.index,
            codec: match stream.codec.as_deref() {
                Some("mp3")
                    if stream
                        .details
                        .sample_rate
                        .is_none_or(|rate| rate < MP3_MIN_RATE) =>
                {
                    aac_for(stream)
                }
                Some(codec) if COPIED_AUDIO.contains(&codec) => AudioCodec::Copy,
                _ => aac_for(stream),
            },
        })
        .collect();
    let dropped = info
        .streams
        .iter()
        .filter(|stream| stream.index != video.index && stream.kind != StreamKind::Audio)
        .map(|stream| Dropped {
            index: stream.index,
            kind: stream.kind,
            codec: stream.codec.clone(),
            cover: stream.details.attached_picture,
        })
        .collect();
    let source_bitrate = video
        .details
        .bit_rate
        .or_else(|| estimated_video_bitrate(info, source_bytes));
    Ok(VideoPlan {
        video: video.index,
        width,
        height,
        bitrate: bitrate(
            preset.video,
            width,
            height,
            frame_rate(video),
            source_bitrate,
        ),
        audio,
        dropped,
    })
}

/// AAC for an audio track that cannot be copied: 384 kbit/s for more than two channels,
/// otherwise 160.
fn aac_for(stream: &StreamInfo) -> AudioCodec {
    if stream.channels.is_some_and(|channels| channels > 2) {
        AudioCodec::Aac(384)
    } else {
        AudioCodec::Aac(160)
    }
}

/// Whether the stream's display matrix turns it a quarter turn, so it shows with its width
/// and height swapped. FFmpeg applies the turn when it converts. The probe drops side data
/// too long to keep; the turn is then unknown, and planning the stored size could stretch
/// the upright picture, so that is an error.
fn quarter_turned(stream: &StreamInfo) -> Result<bool, PlanError> {
    Ok(rotations(stream)?
        .iter()
        .any(|degrees| (degrees.abs().round() as i64) % 180 == 90))
}

/// Whether FFmpeg shows the stream differently from how it is stored: any display matrix
/// other than the identity, so a half turn and a flip count too. A flip alone is reported
/// with a rotation of 0, so the matrix itself is read when FFprobe prints it, and the
/// rotation otherwise. Unknown side data is an error, as for `quarter_turned`.
pub fn turned(stream: &StreamInfo) -> Result<bool, PlanError> {
    const IDENTITY: [i64; 9] = [65536, 0, 0, 0, 65536, 0, 0, 0, 1 << 30];
    let side_data = stream
        .details
        .side_data
        .as_deref()
        .ok_or(PlanError::UnknownRotation)?;
    if side_data.is_empty() {
        return Ok(false);
    }
    let Ok(serde_json::Value::Array(list)) = serde_json::from_str(side_data) else {
        return Err(PlanError::UnknownRotation);
    };
    for item in &list {
        // FFprobe prints the matrix as three lines, "00000000: a b c", with an offset first.
        if let Some(matrix) = item.get("displaymatrix") {
            let numbers: Option<Vec<i64>> = matrix
                .as_str()
                .ok_or(PlanError::UnknownRotation)?
                .lines()
                .filter(|line| !line.trim().is_empty())
                .flat_map(|line| match line.split_once(':') {
                    Some((_, values)) => {
                        values.split_whitespace().map(|n| n.parse().ok()).collect()
                    }
                    None => vec![None],
                })
                .collect();
            match numbers {
                Some(numbers) if numbers.len() == 9 => {
                    if numbers != IDENTITY {
                        return Ok(true);
                    }
                }
                _ => return Err(PlanError::UnknownRotation),
            }
        } else if let Some(degrees) = item.get("rotation").and_then(serde_json::Value::as_f64)
            && (degrees.abs().round() as i64) % 360 != 0
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The turns, in degrees, that the stream's display matrices record.
fn rotations(stream: &StreamInfo) -> Result<Vec<f64>, PlanError> {
    let side_data = stream
        .details
        .side_data
        .as_deref()
        .ok_or(PlanError::UnknownRotation)?;
    if side_data.is_empty() {
        return Ok(Vec::new());
    }
    let Ok(serde_json::Value::Array(list)) = serde_json::from_str(side_data) else {
        return Err(PlanError::UnknownRotation);
    };
    Ok(list
        .iter()
        .filter_map(|item| item.get("rotation")?.as_f64())
        .collect())
}

/// The output size for an upright `width` × `height` picture: never larger, scaled down so
/// its shorter side meets `cap`, with the aspect ratio kept and both sides rounded down to
/// even numbers, as H.264's 4:2:0 needs. Both sides must be at least 2.
pub fn fit(width: u32, height: u32, cap: Option<SizeCap>) -> (u32, u32) {
    let (width, height) = (u64::from(width), u64::from(height));
    let short = width.min(height);
    let (width, height) = match cap.map(SizeCap::lines) {
        Some(lines) if short > lines => (width * lines / short, height * lines / short),
        _ => (width, height),
    };
    // Never larger than the side it came from, so it fits in a u32. A side of at least 2
    // scaled so the shorter side is at least 480 stays at least 2.
    let even = |side: u64| (side & !1) as u32;
    (even(width), even(height))
}

/// Frames a second for sizing the bitrate: the average rate, or the nominal one, kept
/// between 1 and 60 (faster video needs little more data a second); 30 when unknown.
fn frame_rate(stream: &StreamInfo) -> f64 {
    let rate = |ratio: Option<Ratio>| {
        ratio
            .map(|r| f64::from(r.num) / f64::from(r.den))
            .filter(|fps| fps.is_finite() && *fps > 0.0 && *fps <= 240.0)
    };
    rate(stream.details.average_frame_rate)
        .or_else(|| rate(stream.details.frame_rate))
        .map_or(30.0, |fps| fps.clamp(1.0, 60.0))
}

/// The source's video bitrate from its size and length, less its audio.
fn estimated_video_bitrate(info: &MediaInfo, source_bytes: Option<u64>) -> Option<u64> {
    let seconds = info
        .duration_seconds
        .filter(|s| s.is_finite() && *s > 0.0)?;
    let total = (source_bytes? as f64 * 8.0 / seconds) as u64;
    let audio: u64 = info
        .audio_streams()
        .map(|stream| stream.details.bit_rate.unwrap_or(ASSUMED_AUDIO_BITRATE))
        .fold(0, u64::saturating_add);
    total.checked_sub(audio).filter(|&rate| rate > 0)
}

/// The H.264 target for a `width` × `height` picture at `fps`: the preset's bits per
/// pixel, at most its share of `source_bitrate` when known, then kept within 250 kbit/s
/// to 20 Mbit/s.
pub fn bitrate(quality: Quality, width: u32, height: u32, fps: f64, source: Option<u64>) -> u64 {
    let (per_pixel, share) = match quality {
        Quality::Balanced => (0.08, 0.85),
        Quality::Smaller => (0.045, 0.60),
    };
    let target = per_pixel * f64::from(width) * f64::from(height) * fps;
    let target = match source {
        Some(source) => target.min(source as f64 * share),
        None => target,
    };
    (target.round() as u64).clamp(MIN_BITRATE, MAX_BITRATE)
}

/// The complete FFmpeg argument vector. `output` is the reserved temporary file, which
/// FFmpeg overwrites in place (`-y`); both paths get the `file:` prefix, and the muxer is
/// named because the temporary name has no media extension. The job calls
/// `ffmpeg_args_with`; this is the plain conversion's arguments, which the tests compare.
#[cfg(test)]
pub fn ffmpeg_args(
    plan: &VideoPlan,
    input: &Path,
    output: &Path,
) -> Result<Vec<OsString>, PlanError> {
    ffmpeg_args_with(plan, input, output, &Picture::Scaled)
}

/// What is done to the picture besides scaling it to the plan's size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Picture {
    Scaled,
    /// Filters applied after scaling, such as `subtitles=...`, already escaped for the
    /// filter graph.
    ScaledThen(String),
    /// Subtitle stream `subtitles` of the input, a picture track, laid over the picture at
    /// the stored size before scaling.
    Overlaid {
        subtitles: u32,
    },
}

/// `ffmpeg_args`, with `picture` saying what else is done to the picture.
pub fn ffmpeg_args_with(
    plan: &VideoPlan,
    input: &Path,
    output: &Path,
    picture: &Picture,
) -> Result<Vec<OsString>, PlanError> {
    if !input.is_absolute() || !output.is_absolute() {
        return Err(PlanError::RelativePath);
    }
    let mut args: Vec<OsString> = [
        "-hide_banner",
        "-nostdin",
        "-v",
        "error",
        "-nostats",
        "-progress",
        "pipe:1",
        "-protocol_whitelist",
        "file",
        "-i",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    args.push(prefixed(input));
    let mut push = |values: &[&str]| args.extend(values.iter().map(OsString::from));
    let scale = format!("scale={}:{}", plan.width, plan.height);
    let video_filter = match picture {
        Picture::Scaled => Some(scale),
        Picture::ScaledThen(filters) => Some(format!("{scale},{filters}")),
        // The video keeps going after the last picture (`pass`), so the output is as long
        // as the video.
        Picture::Overlaid { subtitles } => {
            push(&[
                "-filter_complex",
                &format!(
                    "[0:{}][0:{subtitles}]overlay=eof_action=pass,{scale}[video]",
                    plan.video
                ),
            ]);
            None
        }
    };
    match video_filter {
        Some(_) => push(&["-map", &format!("0:{}", plan.video)]),
        None => push(&["-map", "[video]"]),
    }
    for audio in &plan.audio {
        push(&["-map", &format!("0:{}", audio.index)]);
    }
    // MP4 would hold chapters as an extra text track, which the plan does not have.
    push(&["-map_chapters", "-1"]);
    if let Some(filter) = &video_filter {
        push(&["-vf", filter]);
    }
    push(&[
        // Variable frame rate stays variable: no frame is repeated or dropped.
        "-fps_mode",
        "passthrough",
        "-c:v",
        "h264_mf",
        "-hw_encoding",
        "0",
        "-rate_control",
        "u_vbr",
        "-b:v",
        &plan.bitrate.to_string(),
        "-force_key_frames",
        "expr:gte(t,n_forced*2)",
        "-pix_fmt",
        "nv12",
    ]);
    for (position, audio) in plan.audio.iter().enumerate() {
        let codec = format!("-c:a:{position}");
        match audio.codec {
            AudioCodec::Copy => push(&[&codec, "copy"]),
            AudioCodec::Aac(kbps) => push(&[
                &codec,
                "aac",
                &format!("-b:a:{position}"),
                &format!("{kbps}k"),
            ]),
        }
    }
    // A timecode tag copied from the source would make the MP4 muxer add a timecode track.
    push(&[
        "-write_tmcd",
        "0",
        "-movflags",
        "+faststart",
        "-f",
        "mp4",
        "-y",
    ]);
    args.push(prefixed(output));
    Ok(args)
}

/// The notice for streams the output does not carry, such as "Not carried over: 2
/// subtitle tracks (SUBRIP, MOV_TEXT), 1 data track (BIN_DATA)."; `None` when nothing was
/// dropped.
pub fn dropped_note(dropped: &[Dropped]) -> Option<String> {
    let group = |d: &Dropped| match d.kind {
        _ if d.cover => 0,
        StreamKind::Video => 1,
        StreamKind::Subtitle => 2,
        StreamKind::Data => 3,
        StreamKind::Attachment => 4,
        _ => 5,
    };
    let groups: Vec<String> = [
        ("cover picture", "cover pictures"),
        ("other video track", "other video tracks"),
        ("subtitle track", "subtitle tracks"),
        ("data track", "data tracks"),
        ("attachment", "attachments"),
        ("other track", "other tracks"),
    ]
    .into_iter()
    .enumerate()
    .filter_map(|(position, (one, many))| {
        let of_kind: Vec<&Dropped> = dropped.iter().filter(|d| group(d) == position).collect();
        if of_kind.is_empty() {
            return None;
        }
        let mut codecs: Vec<String> = Vec::new();
        for codec in of_kind.iter().filter_map(|d| d.codec.as_deref()) {
            let codec = codec.to_uppercase();
            if !codecs.contains(&codec) {
                codecs.push(codec);
            }
        }
        let name = if of_kind.len() == 1 { one } else { many };
        let codecs = if codecs.is_empty() {
            String::new()
        } else {
            format!(" ({})", codecs.join(", "))
        };
        Some(format!("{} {name}{codecs}", of_kind.len()))
    })
    .collect();
    (!groups.is_empty()).then(|| format!("Not carried over: {}.", groups.join(", ")))
}

/// The most a copied track whose rate FFprobe does not report is taken to need: E-AC-3 at
/// its highest, an independent and a dependent substream of 4,096-byte one-block frames at
/// 48 kHz. The other copied codecs stay below it.
const COPIED_AUDIO_CEILING: u64 = 12_288_000;
/// Room for the MP4 header, whose sample tables grow with the length.
const HEADER_ROOM: u64 = 1024 * 1024;

/// A duration that is finite and above zero; anything else counts as unknown.
fn positive(seconds: Option<f64>) -> Option<f64> {
    seconds.filter(|s| s.is_finite() && *s > 0.0)
}

/// The length FFprobe gives the stream `index` of `info`, if positive.
fn stream_length(info: &MediaInfo, index: u32) -> Option<f64> {
    let stream = info.streams.iter().find(|stream| stream.index == index);
    positive(stream.and_then(|stream| stream.duration_seconds))
}

/// The most the output may take, for the free-space check, over the longer of the file's
/// and the video's length: half again the video target (an unconstrained bitrate can run
/// over), each encoded track at its rate, and each copied track at its source rate. A
/// copied track whose rate is unknown counts at [`COPIED_AUDIO_CEILING`], though all such
/// tracks together never at more than the whole source file (`source_bytes`). `None` when
/// the length is unknown.
pub fn size_estimate(
    plan: &VideoPlan,
    source: &MediaInfo,
    source_bytes: Option<u64>,
) -> Option<u64> {
    let video = source
        .streams
        .iter()
        .find(|stream| stream.index == plan.video);
    let seconds = [
        positive(source.duration_seconds),
        positive(video.and_then(|stream| stream.duration_seconds)),
    ]
    .into_iter()
    .flatten()
    .reduce(f64::max)?;
    let mut rate = plan.bitrate as f64 * 1.5;
    let mut unknown = 0_u32;
    for track in &plan.audio {
        match track.codec {
            AudioCodec::Aac(kbps) => rate += f64::from(kbps) * 1000.0,
            AudioCodec::Copy => match source
                .streams
                .iter()
                .find(|stream| stream.index == track.index)
                .and_then(|stream| stream.details.bit_rate)
            {
                Some(bits) => rate += bits as f64,
                None => unknown += 1,
            },
        }
    }
    let mut bits = seconds * rate;
    if unknown > 0 {
        let ceiling = seconds * f64::from(unknown) * COPIED_AUDIO_CEILING as f64;
        bits += source_bytes.map_or(ceiling, |bytes| ceiling.min(bytes as f64 * 8.0));
    }
    // A cast from a float past u64's range saturates, which over-reserves.
    let bytes = (bits / 8.0).ceil() as u64;
    Some(bytes.saturating_add(HEADER_ROOM))
}

#[derive(Debug, Clone, PartialEq)]
pub enum ValidationError {
    /// The output must hold one video stream and the planned audio tracks, nothing else.
    UnexpectedStreams {
        video: usize,
        audio: usize,
        other: usize,
    },
    WrongVideo {
        found: Option<String>,
    },
    WrongSize {
        expected: (u32, u32),
        found: (Option<u32>, Option<u32>),
    },
    WrongAudio {
        track: usize,
        expected: String,
        found: Option<String>,
    },
    WrongChannels {
        track: usize,
        expected: u32,
        found: Option<u32>,
    },
    MissingDuration,
    DurationMismatch {
        expected: f64,
        found: f64,
    },
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("The converted file did not pass its check: ")?;
        let unknown = |value: Option<u32>| value.map_or("?".into(), |v| v.to_string());
        match self {
            Self::UnexpectedStreams {
                video,
                audio,
                other,
            } => write!(
                f,
                "it has {video} video, {audio} audio and {other} other tracks."
            ),
            Self::WrongVideo { found } => write!(
                f,
                "its video is {} instead of H.264.",
                found.as_deref().unwrap_or("unknown")
            ),
            Self::WrongSize { expected, found } => write!(
                f,
                "its picture is {} × {} instead of {} × {}.",
                unknown(found.0),
                unknown(found.1),
                expected.0,
                expected.1
            ),
            Self::WrongAudio {
                track,
                expected,
                found,
            } => write!(
                f,
                "audio track {} is {} instead of {expected}.",
                track + 1,
                found.as_deref().unwrap_or("unknown")
            ),
            Self::WrongChannels {
                track,
                expected,
                found,
            } => write!(
                f,
                "audio track {} has {} channels instead of {expected}.",
                track + 1,
                unknown(*found)
            ),
            Self::MissingDuration => f.write_str("its length is unknown."),
            Self::DurationMismatch { expected, found } => write!(
                f,
                "it is {found:.2} s long instead of about {expected:.2} s."
            ),
        }
    }
}

impl std::error::Error for ValidationError {}

/// How far the output's length may differ from the source's: a quarter of a second, or
/// 0.5% for long files.
pub fn duration_tolerance(expected: f64) -> f64 {
    (expected * 0.005).max(0.25)
}

/// Checks the FFprobe details of a finished output against `plan` and its `source`: one
/// H.264 stream of the planned size, the planned audio tracks in order (copied ones keep
/// their codec, the rest are AAC), nothing else, and the source's length within
/// [`duration_tolerance`].
pub fn validate_output(
    plan: &VideoPlan,
    source: &MediaInfo,
    output: &MediaInfo,
) -> Result<(), ValidationError> {
    let video: Vec<&StreamInfo> = output
        .streams
        .iter()
        .filter(|stream| stream.kind == StreamKind::Video)
        .collect();
    let audio: Vec<&StreamInfo> = output.audio_streams().collect();
    let other = output.streams.len() - video.len() - audio.len();
    let [video] = video.as_slice() else {
        return Err(ValidationError::UnexpectedStreams {
            video: video.len(),
            audio: audio.len(),
            other,
        });
    };
    if audio.len() != plan.audio.len() || other != 0 {
        return Err(ValidationError::UnexpectedStreams {
            video: 1,
            audio: audio.len(),
            other,
        });
    }
    if video.codec.as_deref() != Some("h264") {
        return Err(ValidationError::WrongVideo {
            found: video.codec.clone(),
        });
    }
    let found = (video.details.width, video.details.height);
    if found != (Some(plan.width), Some(plan.height)) {
        return Err(ValidationError::WrongSize {
            expected: (plan.width, plan.height),
            found,
        });
    }
    for (track, (planned, made)) in plan.audio.iter().zip(&audio).enumerate() {
        let source_track = source
            .streams
            .iter()
            .find(|stream| stream.index == planned.index);
        let expected = match planned.codec {
            AudioCodec::Aac(_) => Some("aac"),
            AudioCodec::Copy => source_track.and_then(|stream| stream.codec.as_deref()),
        };
        if made.codec.as_deref() != expected {
            return Err(ValidationError::WrongAudio {
                track,
                expected: expected.unwrap_or("unknown").to_string(),
                found: made.codec.clone(),
            });
        }
        // Neither copying nor encoding changes the channel count, so a track out of place
        // shows here even when the codecs match.
        if let Some(expected) = source_track.and_then(|stream| stream.channels)
            && made.channels != Some(expected)
        {
            return Err(ValidationError::WrongChannels {
                track,
                expected,
                found: made.channels,
            });
        }
    }
    // Lengths are compared like for like. The output's video always has a length of its
    // own; it is compared with the source video's, which copied audio running longer does
    // not hide. In Matroska the video has no length of its own but the muxer usually tags
    // one; without that, the whole files are compared, though subtitles that outlast the
    // video make the source file longer. A source of unknown length leaves nothing to
    // compare.
    let video_length =
        stream_length(output, video.index).ok_or(ValidationError::MissingDuration)?;
    let source_video = stream_length(source, plan.video).or_else(|| {
        let stream = source.streams.iter().find(|s| s.index == plan.video);
        positive(stream.and_then(|stream| stream.tagged_duration_seconds))
    });
    let (expected, found) = match source_video {
        Some(expected) => (Some(expected), video_length),
        None => match positive(source.duration_seconds) {
            Some(expected) => (
                Some(expected),
                positive(output.duration_seconds).ok_or(ValidationError::MissingDuration)?,
            ),
            None => (None, video_length),
        },
    };
    if let Some(expected) = expected {
        // Written so that a NaN difference fails the check instead of passing it.
        let within = (found - expected).abs() <= duration_tolerance(expected);
        if !within {
            return Err(ValidationError::DurationMismatch { expected, found });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn stream(index: u32, kind: StreamKind, codec: &str) -> StreamInfo {
        StreamInfo {
            index,
            kind,
            codec: Some(codec.into()),
            channels: None,
            language: None,
            duration_seconds: Some(10.0),
            tagged_duration_seconds: None,
            details: Default::default(),
            labels: Default::default(),
        }
    }

    fn video(index: u32, codec: &str, width: u32, height: u32) -> StreamInfo {
        let mut stream = stream(index, StreamKind::Video, codec);
        stream.details.width = Some(width);
        stream.details.height = Some(height);
        stream.details.frame_rate = Some(Ratio { num: 30, den: 1 });
        stream.details.side_data = Some(String::new());
        stream
    }

    fn audio(index: u32, codec: &str, channels: u32) -> StreamInfo {
        let mut stream = stream(index, StreamKind::Audio, codec);
        stream.channels = Some(channels);
        stream.details.sample_rate = Some(44_100);
        stream
    }

    fn media(streams: Vec<StreamInfo>) -> MediaInfo {
        MediaInfo {
            container: "matroska,webm".into(),
            duration_seconds: Some(10.0),
            streams,
        }
    }

    const BALANCED: VideoPreset = VideoPreset {
        video: Quality::Balanced,
        max_size: None,
    };

    #[test]
    fn never_upscales_and_keeps_sides_even() {
        let cap = |c| Some(c);
        assert_eq!(fit(1920, 1080, cap(SizeCap::P720)), (1280, 720));
        assert_eq!(fit(1080, 1920, cap(SizeCap::P720)), (720, 1280));
        assert_eq!(fit(3840, 2160, cap(SizeCap::P1080)), (1920, 1080));
        assert_eq!(fit(1440, 1080, cap(SizeCap::P480)), (640, 480));
        assert_eq!(fit(640, 360, cap(SizeCap::P1080)), (640, 360));
        assert_eq!(fit(641, 361, None), (640, 360));
        assert_eq!(fit(2, 3, None), (2, 2));
        // 1000 × 562.5 rounds down to 1000 × 562.
        assert_eq!(fit(1280, 720, cap(SizeCap::P480)), (852, 480));
        assert_eq!(fit(1921, 1081, cap(SizeCap::P1080)), (1918, 1080));
    }

    #[test]
    fn a_quarter_turn_swaps_the_sides() {
        let mut turned = video(0, "h264", 1920, 1080);
        turned.details.side_data = Some(
            r#"[{"displaymatrix":"x","rotation":-90,"side_data_type":"Display Matrix"}]"#.into(),
        );
        let preset = VideoPreset {
            video: Quality::Balanced,
            max_size: Some(SizeCap::P720),
        };
        let plan = plan(&media(vec![turned.clone()]), preset, None).unwrap();
        assert_eq!((plan.width, plan.height), (720, 1280));
        turned.details.side_data = Some(r#"[{"rotation":180}]"#.into());
        let plan = super::plan(&media(vec![turned.clone()]), preset, None).unwrap();
        assert_eq!((plan.width, plan.height), (1280, 720));
        // Side data the probe could not keep leaves the turn unknown.
        turned.details.side_data = None;
        assert_eq!(
            super::plan(&media(vec![turned]), preset, None),
            Err(PlanError::UnknownRotation)
        );
    }

    #[test]
    fn keeps_every_audio_track_and_lists_what_it_drops() {
        let mut cover = video(6, "mjpeg", 600, 600);
        cover.details.attached_picture = true;
        // MP4 holds MP3 only at 16 kHz or more; below that, or unknown, it is encoded.
        let mut low_mp3 = audio(13, "mp3", 2);
        low_mp3.details.sample_rate = Some(8_000);
        let mut rateless_mp3 = audio(14, "mp3", 6);
        rateless_mp3.details.sample_rate = None;
        let info = media(vec![
            cover,
            video(0, "vp9", 1280, 720),
            audio(1, "opus", 2),
            audio(2, "aac", 2),
            audio(3, "flac", 6),
            stream(4, StreamKind::Subtitle, "subrip"),
            stream(5, StreamKind::Subtitle, "ass"),
            stream(7, StreamKind::Subtitle, "subrip"),
            stream(8, StreamKind::Attachment, "ttf"),
            stream(9, StreamKind::Data, "bin_data"),
            audio(10, "eac3", 6),
            audio(11, "mp3", 1),
            low_mp3,
            rateless_mp3,
        ]);
        let plan = plan(&info, BALANCED, None).unwrap();
        assert_eq!(plan.video, 0);
        let audio: Vec<_> = plan.audio.iter().map(|a| (a.index, a.codec)).collect();
        assert_eq!(
            audio,
            [
                (1, AudioCodec::Aac(160)),
                (2, AudioCodec::Copy),
                (3, AudioCodec::Aac(384)),
                (10, AudioCodec::Copy),
                (11, AudioCodec::Copy),
                (13, AudioCodec::Aac(160)),
                (14, AudioCodec::Aac(384)),
            ]
        );
        let dropped: Vec<_> = plan.dropped.iter().map(|d| d.index).collect();
        assert_eq!(dropped, [6, 4, 5, 7, 8, 9]);
        assert_eq!(
            dropped_note(&plan.dropped).unwrap(),
            "Not carried over: 1 cover picture (MJPEG), 3 subtitle tracks (SUBRIP, ASS), \
             1 data track (BIN_DATA), 1 attachment (TTF)."
        );
        let second = video(12, "h264", 640, 360);
        let with_second = media(vec![video(0, "h264", 1280, 720), second]);
        let plan = super::plan(&with_second, BALANCED, None).unwrap();
        assert_eq!(
            dropped_note(&plan.dropped).as_deref(),
            Some("Not carried over: 1 other video track (H264).")
        );
    }

    #[test]
    fn a_file_without_audio_or_extras_plans_video_only() {
        let plan = plan(&media(vec![video(0, "hevc", 1280, 720)]), BALANCED, None).unwrap();
        assert!(plan.audio.is_empty());
        assert_eq!(dropped_note(&plan.dropped), None);
    }

    #[test]
    fn refuses_files_it_cannot_convert() {
        let mut cover = video(0, "png", 600, 600);
        cover.details.attached_picture = true;
        let only_cover = media(vec![cover, audio(1, "mp3", 2)]);
        assert_eq!(plan(&only_cover, BALANCED, None), Err(PlanError::NoVideo));
        let av1 = media(vec![video(0, "av1", 1280, 720)]);
        assert_eq!(
            plan(&av1, BALANCED, None),
            Err(PlanError::UnsupportedVideo(Some("av1".into())))
        );
        assert_eq!(
            PlanError::UnsupportedVideo(Some("av1".into())).to_string(),
            "Convertit cannot read AV1 video."
        );
        let mut sizeless = video(0, "h264", 1280, 720);
        sizeless.details.height = None;
        assert_eq!(
            plan(&media(vec![sizeless]), BALANCED, None),
            Err(PlanError::UnknownSize)
        );
        let thin = media(vec![video(0, "h264", 1, 720)]);
        assert_eq!(plan(&thin, BALANCED, None), Err(PlanError::UnknownSize));
    }

    #[test]
    fn bitrate_follows_the_picture_within_the_source_cap_and_the_limits() {
        assert_eq!(
            bitrate(Quality::Balanced, 1920, 1080, 30.0, None),
            4_976_640
        );
        assert_eq!(bitrate(Quality::Smaller, 1920, 1080, 30.0, None), 2_799_360);
        assert_eq!(
            bitrate(Quality::Balanced, 1920, 1080, 30.0, Some(4_000_000)),
            3_400_000
        );
        assert_eq!(
            bitrate(Quality::Smaller, 1920, 1080, 30.0, Some(4_000_000)),
            2_400_000
        );
        assert_eq!(bitrate(Quality::Smaller, 320, 240, 30.0, None), 250_000);
        // The floor wins over the source cap: 85% of 200 kbit/s is under it.
        assert_eq!(
            bitrate(Quality::Balanced, 1920, 1080, 30.0, Some(200_000)),
            250_000
        );
        assert_eq!(
            bitrate(Quality::Balanced, 7680, 4320, 60.0, None),
            20_000_000
        );
    }

    #[test]
    fn frame_rate_and_source_bitrate_come_from_the_probe() {
        let mut fast = video(0, "h264", 1280, 720);
        fast.details.frame_rate = Some(Ratio {
            num: 90_000,
            den: 1,
        });
        fast.details.average_frame_rate = Some(Ratio { num: 120, den: 1 });
        // 120 fps counts as 60.
        let plan = plan(&media(vec![fast.clone()]), BALANCED, None).unwrap();
        assert_eq!(plan.bitrate, 4_423_680);
        fast.details.bit_rate = Some(2_000_000);
        let plan = super::plan(&media(vec![fast]), BALANCED, None).unwrap();
        assert_eq!(plan.bitrate, 1_700_000);

        // No recorded bitrate: 10 s and 5,000,000 bytes is 4 Mbit/s, less 160 kbit/s
        // assumed for the audio and 96 kbit/s recorded for the other track.
        let mut known = audio(2, "aac", 2);
        known.details.bit_rate = Some(96_000);
        let info = media(vec![
            video(0, "h264", 1920, 1080),
            audio(1, "opus", 2),
            known,
        ]);
        let plan = super::plan(&info, BALANCED, Some(5_000_000)).unwrap();
        assert_eq!(plan.bitrate, 3_182_400);
        let unknown = super::plan(&info, BALANCED, None).unwrap();
        assert_eq!(unknown.bitrate, 4_976_640);
    }

    #[test]
    fn builds_the_fixed_argument_vector() {
        let info = media(vec![
            video(0, "h264", 1920, 1080),
            audio(1, "aac", 2),
            audio(2, "vorbis", 2),
            stream(3, StreamKind::Subtitle, "subrip"),
        ]);
        let preset = VideoPreset {
            video: Quality::Smaller,
            max_size: Some(SizeCap::P720),
        };
        let plan = plan(&info, preset, None).unwrap();
        let input = PathBuf::from(r"C:\in\-clip.mkv");
        let output = PathBuf::from(r"C:\in\convertit-1.part");
        let args: Vec<String> = ffmpeg_args(&plan, &input, &output)
            .unwrap()
            .into_iter()
            .map(|arg| arg.into_string().unwrap())
            .collect();
        #[rustfmt::skip]
        let expected = [
            "-hide_banner", "-nostdin", "-v", "error", "-nostats", "-progress", "pipe:1",
            "-protocol_whitelist", "file", "-i", r"file:C:\in\-clip.mkv",
            "-map", "0:0", "-map", "0:1", "-map", "0:2", "-map_chapters", "-1",
            "-vf", "scale=1280:720", "-fps_mode", "passthrough",
            "-c:v", "h264_mf", "-hw_encoding", "0", "-rate_control", "u_vbr",
            "-b:v", "1244160", "-force_key_frames", "expr:gte(t,n_forced*2)",
            "-pix_fmt", "nv12",
            "-c:a:0", "copy", "-c:a:1", "aac", "-b:a:1", "160k",
            "-write_tmcd", "0", "-movflags", "+faststart", "-f", "mp4", "-y", r"file:C:\in\convertit-1.part",
        ];
        assert_eq!(args, expected);
        assert_eq!(
            ffmpeg_args(&plan, Path::new("clip.mkv"), &output),
            Err(PlanError::RelativePath)
        );
    }

    #[test]
    fn huge_audio_bitrates_leave_no_estimate() {
        let mut loud = audio(1, "aac", 2);
        loud.details.bit_rate = Some(u64::MAX / 2 + 1);
        let info = media(vec![video(0, "h264", 640, 360), loud.clone(), loud]);
        assert_eq!(estimated_video_bitrate(&info, Some(10_000_000)), None);
    }

    #[test]
    fn presets_are_stored_in_their_own_shape() {
        let capped: VideoPreset =
            serde_json::from_str(r#"{"video":"smaller","maxSize":"720p"}"#).unwrap();
        assert_eq!(
            capped,
            VideoPreset {
                video: Quality::Smaller,
                max_size: Some(SizeCap::P720),
            }
        );
        assert_eq!(
            serde_json::to_string(&BALANCED).unwrap(),
            r#"{"video":"balanced"}"#
        );
        assert_eq!(
            serde_json::to_string(&capped).unwrap(),
            r#"{"video":"smaller","maxSize":"720p"}"#
        );
        assert!(serde_json::from_str::<VideoPreset>(r#"{"video":"balanced","x":1}"#).is_err());
        assert!(
            serde_json::from_str::<VideoPreset>(r#"{"video":"balanced","maxSize":"4k"}"#).is_err()
        );
    }

    /// A source with an H.264 picture, AAC copied and Opus encoded, and what converting it
    /// to 1280 × 720 should make.
    fn checked() -> (VideoPlan, MediaInfo, MediaInfo) {
        let source = media(vec![
            video(0, "h264", 1920, 1080),
            audio(1, "aac", 2),
            audio(2, "opus", 2),
            stream(3, StreamKind::Subtitle, "subrip"),
        ]);
        let preset = VideoPreset {
            video: Quality::Balanced,
            max_size: Some(SizeCap::P720),
        };
        let plan = plan(&source, preset, None).unwrap();
        let mut output = media(vec![
            video(0, "h264", 1280, 720),
            audio(1, "aac", 2),
            audio(2, "aac", 2),
        ]);
        output.duration_seconds = Some(10.2);
        (plan, source, output)
    }

    #[test]
    fn accepts_the_planned_output() {
        let (plan, source, output) = checked();
        assert_eq!(validate_output(&plan, &source, &output), Ok(()));
    }

    #[test]
    fn copied_tracks_keep_their_own_codecs() {
        let mut mp3 = audio(2, "mp3", 2);
        mp3.details.sample_rate = Some(44_100);
        let source = media(vec![video(0, "h264", 640, 360), audio(1, "eac3", 6), mp3]);
        let plan = plan(&source, BALANCED, None).unwrap();
        let output = media(vec![
            video(0, "h264", 640, 360),
            audio(1, "eac3", 6),
            audio(2, "mp3", 2),
        ]);
        assert_eq!(validate_output(&plan, &source, &output), Ok(()));
        let mut swapped = output.clone();
        swapped.streams.swap(1, 2);
        assert_eq!(
            validate_output(&plan, &source, &swapped),
            Err(ValidationError::WrongAudio {
                track: 0,
                expected: "eac3".into(),
                found: Some("mp3".into())
            })
        );
    }

    #[test]
    fn refuses_outputs_that_differ_from_the_plan() {
        let (plan, source, good) = checked();
        let check = |change: &dyn Fn(&mut MediaInfo)| {
            let mut output = good.clone();
            change(&mut output);
            validate_output(&plan, &source, &output)
        };
        assert_eq!(
            check(&|o| o.streams[0].codec = Some("mpeg4".into())),
            Err(ValidationError::WrongVideo {
                found: Some("mpeg4".into())
            })
        );
        assert_eq!(
            check(&|o| o.streams[0].details.width = Some(1920)),
            Err(ValidationError::WrongSize {
                expected: (1280, 720),
                found: (Some(1920), Some(720))
            })
        );
        assert_eq!(
            check(&|o| o.streams[1].codec = Some("mp3".into())),
            Err(ValidationError::WrongAudio {
                track: 0,
                expected: "aac".into(),
                found: Some("mp3".into())
            })
        );
        assert_eq!(
            check(&|o| {
                o.streams.pop();
            }),
            Err(ValidationError::UnexpectedStreams {
                video: 1,
                audio: 1,
                other: 0
            })
        );
        assert_eq!(
            check(&|o| o.streams.push(stream(3, StreamKind::Data, "bin_data"))),
            Err(ValidationError::UnexpectedStreams {
                video: 1,
                audio: 2,
                other: 1
            })
        );
        let mut cover = video(3, "mjpeg", 600, 600);
        cover.details.attached_picture = true;
        assert_eq!(
            check(&|o| o.streams.push(cover.clone())),
            Err(ValidationError::UnexpectedStreams {
                video: 2,
                audio: 2,
                other: 0
            })
        );
        assert_eq!(
            ValidationError::WrongSize {
                expected: (1280, 720),
                found: (None, Some(720))
            }
            .to_string(),
            "The converted file did not pass its check: its picture is ? × 720 instead of \
             1280 × 720."
        );
    }

    #[test]
    fn tracks_out_of_place_show_by_their_channels() {
        // A copied stereo AAC track and a six-channel Opus track encoded to AAC.
        let source = media(vec![
            video(0, "h264", 640, 360),
            audio(1, "aac", 2),
            audio(2, "opus", 6),
        ]);
        let plan = plan(&source, BALANCED, None).unwrap();
        let swapped = media(vec![
            video(0, "h264", 640, 360),
            audio(1, "aac", 6),
            audio(2, "aac", 2),
        ]);
        assert_eq!(
            validate_output(&plan, &source, &swapped),
            Err(ValidationError::WrongChannels {
                track: 0,
                expected: 2,
                found: Some(6)
            })
        );
    }

    #[test]
    fn checks_the_length_of_the_video() {
        let (plan, source, good) = checked();
        let check = |change: &dyn Fn(&mut MediaInfo)| {
            let mut output = good.clone();
            change(&mut output);
            validate_output(&plan, &source, &output)
        };
        // 10 s allows a quarter of a second either way.
        assert_eq!(
            check(&|o| o.streams[0].duration_seconds = Some(9.76)),
            Ok(())
        );
        assert_eq!(
            check(&|o| o.streams[0].duration_seconds = Some(10.3)),
            Err(ValidationError::DurationMismatch {
                expected: 10.0,
                found: 10.3
            })
        );
        // Audio running to the full length does not hide a short video.
        assert_eq!(
            check(&|o| {
                o.duration_seconds = Some(10.0);
                o.streams[0].duration_seconds = Some(8.0);
            }),
            Err(ValidationError::DurationMismatch {
                expected: 10.0,
                found: 8.0
            })
        );
        // The output's video must have a length of its own, whatever the file says.
        for unknown in [None, Some(0.0), Some(f64::NAN)] {
            assert_eq!(
                check(&|o| o.streams[0].duration_seconds = unknown),
                Err(ValidationError::MissingDuration)
            );
        }
        assert_eq!(duration_tolerance(3600.0), 18.0);
    }

    #[test]
    fn a_source_video_without_a_length_is_measured_by_the_file() {
        let (plan, mut source, good) = checked();
        // As in Matroska: the video has no length of its own, and the file runs to the end
        // of its audio, half a second after the last picture.
        source.streams[0].duration_seconds = None;
        source.duration_seconds = Some(20.5);
        let mut output = good.clone();
        output.streams[0].duration_seconds = Some(20.0);
        output.duration_seconds = Some(20.5);
        assert_eq!(validate_output(&plan, &source, &output), Ok(()));
        output.duration_seconds = Some(18.0);
        assert_eq!(
            validate_output(&plan, &source, &output),
            Err(ValidationError::DurationMismatch {
                expected: 20.5,
                found: 18.0
            })
        );
        output.duration_seconds = None;
        assert_eq!(
            validate_output(&plan, &source, &output),
            Err(ValidationError::MissingDuration)
        );
        // A tagged length stands for the video's own, so subtitles that outlast the video
        // and stretch the source file do not count.
        source.streams[0].tagged_duration_seconds = Some(20.0);
        source.duration_seconds = Some(26.0);
        output.duration_seconds = Some(20.5);
        assert_eq!(validate_output(&plan, &source, &output), Ok(()));
        output.streams[0].duration_seconds = Some(18.0);
        assert_eq!(
            validate_output(&plan, &source, &output),
            Err(ValidationError::DurationMismatch {
                expected: 20.0,
                found: 18.0
            })
        );
        source.streams[0].tagged_duration_seconds = None;
        // A source of unknown length, zero included, leaves nothing to compare, but the
        // output's video still needs a length.
        source.duration_seconds = Some(0.0);
        assert_eq!(validate_output(&plan, &source, &good), Ok(()));
        let mut silent = good.clone();
        silent.streams[0].duration_seconds = Some(0.0);
        assert_eq!(
            validate_output(&plan, &source, &silent),
            Err(ValidationError::MissingDuration)
        );
    }

    #[test]
    fn estimates_the_room_an_output_needs() {
        let (plan, mut source, _) = checked();
        // 0.08 bits per pixel at 1280 × 720 and 30 frames a second.
        assert_eq!(plan.bitrate, 2_211_840);
        const MIB: u64 = 1024 * 1024;
        // 10 s of 1.5 × the video target and the Opus track encoded at 160 kbit/s, the
        // copied AAC track of unknown rate at 12.288 Mbit/s, and the header room.
        assert_eq!(
            size_estimate(&plan, &source, None),
            Some((10 * (3_317_760 + 160_000) + 10 * 12_288_000) / 8 + MIB)
        );
        // Copied tracks of unknown rate never count for more than the whole source file.
        assert_eq!(
            size_estimate(&plan, &source, Some(5_000_000)),
            Some((10 * (3_317_760 + 160_000)) / 8 + 5_000_000 + MIB)
        );
        source.streams[1].details.bit_rate = Some(128_000);
        let known = Some((10 * (3_317_760 + 160_000 + 128_000)) / 8 + MIB);
        assert_eq!(size_estimate(&plan, &source, None), known);
        // A file length of zero is unknown: the video's own length counts.
        source.duration_seconds = Some(0.0);
        assert_eq!(size_estimate(&plan, &source, None), known);
        // The longer of the two counts.
        source.duration_seconds = Some(12.0);
        assert_eq!(
            size_estimate(&plan, &source, None),
            Some((12 * (3_317_760 + 160_000 + 128_000)) / 8 + MIB)
        );
        source.duration_seconds = None;
        source.streams[0].duration_seconds = None;
        assert_eq!(size_estimate(&plan, &source, None), None);
        // Past u64's range the estimate saturates instead of wrapping.
        source.duration_seconds = Some(1e300);
        assert_eq!(size_estimate(&plan, &source, None), Some(u64::MAX));
    }
}
