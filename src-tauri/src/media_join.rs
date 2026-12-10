//! Tells whether media files can be joined end to end without re-encoding (#30).
//!
//! Everything here is pure. Files can be joined by stream copy only when each has the same
//! audio and video streams, in the same order, with the same encoding parameters: codec,
//! profile, sample rate, channels, picture size and format, frame rate, time base, colour
//! description, field order, transparency, side data such as rotation, and the codec's
//! setup data (extradata). The concat demuxer matches streams by position and does not
//! convert between containers, so each file must also be of the first file's type and
//! hold its audio and video at the same positions. Only codecs that these parameters describe fully are
//! joined: for others, such as ADPCM codecs whose coded sample size follows the bit rate,
//! equal parameters do not mean one decoder setup reads every file. Anything else is
//! explained before work starts; nothing is re-encoded. Subtitles, data streams and cover
//! pictures are left out.
//!
//! The join uses FFmpeg's concat demuxer with a list file of the inputs, and copies the
//! streams into the container of the first file. Chapters are left out.

use std::ffi::OsString;
use std::fmt;
use std::path::Path;

use crate::media_convert::duration_tolerance;

use crate::media_probe::{MediaInfo, Ratio, StreamInfo, StreamKind};

/// The most files one join takes.
pub const MAX_JOIN_FILES: usize = 100;

/// Audio codecs, by FFprobe name, whose streams the compared parameters describe fully:
/// their setup data holds the rest (AAC, ALAC, Opus), each frame describes itself (MP3,
/// AC-3, E-AC-3), or the codec name fixes the sample format (PCM).
const JOINABLE_AUDIO: &[&str] = &[
    "aac",
    "alac",
    "opus",
    "mp3",
    "ac3",
    "eac3",
    "pcm_u8",
    "pcm_s16le",
    "pcm_s16be",
    "pcm_s24le",
    "pcm_s24be",
    "pcm_s32le",
    "pcm_s32be",
    "pcm_f32le",
    "pcm_f32be",
    "pcm_f64le",
    "pcm_f64be",
];

/// Video codecs whose setup data (parameter sets or decoder configuration) and compared
/// parameters describe their streams fully.
const JOINABLE_VIDEO: &[&str] = &["h264", "hevc", "av1", "vp9", "mpeg4"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JoinError {
    TooFew,
    TooMany,
    /// The first file's type cannot be written, named by its extension.
    Container(String),
    /// The file has neither audio nor video to join.
    NothingToJoin {
        file: String,
    },
    /// `file` has a stream in a codec, `codec`, that is not joined without re-encoding.
    Unsupported {
        file: String,
        kind: &'static str,
        codec: String,
    },
    /// `file` differs from the first file, `first`, in `what`.
    Mismatch {
        file: String,
        first: String,
        what: String,
    },
    /// A path is relative, or cannot be written in a concat list.
    UnusablePath,
}

impl fmt::Display for JoinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooFew => f.write_str("Choose at least two files to merge."),
            Self::TooMany => write!(f, "Up to {MAX_JOIN_FILES} files can be merged at once."),
            Self::Container(extension) => write!(
                f,
                "Merged files can be MP4, M4A or WAV; the first file is {extension}."
            ),
            Self::NothingToJoin { file } => {
                write!(f, "{file} has no audio or video to merge.")
            }
            Self::Unsupported { file, kind, codec } => write!(
                f,
                "{file} cannot be merged without re-encoding: Convertit does not merge {codec} {kind}."
            ),
            Self::Mismatch { file, first, what } => write!(
                f,
                "{file} cannot be merged with {first} without re-encoding: {what}"
            ),
            Self::UnusablePath => f.write_str("A file's path cannot be passed to FFmpeg."),
        }
    }
}

/// The container FFmpeg writes for a joined file named like the first input.
pub fn muxer(extension: &str) -> Option<&'static str> {
    match extension.to_ascii_lowercase().as_str() {
        "mp4" => Some("mp4"),
        "m4a" => Some("ipod"),
        "wav" => Some("wav"),
        _ => None,
    }
}

/// The streams a join copies, in order: audio and video, without cover pictures.
pub fn joined_streams(info: &MediaInfo) -> Vec<&StreamInfo> {
    info.streams
        .iter()
        .filter(|stream| match stream.kind {
            StreamKind::Audio => true,
            StreamKind::Video => !stream.details.attached_picture,
            _ => false,
        })
        .collect()
}

