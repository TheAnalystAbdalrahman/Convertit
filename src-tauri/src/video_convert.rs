//! Plans one video conversion: MP4 with H.264 from Windows' own encoder, and the source's
//! audio copied or encoded to AAC (#23, docs/architecture/video-encoding.md).
//!
//! Everything here is pure, like `media_convert`: it picks the streams, sizes the picture,
//! sets the bitrate and builds the fixed FFmpeg argument vector. Running FFmpeg, checking
//! the output and publishing it are separate steps.
// The job that runs these plans comes in the next change (#23).
#![cfg_attr(not(test), allow(dead_code))]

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
    Ok(list
        .iter()
        .filter_map(|item| item.get("rotation")?.as_f64())
        .any(|degrees| (degrees.abs().round() as i64) % 180 == 90))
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
/// named because the temporary name has no media extension.
pub fn ffmpeg_args(
    plan: &VideoPlan,
    input: &Path,
    output: &Path,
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
    push(&["-map", &format!("0:{}", plan.video)]);
    for audio in &plan.audio {
        push(&["-map", &format!("0:{}", audio.index)]);
    }
    // MP4 would hold chapters as an extra text track, which the plan does not have.
    push(&["-map_chapters", "-1"]);
    push(&[
        "-vf",
        &format!("scale={}:{}", plan.width, plan.height),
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
            details: Default::default(),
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
}