fn kind_name(kind: StreamKind) -> &'static str {
    match kind {
        StreamKind::Video => "video",
        _ => "audio",
    }
}

fn layout(streams: &[&StreamInfo]) -> String {
    let count = |kind| streams.iter().filter(|stream| stream.kind == kind).count();
    let part = |n: usize, one: &str| match n {
        0 => format!("no {one}"),
        1 => format!("1 {one} track"),
        n => format!("{n} {one} tracks"),
    };
    format!(
        "{} and {}",
        part(count(StreamKind::Video), "video"),
        part(count(StreamKind::Audio), "audio")
    )
}

fn ratio(value: Option<Ratio>) -> String {
    value.map_or_else(|| "unknown".into(), |r| format!("{}/{}", r.num, r.den))
}

fn text(value: Option<&str>) -> String {
    value.unwrap_or("unknown").to_string()
}

fn number(value: Option<u32>) -> String {
    value.map_or_else(|| "unknown".into(), |n| n.to_string())
}

/// The first way `stream` differs from `first`, as "its X is A, not B.".
fn difference(stream: &StreamInfo, first: &StreamInfo) -> Option<String> {
    let kind = kind_name(first.kind);
    let (a, b) = (&stream.details, &first.details);
    // The message names whichever side FFprobe over-described: `stream` is the later
    // file's, `first` the first file's.
    if a.truncated || b.truncated {
        let whose = match (a.truncated, b.truncated) {
            (true, false) => "its",
            (false, true) => "the first file's",
            _ => "both files'",
        };
        return Some(format!(
            "FFprobe described {whose} {kind} in more detail than Convertit can compare."
        ));
    }
    let differs = |what: &str, found: String, expected: String| {
        (found != expected).then(|| format!("its {kind} {what} is {found}, not {expected}."))
    };
    let upper = |codec: Option<&str>| text(codec).to_uppercase();
    differs(
        "format",
        upper(stream.codec.as_deref()),
        upper(first.codec.as_deref()),
    )
    .or_else(|| {
        differs(
            "profile",
            text(a.profile.as_deref()),
            text(b.profile.as_deref()),
        )
    })
    .or_else(|| {
        differs(
            "sample rate",
            format!("{} Hz", number(a.sample_rate)),
            format!("{} Hz", number(b.sample_rate)),
        )
    })
    .or_else(|| {
        differs(
            "channel count",
            number(stream.channels),
            number(first.channels),
        )
    })
    .or_else(|| {
        differs(
            "channel layout",
            text(a.channel_layout.as_deref()),
            text(b.channel_layout.as_deref()),
        )
    })
    .or_else(|| {
        differs(
            "picture size",
            format!("{}×{}", number(a.width), number(a.height)),
            format!("{}×{}", number(b.width), number(b.height)),
        )
    })
    .or_else(|| {
        differs(
            "pixel format",
            text(a.pixel_format.as_deref()),
            text(b.pixel_format.as_deref()),
        )
    })
    .or_else(|| {
        differs(
            "pixel shape",
            ratio(a.sample_aspect_ratio),
            ratio(b.sample_aspect_ratio),
        )
    })
    .or_else(|| differs("frame rate", ratio(a.frame_rate), ratio(b.frame_rate)))
    .or_else(|| differs("time base", ratio(a.time_base), ratio(b.time_base)))
    .or_else(|| {
        // One output track describes its colours once, for every part.
        let colour = |d: &crate::media_probe::StreamDetails| {
            [
                &d.color_range,
                &d.color_space,
                &d.color_transfer,
                &d.color_primaries,
                &d.chroma_location,
            ]
            .map(|value| text(value.as_deref()))
            .join(", ")
        };
        differs("colour description", colour(a), colour(b))
    })
    .or_else(|| {
        differs(
            "field order",
            text(a.field_order.as_deref()),
            text(b.field_order.as_deref()),
        )
    })
    .or_else(|| {
        differs(
            "transparency mode",
            text(a.alpha_mode.as_deref()),
            text(b.alpha_mode.as_deref()),
        )
    })
    .or_else(|| {
        // Side data too long to keep cannot be shown to match.
        (a.side_data.is_none() || a.side_data != b.side_data)
            .then(|| format!("its {kind} has a different rotation or other stream information."))
    })
    .or_else(|| {
        // Setup data whose hash is unknown cannot be shown to match.
        let unknown = a.extradata_size > 0 && a.extradata_hash.is_none();
        (unknown || a.extradata_size != b.extradata_size || a.extradata_hash != b.extradata_hash)
            .then(|| format!("its {kind} was encoded with different settings."))
    })
}

/// Whether the `files` (name and FFprobe details, in join order) can be joined by stream
/// copy, and if not, why, naming the first file that differs.
pub fn check(files: &[(&str, &MediaInfo)]) -> Result<(), JoinError> {
    if files.len() < 2 {
        return Err(JoinError::TooFew);
    }
    if files.len() > MAX_JOIN_FILES {
        return Err(JoinError::TooMany);
    }
    let (first_name, first_info) = files[0];
    let first = joined_streams(first_info);
    for (name, info) in files {
        let streams = joined_streams(info);
        if streams.is_empty() {
            return Err(JoinError::NothingToJoin {
                file: (*name).into(),
            });
        }
        for stream in streams {
            let codec = stream.codec.as_deref().unwrap_or("unknown");
            let joinable = match stream.kind {
                StreamKind::Video => JOINABLE_VIDEO,
                _ => JOINABLE_AUDIO,
            };
            if !joinable.contains(&codec) {
                return Err(JoinError::Unsupported {
                    file: (*name).into(),
                    kind: kind_name(stream.kind),
                    codec: codec.to_uppercase(),
                });
            }
        }
    }
    for (name, info) in &files[1..] {
        let streams = joined_streams(info);
        let mismatch = |what: String| JoinError::Mismatch {
            file: (*name).into(),
            first: first_name.into(),
            what,
        };
        // Containers store codec setup differently; the concat demuxer does not convert.
        if info.container != first_info.container {
            return Err(mismatch("it is a different type of file.".into()));
        }
        let kinds = |streams: &[&StreamInfo]| streams.iter().map(|s| s.kind).collect::<Vec<_>>();
        if kinds(&streams) != kinds(&first) {
            return Err(mismatch(format!(
                "it has {}, not {}.",
                layout(&streams),
                layout(&first)
            )));
        }
        // The concat demuxer copies each file's stream N into the joined stream N.
        let positions =
            |streams: &[&StreamInfo]| streams.iter().map(|s| s.index).collect::<Vec<_>>();
        if positions(&streams) != positions(&first) {
            return Err(mismatch(
                "its audio and video are not in the same track positions, for example \
                 because another track comes before them."
                    .into(),
            ));
        }
        for (stream, expected) in streams.iter().zip(&first) {
            if let Some(what) = difference(stream, expected) {
                return Err(mismatch(what));
            }
        }
    }
    Ok(())
}

/// The concat demuxer's list of `sources`, each as a `file:` URL in single quotes, with
/// quotes escaped as the list format requires.
pub fn concat_list(sources: &[&Path]) -> Result<String, JoinError> {
    let mut list = String::from("ffconcat version 1.0\n");
    for source in sources {
        if !source.is_absolute() {
            return Err(JoinError::UnusablePath);
        }
        // A line break would end the directive; a path that is not Unicode cannot be
        // written in the list at all.
        let path = source
            .to_str()
            .filter(|path| !path.contains(['\n', '\r']))
            .ok_or(JoinError::UnusablePath)?;
        list.push_str("file 'file:");
        list.push_str(&path.replace('\'', r"'\''"));
        list.push_str("'\n");
    }
    Ok(list)
}

/// FFmpeg's arguments to join the files in `list` into `output`, written as `muxer`, with
/// progress on stdout. Only `streams`, the first file's stream indexes from
/// [`joined_streams`], are copied, in that order: the concat demuxer numbers its streams as
/// the first file does, so each keeps its place.
pub fn ffmpeg_args(
    list: &Path,
    output: &Path,
    muxer: &str,
    streams: &[u32],
) -> Result<Vec<OsString>, JoinError> {
    if !list.is_absolute() || !output.is_absolute() || streams.is_empty() {
        return Err(JoinError::UnusablePath);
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
        "-f",
        "concat",
        "-safe",
        "0",
        "-i",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    args.push(prefixed(list));
    for index in streams {
        args.push("-map".into());
        args.push(format!("0:{index}").into());
    }
    let rest = [
        "-c",
        "copy",
        "-sn",
        "-dn",
        "-map_chapters",
        "-1",
        "-f",
        muxer,
        "-y",
    ];
    args.extend(rest.into_iter().map(OsString::from));
    args.push(prefixed(output));
    Ok(args)
}

fn prefixed(path: &Path) -> OsString {
    let mut value = OsString::from("file:");
    value.push(path.as_os_str());
    value
}

/// The joined length: the sum of the inputs' lengths, when all are known.
pub fn expected_duration(files: &[&MediaInfo]) -> Option<f64> {
    files.iter().map(|info| info.duration_seconds).sum()
}

/// How far a join of `count` files may be from `expected` seconds: the usual tolerance,
/// plus a tenth of a second for each boundary, where codecs pad or trim a few frames.
pub fn join_tolerance(expected: f64, count: usize) -> f64 {
    duration_tolerance(expected) + 0.1 * count.saturating_sub(1) as f64
}

/// Checks the joined file against the first input: the same streams in the same order with
/// the same format, sample rate, channels and picture size, and a length close to
/// `expected` when that is known.
pub fn validate(
    first: &MediaInfo,
    count: usize,
    expected: Option<f64>,
    output: &MediaInfo,
) -> Result<(), String> {
    let wrong = || "The merged file did not come out as expected.".to_string();
    let (want, got) = (joined_streams(first), joined_streams(output));
    if want.len() != got.len() || output.streams.len() != got.len() {
        return Err(wrong());
    }
    for (want, got) in want.iter().zip(&got) {
        let same = want.kind == got.kind
            && want.codec == got.codec
            && want.channels == got.channels
            && want.details.sample_rate == got.details.sample_rate
            && want.details.width == got.details.width
            && want.details.height == got.details.height;
        if !same {
            return Err(wrong());
        }
    }
    if let Some(expected) = expected {
        let found = output.duration_seconds.ok_or_else(wrong)?;
        if (found - expected).abs() > join_tolerance(expected, count) {
            return Err(format!(
                "The merged file is {found:.1} seconds long, but the files add up to {expected:.1}."
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_probe::StreamDetails;

    fn audio(codec: &str, rate: u32, channels: u32) -> StreamInfo {
        StreamInfo {
            index: 0,
            kind: StreamKind::Audio,
            codec: Some(codec.into()),
            channels: Some(channels),
            language: None,
            duration_seconds: None,
            tagged_duration_seconds: None,
            details: StreamDetails {
                profile: Some("LC".into()),
                sample_rate: Some(rate),
                channel_layout: Some(if channels == 1 { "mono" } else { "stereo" }.into()),
                time_base: Some(Ratio { num: 1, den: rate }),
                extradata_size: 5,
                extradata_hash: Some(format!("SHA256:{codec}{rate}{channels}")),
                side_data: Some(String::new()),
                ..StreamDetails::default()
            },
            labels: Default::default(),
        }
    }

    fn video(width: u32, height: u32) -> StreamInfo {
        StreamInfo {
            index: 0,
            kind: StreamKind::Video,
            codec: Some("h264".into()),
            channels: None,
            language: None,
            duration_seconds: None,
            tagged_duration_seconds: None,
            details: StreamDetails {
                profile: Some("High".into()),
                width: Some(width),
                height: Some(height),
                pixel_format: Some("yuv420p".into()),
                sample_aspect_ratio: Some(Ratio { num: 1, den: 1 }),
                frame_rate: Some(Ratio { num: 30, den: 1 }),
                time_base: Some(Ratio {
                    num: 1,
                    den: 15_360,
                }),
                extradata_size: 40,
                extradata_hash: Some(format!("SHA256:h264{width}")),
                side_data: Some(String::new()),
                ..StreamDetails::default()
            },
            labels: Default::default(),
        }
    }

    fn media(seconds: f64, streams: Vec<StreamInfo>) -> MediaInfo {
        let streams = streams
            .into_iter()
            .enumerate()
            .map(|(index, stream)| StreamInfo {
                index: index as u32,
                ..stream
            })
            .collect();
        MediaInfo {
            container: "mov,mp4,m4a,3gp,3g2,mj2".into(),
            duration_seconds: Some(seconds),
            streams,
        }
    }

    #[test]
    fn matching_files_can_be_joined() {
        let a = media(10.0, vec![video(1280, 720), audio("aac", 48_000, 2)]);
        let b = media(5.0, vec![video(1280, 720), audio("aac", 48_000, 2)]);
        assert_eq!(
            check(&[("a.mp4", &a), ("b.mp4", &b), ("c.mp4", &a)]),
            Ok(())
        );
    }

    #[test]
    fn each_difference_is_named() {
        let first = media(1.0, vec![video(1280, 720), audio("aac", 48_000, 2)]);
        let join = |other: &MediaInfo| check(&[("first.mp4", &first), ("other.mp4", other)]);
        let reason = |other: MediaInfo| join(&other).unwrap_err().to_string();
        let changed = |change: &dyn Fn(&mut StreamInfo), at: usize| {
            let mut other = first.clone();
            change(&mut other.streams[at]);
            reason(other)
        };
        assert_eq!(
            reason(media(1.0, vec![audio("aac", 48_000, 2)])),
            "other.mp4 cannot be merged with first.mp4 without re-encoding: it has no video and \
             1 audio track, not 1 video track and 1 audio track."
        );
        assert!(
            changed(&|s| s.codec = Some("mp3".into()), 1)
                .ends_with("its audio format is MP3, not AAC.")
        );
        assert!(
            changed(&|s| s.details.sample_rate = Some(44_100), 1)
                .ends_with("sample rate is 44100 Hz, not 48000 Hz.")
        );
        assert!(changed(&|s| s.channels = Some(1), 1).ends_with("channel count is 1, not 2."));
        assert!(
            changed(&|s| s.details.width = Some(1920), 0)
                .ends_with("picture size is 1920×720, not 1280×720.")
        );
        assert!(
            changed(&|s| s.details.pixel_format = Some("yuv444p".into()), 0)
                .contains("pixel format")
        );
        assert!(
            changed(
                &|s| s.details.frame_rate = Some(Ratio { num: 25, den: 1 }),
                0
            )
            .ends_with("frame rate is 25/1, not 30/1.")
        );
        assert!(
            changed(
                &|s| s.details.time_base = Some(Ratio {
                    num: 1,
                    den: 90_000
                }),
                0
            )
            .contains("time base")
        );
        assert!(
            changed(&|s| s.details.profile = Some("Main".into()), 0)
                .contains("profile is Main, not High")
        );
        assert!(
            changed(
                &|s| s.details.extradata_hash = Some("SHA256:other".into()),
                0
            )
            .ends_with("its video was encoded with different settings.")
        );
        assert!(
            changed(&|s| s.details.extradata_size = 6, 1)
                .ends_with("its audio was encoded with different settings.")
        );
        // Setup data whose hash is unknown cannot be shown to match, even on both sides.
        let mut unknown = first.clone();
        unknown.streams[1].details.extradata_hash = None;
        assert!(check(&[("a.mp4", &unknown), ("b.mp4", &unknown)]).is_err());
        // Streams without setup data, such as PCM in WAV, match.
        let pcm = |rate| {
            let mut stream = audio("pcm_s16le", rate, 2);
            stream.details.extradata_size = 0;
            stream.details.extradata_hash = None;
            media(1.0, vec![stream])
        };
        assert_eq!(
            check(&[("a.wav", &pcm(44_100)), ("b.wav", &pcm(44_100))]),
            Ok(())
        );
        assert!(check(&[("a.wav", &pcm(44_100)), ("b.wav", &pcm(48_000))]).is_err());
    }

    #[test]
    fn only_codecs_the_parameters_describe_are_joined() {
        // Two G.726 streams can agree in every parameter and differ in their coded sample
        // size, which follows the bit rate FFprobe does not compare.
        let g726 = media(1.0, vec![audio("adpcm_g726", 8_000, 1)]);
        assert_eq!(
            check(&[("first.wav", &g726), ("second.wav", &g726)])
                .unwrap_err()
                .to_string(),
            "first.wav cannot be merged without re-encoding: Convertit does not merge \
             ADPCM_G726 audio."
        );
        let mut mjpeg = video(640, 480);
        mjpeg.codec = Some("mjpeg".into());
        let motion = media(1.0, vec![mjpeg]);
        let a = media(1.0, vec![video(640, 480)]);
        assert_eq!(
            check(&[("a.mp4", &a), ("b.mp4", &motion)]),
            Err(JoinError::Unsupported {
                file: "b.mp4".into(),
                kind: "video",
                codec: "MJPEG".into()
            })
        );
        let mut nameless = audio("aac", 48_000, 2);
        nameless.codec = None;
        let nameless = media(1.0, vec![nameless]);
        assert!(check(&[("a.m4a", &nameless), ("b.m4a", &nameless)]).is_err());
        for codec in ["aac", "mp3", "alac", "pcm_s16le", "pcm_f32le"] {
            let file = media(1.0, vec![audio(codec, 48_000, 2)]);
            assert_eq!(check(&[("a", &file), ("b", &file)]), Ok(()), "{codec}");
        }
    }

    #[test]
    fn cover_pictures_subtitles_and_data_are_left_out() {
        let mut cover = video(600, 600);
        cover.codec = Some("mjpeg".into());
        cover.details.attached_picture = true;
        let mut subtitle = audio("mov_text", 0, 0);
        subtitle.kind = StreamKind::Subtitle;
        let a = media(3.0, vec![audio("aac", 44_100, 2), cover]);
        let b = media(3.0, vec![audio("aac", 44_100, 2), subtitle.clone()]);
        assert_eq!(joined_streams(&a).len(), 1);
        assert_eq!(check(&[("a.m4a", &a), ("b.m4a", &b)]), Ok(()));
        // A subtitle before the audio moves the audio to another position, where the
        // concat demuxer would put the subtitle's packets into the audio track.
        let shifted = media(3.0, vec![subtitle, audio("aac", 44_100, 2)]);
        assert!(
            check(&[("a.m4a", &a), ("shifted.m4a", &shifted)])
                .unwrap_err()
                .to_string()
                .contains("not in the same track positions")
        );
    }

    #[test]
    fn containers_transparency_and_truncated_details_must_match() {
        let first = media(1.0, vec![video(640, 480), audio("aac", 48_000, 2)]);
        let mut webm = first.clone();
        webm.container = "matroska,webm".into();
        assert!(
            check(&[("first.mp4", &first), ("other.webm", &webm)])
                .unwrap_err()
                .to_string()
                .ends_with("it is a different type of file.")
        );
        let mut clear = first.clone();
        clear.streams[0].details.alpha_mode = Some("1".into());
        for pair in [[&first, &clear], [&clear, &first]] {
            assert!(
                check(&[("a.mp4", pair[0]), ("b.mp4", pair[1])])
                    .unwrap_err()
                    .to_string()
                    .contains("transparency mode")
            );
        }
        // A detail too long to keep makes the stream unknown, on either side.
        let mut long = first.clone();
        long.streams[1].details.truncated = true;
        for (pair, whose) in [
            ([&first, &long], "its"),
            ([&long, &first], "the first file's"),
            ([&long, &long], "both files'"),
        ] {
            let message = check(&[("a.mp4", pair[0]), ("b.mp4", pair[1])])
                .unwrap_err()
                .to_string();
            assert!(
                message.ends_with(&format!(
                    "FFprobe described {whose} audio in more detail than Convertit can compare."
                )),
                "{message}"
            );
        }
    }

    #[test]
    fn colour_field_order_and_rotation_must_match() {
        let first = media(1.0, vec![video(1280, 720)]);
        let reason = |change: &dyn Fn(&mut StreamInfo)| {
            let mut other = first.clone();
            change(&mut other.streams[0]);
            check(&[("first.mp4", &first), ("other.mp4", &other)])
                .unwrap_err()
                .to_string()
        };
        assert!(
            reason(&|s| s.details.color_transfer = Some("smpte2084".into()))
                .contains("colour description is unknown, unknown, smpte2084")
        );
        assert!(reason(&|s| s.details.color_range = Some("pc".into())).contains("colour"));
        assert!(
            reason(&|s| s.details.field_order = Some("tt".into()))
                .ends_with("field order is tt, not unknown.")
        );
        assert!(
            reason(&|s| s.details.side_data = Some(r#"[{"rotation":90}]"#.into()))
                .ends_with("its video has a different rotation or other stream information.")
        );
        // Side data too long to compare never matches.
        let mut unknown = first.clone();
        unknown.streams[0].details.side_data = None;
        assert!(check(&[("a.mp4", &unknown), ("b.mp4", &unknown)]).is_err());
    }

    #[test]
    fn too_few_too_many_and_empty_files_are_refused() {
        let a = media(1.0, vec![audio("aac", 48_000, 2)]);
        assert_eq!(check(&[("a.m4a", &a)]), Err(JoinError::TooFew));
        let many: Vec<_> = (0..=MAX_JOIN_FILES).map(|_| ("a.m4a", &a)).collect();
        assert_eq!(check(&many), Err(JoinError::TooMany));
        let empty = media(1.0, vec![]);
        assert_eq!(
            check(&[("a.m4a", &a), ("empty.m4a", &empty)]),
            Err(JoinError::NothingToJoin {
                file: "empty.m4a".into()
            })
        );
    }

    #[test]
    fn the_list_quotes_paths_and_the_arguments_are_fixed() {
        let list = concat_list(&[
            Path::new(r"C:\Music\it's here ü 音.m4a"),
            Path::new(r"D:\b.m4a"),
        ])
        .unwrap();
        assert_eq!(
            list,
            "ffconcat version 1.0\nfile 'file:C:\\Music\\it'\\''s here ü 音.m4a'\nfile 'file:D:\\b.m4a'\n"
        );
        assert_eq!(
            concat_list(&[Path::new("b.m4a")]),
            Err(JoinError::UnusablePath)
        );
        assert_eq!(
            concat_list(&[Path::new("C:\\two\nlines.m4a")]),
            Err(JoinError::UnusablePath)
        );
        let args = ffmpeg_args(
            Path::new(r"C:\t\list.txt"),
            Path::new(r"C:\t\out.part"),
            "ipod",
            &[2, 0],
        )
        .unwrap();
        let args: Vec<_> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(
            args.windows(2)
                .any(|w| w == ["-protocol_whitelist", "file"])
        );
        assert!(args.windows(4).any(|w| w == ["-f", "concat", "-safe", "0"]));
        assert!(args.windows(2).any(|w| w == ["-c", "copy"]));
        // Each stream is mapped by index, in the order given.
        let maps: Vec<_> = args
            .windows(2)
            .filter(|w| w[0] == "-map")
            .map(|w| w[1].as_str())
            .collect();
        assert_eq!(maps, ["0:2", "0:0"]);
        assert_eq!(args.last().unwrap(), r"file:C:\t\out.part");
        for (list, streams) in [("list.txt", &[0][..]), (r"C:\t\list.txt", &[])] {
            assert_eq!(
                ffmpeg_args(Path::new(list), Path::new(r"C:\o"), "mp4", streams),
                Err(JoinError::UnusablePath)
            );
        }
        assert_eq!(muxer("M4A"), Some("ipod"));
        assert_eq!(muxer("wav"), Some("wav"));
        assert_eq!(muxer("mkv"), None);
    }

    #[test]
    fn the_result_must_match_the_first_file_and_add_up() {
        let first = media(10.0, vec![video(1280, 720), audio("aac", 48_000, 2)]);
        let joined = media(20.05, vec![video(1280, 720), audio("aac", 48_000, 2)]);
        assert_eq!(validate(&first, 2, Some(20.0), &joined), Ok(()));
        assert!(
            validate(&first, 2, Some(30.0), &joined)
                .unwrap_err()
                .contains("add up to 30.0")
        );
        let no_audio = media(20.0, vec![video(1280, 720)]);
        assert!(validate(&first, 2, Some(20.0), &no_audio).is_err());
        let mut extra = joined.clone();
        let mut subtitle = audio("mov_text", 0, 0);
        subtitle.kind = StreamKind::Subtitle;
        extra.streams.push(subtitle);
        assert!(validate(&first, 2, Some(20.0), &extra).is_err());
        assert_eq!(join_tolerance(10.0, 3), 0.5 + 0.2);
    }
}
