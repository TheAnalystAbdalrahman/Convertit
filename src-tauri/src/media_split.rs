//! Plans cutting parts out of one local audio or video file by time (#31).
//!
//! Everything here is pure. It checks the requested parts against the file's length,
//! names each part after its range, builds the FFprobe arguments that find where a fast
//! cut really starts and the FFmpeg arguments for both cut modes, and checks a finished
//! part. Running FFmpeg, reserving the output and publishing it are separate steps.

use std::ffi::OsString;
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::media_convert::{Preset, duration_tolerance, encode_args, prefixed};
use crate::media_join::joined_streams;
use crate::media_probe::{MediaInfo, StreamKind};

/// The most parts one split makes.
pub const MAX_PARTS: usize = 20;
/// The shortest part, in milliseconds.
pub const MIN_PART_MS: u64 = 100;

/// How a part is cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CutMode {
    /// Audio and video copied without re-encoding. FFmpeg starts the part at the keyframe
    /// at or before the requested start, so it may start earlier than asked, and video
    /// with B-frames may end a few frames later than asked. Both are reported (see
    /// [`actual_start_ms`] and [`actual_end_ms`]).
    Fast,
    /// The audio re-encoded with `Preset`, so the part starts and ends where asked, to
    /// within one audio frame. Video is not kept: Convertit has no video encoder yet (#23).
    Accurate(Preset),
}

/// One part, in milliseconds from the start of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    pub start_ms: u64,
    pub end_ms: u64,
}

impl fmt::Display for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} to {}", clock(self.start_ms), clock(self.end_ms))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SplitError {
    NoParts,
    TooManyParts,
    /// FFprobe gave no usable length, so no part can be checked against it.
    UnknownLength,
    EndNotAfterStart(Part),
    TooShort(Part),
    PastEnd {
        part: Part,
        length_ms: u64,
    },
    Duplicate(Part),
    /// A format that copies the audio as it is cannot cut accurately.
    CopyNotAccurate,
    /// The file has no audio or video to copy.
    NothingToCopy,
    UnusablePath,
}

impl fmt::Display for SplitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoParts => f.write_str("Add at least one part to cut."),
            Self::TooManyParts => write!(f, "A file can be split into at most {MAX_PARTS} parts at once."),
            Self::UnknownLength => {
                f.write_str("Convertit cannot tell how long this file is, so it cannot be split.")
            }
            Self::EndNotAfterStart(part) => write!(f, "The part {part} must end after it starts."),
            Self::TooShort(part) => write!(f, "The part {part} is shorter than 0.1 seconds."),
            Self::PastEnd { part, length_ms } => write!(
                f,
                "The part {part} goes past the end of the file, which is {} long.",
                clock(*length_ms)
            ),
            Self::Duplicate(part) => write!(f, "The part {part} is listed twice."),
            Self::CopyNotAccurate => f.write_str(
                "This format copies the audio as it is, so it cannot cut accurately. Choose another format.",
            ),
            Self::NothingToCopy => f.write_str("This file has no audio or video to cut."),
            Self::UnusablePath => f.write_str("The file's path cannot be passed to FFmpeg."),
        }
    }
}

impl std::error::Error for SplitError {}

/// The file's length in whole milliseconds, rounded up, when FFprobe gave a usable one.
pub fn length_ms(info: &MediaInfo) -> Option<u64> {
    info.duration_seconds
        .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
        .map(|seconds| (seconds * 1000.0).ceil() as u64)
}

/// Checks the parts against the file's length: each must end after it starts, last at
/// least [`MIN_PART_MS`] and end within the file, and none may be listed twice. Parts may
/// overlap: each is cut on its own.
pub fn check_parts(parts: &[Part], length_ms: Option<u64>) -> Result<(), SplitError> {
    if parts.is_empty() {
        return Err(SplitError::NoParts);
    }
    if parts.len() > MAX_PARTS {
        return Err(SplitError::TooManyParts);
    }
    let length_ms = length_ms.ok_or(SplitError::UnknownLength)?;
    for (at, &part) in parts.iter().enumerate() {
        if part.end_ms <= part.start_ms {
            return Err(SplitError::EndNotAfterStart(part));
        }
        if part.end_ms - part.start_ms < MIN_PART_MS {
            return Err(SplitError::TooShort(part));
        }
        if part.end_ms > length_ms {
            return Err(SplitError::PastEnd { part, length_ms });
        }
        if parts[..at].contains(&part) {
            return Err(SplitError::Duplicate(part));
        }
    }
    Ok(())
}

/// A time as people read it: `0:05`, `1:02:03` or `1:05.25`.
pub fn clock(ms: u64) -> String {
    let (hours, minutes, seconds) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60);
    let whole = if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    };
    format!("{whole}{}", fraction(ms))
}

/// The milliseconds of `ms` as a decimal fraction without trailing zeros, or nothing.
fn fraction(ms: u64) -> String {
    match ms % 1000 {
        0 => String::new(),
        rest => format!(".{rest:03}").trim_end_matches('0').to_string(),
    }
}

/// A time that Windows accepts in a file name: `0m05s`, `1h02m03s` or `1m05.25s`.
fn label(ms: u64) -> String {
    let (hours, minutes, seconds) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60);
    let hours = if hours > 0 {
        format!("{hours}h{minutes:02}m")
    } else {
        format!("{minutes}m")
    };
    format!("{hours}{seconds:02}{}s", fraction(ms))
}

/// Longest file-name component NTFS accepts, in UTF-16 code units.
const MAX_NAME_UTF16: usize = 255;
/// What the output planner may add to a name: ` (9999)`, and `_` before a reserved device
/// name.
const PLANNER_ROOM: usize = 8;

/// The name of a part of `stem`: `talk 1m05s-2m10s.m4a`. A long stem is shortened so the
/// name, with anything the output planner adds, stays within what Windows accepts, and the
/// range is always kept whole.
pub fn part_name(stem: &str, part: Part, extension: &str) -> String {
    named_part(
        stem,
        &format!("{}-{}", label(part.start_ms), label(part.end_ms)),
        extension,
    )
}

/// `<stem> <label>.<extension>`, with a long stem shortened so the name, with anything the
/// output planner adds, stays within what Windows accepts. `label` is always kept whole.
pub fn named_part(stem: &str, label: &str, extension: &str) -> String {
    let range = format!(" {label}.{extension}");
    let budget = MAX_NAME_UTF16
        .saturating_sub(PLANNER_ROOM)
        .saturating_sub(range.encode_utf16().count());
    let mut used = 0;
    let cut = stem
        .char_indices()
        .find(|&(_, c)| {
            used += c.len_utf16();
            used > budget
        })
        .map_or(stem.len(), |(at, _)| at);
    // As the planner does, so it never shortens the name again.
    let stem = stem[..cut].trim_end_matches(['.', ' ']);
    format!("{stem}{range}")
}

/// Milliseconds as seconds for FFmpeg: `2.500`.
fn seconds(ms: u64) -> String {
    format!("{}.{:03}", ms / 1000, ms % 1000)
}

/// The stream whose packets decide where a fast cut starts: the first copied video
/// stream, or else the first audio stream.
pub fn sync_stream(info: &MediaInfo) -> Option<u32> {
    let streams = joined_streams(info);
    let first = |kind| streams.iter().find(|stream| stream.kind == kind);
    first(StreamKind::Video)
        .or_else(|| first(StreamKind::Audio))
        .map(|stream| stream.index)
}

fn probe_args(input: &Path, entries: &[&str]) -> Result<Vec<OsString>, SplitError> {
    if !input.is_absolute() {
        return Err(SplitError::UnusablePath);
    }
    let head = ["-hide_banner", "-v", "error", "-protocol_whitelist", "file"];
    let tail = ["-of", "csv=p=0", "-i"];
    let mut args: Vec<OsString> = head
        .iter()
        .chain(entries)
        .chain(&tail)
        .map(OsString::from)
        .collect();
    args.push(prefixed(input));
    Ok(args)
}

/// The first number FFprobe printed, from `csv=p=0` output such as `2.000000,K__`.
fn first_number(stdout: &[u8]) -> Option<f64> {
    let text = std::str::from_utf8(stdout).ok()?;
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    let number: f64 = line.split(',').next()?.parse().ok()?;
    number.is_finite().then_some(number)
}

/// FFprobe's arguments to print when the file's timeline starts. FFmpeg's `-ss` counts
/// from there, while FFprobe's `-read_intervals` uses the timeline itself.
pub fn start_time_args(input: &Path) -> Result<Vec<OsString>, SplitError> {
    probe_args(input, &["-show_entries", "format=start_time"])
}

/// When the file's timeline starts, in seconds, from [`start_time_args`]'s output. FFmpeg
/// takes a file without one to start at zero.
pub fn parse_start_time(stdout: &[u8]) -> f64 {
    first_number(stdout).unwrap_or(0.0)
}

/// FFprobe's arguments to print the first packet of `stream` read after seeking to
/// `start_ms` into a file whose timeline starts at `file_start` seconds. FFprobe seeks as
/// FFmpeg's `-ss` does, to the keyframe at or before that time, so the packet is where a
/// fast cut starts.
pub fn sync_point_args(
    input: &Path,
    stream: u32,
    start_ms: u64,
    file_start: f64,
) -> Result<Vec<OsString>, SplitError> {
    let at = start_ms as f64 / 1000.0 + file_start;
    probe_args(
        input,
        &[
            "-select_streams",
            &stream.to_string(),
            "-read_intervals",
            &format!("{at:.6}%+#1"),
            "-show_entries",
            "packet=pts_time,flags",
        ],
    )
}

/// The time, from the start of a file whose timeline starts at `file_start`, of the packet
/// [`sync_point_args`] printed, if it has one.
pub fn parse_sync_point(stdout: &[u8], file_start: f64) -> Option<f64> {
    first_number(stdout).map(|time| time - file_start)
}

/// Where a fast cut of `part` really starts, in milliseconds, from the time `sync` that
/// [`parse_sync_point`] found; never later than asked, and never before the file starts.
/// Without a sync point the start is unknown, and a fast cut must not be made.
pub fn actual_start_ms(part: Part, sync: Option<f64>) -> Option<u64> {
    let found = (sync? * 1000.0).round().max(0.0) as u64;
    Some(found.min(part.start_ms))
}

/// How many packets from the start of a cut [`shown_span_args`] reads: enough to find the
/// earliest one shown, which B-frames can put after the first one stored.
const HEAD_PACKETS: u32 = 16;

/// How many seconds before the end of a cut [`shown_span_args`] starts reading again, from
/// the keyframe at or before that time: the last frames shown are stored near the end.
const TAIL_SECONDS: f64 = 3.0;

/// FFprobe's arguments to print when each packet of `stream` is shown and for how long, in
/// a cut whose file lasts `length` seconds. Only the first packets and the last seconds are
/// read, so a long part is not read whole; without a length, every packet is.
pub fn shown_span_args(
    output: &Path,
    stream: u32,
    length: Option<f64>,
) -> Result<Vec<OsString>, SplitError> {
    let stream = stream.to_string();
    let mut entries = vec!["-select_streams", &stream];
    let intervals = length
        .filter(|length| length.is_finite())
        .map(|length| format!("%+#{HEAD_PACKETS},{:.6}%", (length - TAIL_SECONDS).max(0.0)));
    if let Some(intervals) = &intervals {
        entries.extend(["-read_intervals", intervals]);
    }
    entries.extend(["-show_entries", "packet=pts_time,duration_time"]);
    probe_args(output, &entries)
}

/// How long the packets [`shown_span_args`] printed are shown, in seconds: from the
/// earliest one shown to where the last one shown ends. A packet without a length counts
/// as an instant. `None` without a positive span.
pub fn parse_shown_span(stdout: &[u8]) -> Option<f64> {
    let text = std::str::from_utf8(stdout).ok()?;
    let finite = |text: &str| text.trim().parse::<f64>().ok().filter(|n| n.is_finite());
    let (first, last) = text
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(',');
            let shown = finite(fields.next()?)?;
            let length = fields.next().and_then(finite).unwrap_or(0.0).max(0.0);
            Some((shown, shown + length))
        })
        .fold(None, |span: Option<(f64, f64)>, (from, to)| match span {
            Some((first, last)) => Some((first.min(from), last.max(to))),
            None => Some((from, to)),
        })?;
    let span = last - first;
    (span > 0.0).then_some(span)
}

/// Where a fast cut that starts at `start_ms` really ends, in milliseconds: the start plus
/// `shown`, the span [`parse_shown_span`] found in `output`'s first video stream, or else
/// its first audio stream, which is what people see or hear. Stream copy cuts by decoding
/// order, so video with B-frames keeps frames shown after the requested end, and a
/// stream's stored length can leave some of them out. Falls back to the file's length;
/// `None` without either.
pub fn actual_end_ms(start_ms: u64, shown: Option<f64>, output: &MediaInfo) -> Option<u64> {
    let positive = |seconds: Option<f64>| seconds.filter(|s| s.is_finite() && *s > 0.0);
    let length = positive(shown).or(positive(output.duration_seconds))?;
    Some(start_ms + (length * 1000.0).round() as u64)
}

fn head(part: Part, input: &Path, output: &Path) -> Result<Vec<OsString>, SplitError> {
    if !input.is_absolute() || !output.is_absolute() {
        return Err(SplitError::UnusablePath);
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
        "-ss",
        &seconds(part.start_ms),
        "-t",
        &seconds(part.end_ms - part.start_ms),
        "-i",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    args.push(prefixed(input));
    Ok(args)
}

/// FFmpeg's arguments for a fast cut: `streams`, the source's indexes from
/// [`joined_streams`], copied in order into `output`, written as `muxer`. Timestamps are
/// shifted to start at zero.
pub fn fast_args(
    part: Part,
    input: &Path,
    streams: &[u32],
    muxer: &str,
    output: &Path,
) -> Result<Vec<OsString>, SplitError> {
    if streams.is_empty() {
        return Err(SplitError::NothingToCopy);
    }
    let mut args = head(part, input, output)?;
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
        "-avoid_negative_ts",
        "make_zero",
        "-f",
        muxer,
        "-y",
    ];
    args.extend(rest.into_iter().map(OsString::from));
    args.push(prefixed(output));
    Ok(args)
}

/// FFmpeg's arguments for an accurate cut: audio `track` re-encoded with `preset`. FFmpeg
/// decodes from the keyframe before the start and drops what comes before it.
pub fn accurate_args(
    part: Part,
    preset: Preset,
    input: &Path,
    track: u32,
    output: &Path,
) -> Result<Vec<OsString>, SplitError> {
    if preset.copies() {
        return Err(SplitError::CopyNotAccurate);
    }
    let mut args = head(part, input, output)?;
    let map = format!("0:{track}");
    let common = [
        "-map",
        map.as_str(),
        "-vn",
        "-sn",
        "-dn",
        "-map_chapters",
        "-1",
    ];
    args.extend(common.iter().chain(encode_args(preset)).map(OsString::from));
    args.push("-y".into());
    args.push(prefixed(output));
    Ok(args)
}

/// Checks a fast cut against its source: the same copied streams in the same order with
/// the same format, sample rate, channels and picture size, and about `expected` seconds
/// long.
pub fn validate_fast(source: &MediaInfo, expected: f64, output: &MediaInfo) -> Result<(), String> {
    let wrong = || "The part did not come out as expected.".to_string();
    let (want, got) = (joined_streams(source), joined_streams(output));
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
    let found = output.duration_seconds.ok_or_else(wrong)?;
    if (found - expected).abs() > duration_tolerance(expected) {
        return Err(format!(
            "The part is {found:.1} seconds long instead of about {expected:.1}."
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine_locator::{self, Engine};
    use crate::media_probe::{StreamDetails, StreamInfo};
    use std::path::PathBuf;
    use std::process::Command;

    const fn part(start_ms: u64, end_ms: u64) -> Part {
        Part { start_ms, end_ms }
    }

    fn stream(index: u32, kind: StreamKind, codec: &str) -> StreamInfo {
        StreamInfo {
            index,
            kind,
            codec: Some(codec.into()),
            channels: (kind == StreamKind::Audio).then_some(2),
            language: None,
            duration_seconds: None,
            tagged_duration_seconds: None,
            details: StreamDetails {
                sample_rate: (kind == StreamKind::Audio).then_some(48_000),
                width: (kind == StreamKind::Video).then_some(160),
                height: (kind == StreamKind::Video).then_some(120),
                ..StreamDetails::default()
            },
            labels: Default::default(),
        }
    }

    fn media(duration: Option<f64>, streams: Vec<StreamInfo>) -> MediaInfo {
        MediaInfo {
            container: "mov,mp4,m4a,3gp,3g2,mj2".into(),
            duration_seconds: duration,
            streams,
        }
    }

    fn clip(duration: f64) -> MediaInfo {
        media(
            Some(duration),
            vec![
                stream(0, StreamKind::Video, "h264"),
                stream(1, StreamKind::Audio, "aac"),
            ],
        )
    }

    fn strings(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn parts_inside_the_file_are_accepted() {
        let length = length_ms(&clip(59.9804));
        assert_eq!(length, Some(59_981));
        assert_eq!(
            check_parts(&[part(0, 5_000), part(2_000, 59_981)], length),
            Ok(())
        );
        // Overlapping parts are cut on their own.
        assert_eq!(
            check_parts(&[part(0, 3_000), part(1_000, 4_000)], length),
            Ok(())
        );
        let most: Vec<Part> = (0..MAX_PARTS as u64)
            .map(|n| part(n * 1_000, n * 1_000 + 500))
            .collect();
        assert_eq!(check_parts(&most, length), Ok(()));
    }

    #[test]
    fn empty_reversed_short_late_and_repeated_parts_are_refused() {
        let length = Some(10_000);
        let cases = [
            (vec![], SplitError::NoParts),
            (
                vec![part(3_000, 3_000)],
                SplitError::EndNotAfterStart(part(3_000, 3_000)),
            ),
            (
                vec![part(4_000, 3_000)],
                SplitError::EndNotAfterStart(part(4_000, 3_000)),
            ),
            (
                vec![part(3_000, 3_099)],
                SplitError::TooShort(part(3_000, 3_099)),
            ),
            (
                vec![part(9_000, 10_001)],
                SplitError::PastEnd {
                    part: part(9_000, 10_001),
                    length_ms: 10_000,
                },
            ),
            (
                vec![part(10_500, 11_000)],
                SplitError::PastEnd {
                    part: part(10_500, 11_000),
                    length_ms: 10_000,
                },
            ),
            (
                vec![part(0, 1_000), part(0, 1_000)],
                SplitError::Duplicate(part(0, 1_000)),
            ),
        ];
        for (parts, error) in cases {
            assert_eq!(check_parts(&parts, length), Err(error.clone()), "{parts:?}");
        }
        let many: Vec<Part> = (0..=MAX_PARTS as u64)
            .map(|n| part(n * 100, n * 100 + 100))
            .collect();
        assert_eq!(check_parts(&many, length), Err(SplitError::TooManyParts));
        assert_eq!(
            SplitError::PastEnd {
                part: part(9_000, 10_001),
                length_ms: 10_000
            }
            .to_string(),
            "The part 0:09 to 0:10.001 goes past the end of the file, which is 0:10 long."
        );
    }

    #[test]
    fn a_file_of_unknown_length_cannot_be_split() {
        for duration in [
            None,
            Some(0.0),
            Some(-1.0),
            Some(f64::NAN),
            Some(f64::INFINITY),
        ] {
            let length = length_ms(&media(duration, vec![]));
            assert_eq!(length, None, "{duration:?}");
            assert_eq!(
                check_parts(&[part(0, 1_000)], length),
                Err(SplitError::UnknownLength)
            );
        }
    }

    #[test]
    fn parts_are_named_after_their_range() {
        assert_eq!(
            part_name("talk", part(65_000, 130_000), "m4a"),
            "talk 1m05s-2m10s.m4a"
        );
        assert_eq!(
            part_name("talk", part(0, 100), "wav"),
            "talk 0m00s-0m00.1s.wav"
        );
        assert_eq!(
            part_name("a b", part(3_723_250, 3_725_000), "mp4"),
            "a b 1h02m03.25s-1h02m05s.mp4"
        );
        // A long stem is shortened, never the range, and never inside a character.
        let units = |name: &str| name.encode_utf16().count();
        for stem in [
            "a".repeat(240),
            "😀".repeat(200),
            format!("{}.  ", "b".repeat(232)),
        ] {
            let name = part_name(&stem, part(0, 1_000), "mp4");
            assert!(units(&name) <= MAX_NAME_UTF16 - PLANNER_ROOM, "{name}");
            assert!(name.ends_with(" 0m00s-0m01s.mp4"), "{name}");
            assert!(!name.contains(". 0m") && !name.contains("  0m"), "{name}");
        }
        assert_eq!(
            units(&part_name(&"😀".repeat(200), part(0, 1_000), "mp4")),
            246
        );
        assert_eq!(clock(5_000), "0:05");
        assert_eq!(clock(65_250), "1:05.25");
        assert_eq!(clock(3_723_007), "1:02:03.007");
    }

    #[test]
    fn the_sync_stream_is_the_first_video_or_else_audio() {
        assert_eq!(sync_stream(&clip(5.0)), Some(0));
        let mut cover = stream(0, StreamKind::Video, "mjpeg");
        cover.details.attached_picture = true;
        let song = media(Some(5.0), vec![cover, stream(1, StreamKind::Audio, "aac")]);
        assert_eq!(sync_stream(&song), Some(1));
        let subtitles = media(Some(5.0), vec![stream(0, StreamKind::Subtitle, "mov_text")]);
        assert_eq!(sync_stream(&subtitles), None);
    }

    #[test]
    fn the_sync_point_is_the_first_packet_after_seeking() {
        let input = PathBuf::from(r"C:\In\talk.mp4");
        assert_eq!(
            strings(&sync_point_args(&input, 0, 2_500, 0.0).unwrap()),
            [
                "-hide_banner",
                "-v",
                "error",
                "-protocol_whitelist",
                "file",
                "-select_streams",
                "0",
                "-read_intervals",
                "2.500000%+#1",
                "-show_entries",
                "packet=pts_time,flags",
                "-of",
                "csv=p=0",
                "-i",
                r"file:C:\In\talk.mp4",
            ]
        );
        assert_eq!(
            sync_point_args(Path::new("talk.mp4"), 0, 0, 0.0),
            Err(SplitError::UnusablePath)
        );
        assert_eq!(parse_sync_point(b"2.000000,K__\r\n", 0.0), Some(2.0));
        assert_eq!(parse_sync_point(b"\n-0.021333,K__\n", 0.0), Some(-0.021333));
        for output in [&b""[..], b"N/A,K__\n", b"nan,K__\n", b"\xff,K__"] {
            assert_eq!(parse_sync_point(output, 0.0), None, "{output:?}");
        }

        // FFmpeg's -ss counts from the start of the file's timeline; FFprobe's seek does
        // not, so the start is added to the seek and taken off the packet's time.
        let args = strings(&sync_point_args(&input, 1, 2_500, 9.978667).unwrap());
        assert_eq!(args[6..9], ["1", "-read_intervals", "12.478667%+#1"]);
        assert_eq!(parse_sync_point(b"12.000000,K__", 10.0), Some(2.0));
        assert_eq!(
            strings(&start_time_args(&input).unwrap())[5..],
            [
                "-show_entries",
                "format=start_time",
                "-of",
                "csv=p=0",
                "-i",
                r"file:C:\In\talk.mp4"
            ]
        );
        assert_eq!(parse_start_time(b"9.978667\r\n"), 9.978667);
        assert_eq!(parse_start_time(b"N/A\n"), 0.0);
        assert_eq!(parse_start_time(b""), 0.0);
    }

    /// The verified development engine, when `CONVERTIT_ENGINE_DIR` is set.
    fn engine() -> Option<Engine> {
        let Some(dir) = std::env::var_os(engine_locator::ENGINE_DIR_VAR) else {
            eprintln!("skipped: CONVERTIT_ENGINE_DIR is not set");
            return None;
        };
        let candidates = engine_locator::candidate_dirs(|| None, Some(dir)).unwrap();
        let (version, pins) = engine_locator::pins().unwrap();
        Some(engine_locator::locate_in(&candidates, &version, &pins).unwrap())
    }

    fn run(program: &Path, args: &[OsString]) -> Vec<u8> {
        let output = Command::new(program).args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        output.stdout
    }

    /// With the pinned engine, FFprobe finds where FFmpeg starts a fast cut, also in a file
    /// whose timeline starts at 10 seconds, and the cut ends where asked.
    #[test]
    fn ffprobe_finds_where_ffmpeg_starts_a_fast_cut() {
        let Some(engine) = engine() else {
            return;
        };
        let dir = std::env::temp_dir().join(format!(
            "convertit-split-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let asked = part(2_500, 4_500);
        // Keyframes every 2 seconds: at 25 frames a second without B-frames, also with the
        // timeline starting at 10 s, and at 60 frames a second with two B-frames, in MPEG-4
        // and in H.264. The engine encodes H.264 with B-frames only on an NVIDIA graphics
        // card, so that clip is skipped without one.
        for (name, codec, rate, gop, b_frames, offset) in [
            ("plain", "mpeg4", "25", "50", "0", "0"),
            ("offset", "mpeg4", "25", "50", "0", "10"),
            ("b-frames", "mpeg4", "60", "120", "2", "0"),
            ("h264", "h264_nvenc", "60", "120", "2", "0"),
        ] {
            let source = dir.join(format!("clip {name}.mp4"));
            let made = Command::new(engine.ffmpeg())
                .args(["-v", "error", "-nostdin", "-f", "lavfi", "-i"])
                .arg(format!("testsrc=size=160x120:rate={rate}:duration=6"))
                .args([
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:sample_rate=48000:duration=6",
                ])
                .args(["-c:v", codec, "-g", gop, "-bf", b_frames, "-c:a", "aac"])
                .args(["-output_ts_offset", offset, "-f", "mp4"])
                .arg(&source)
                .output()
                .unwrap();
            if !made.status.success() && codec == "h264_nvenc" {
                eprintln!("skipped {name}: {}", String::from_utf8_lossy(&made.stderr));
                continue;
            }
            assert!(made.status.success(), "{made:?}");
            let start =
                parse_start_time(&run(&engine.ffprobe(), &start_time_args(&source).unwrap()));
            let args = sync_point_args(&source, 0, asked.start_ms, start).unwrap();
            let sync = parse_sync_point(&run(&engine.ffprobe(), &args), start);
            let from = actual_start_ms(asked, sync).unwrap();
            // The keyframe at 2 s, give or take the AAC priming the timeline starts with.
            assert!((1_975..=2_025).contains(&from), "{name}: {from}");

            let output = dir.join(format!("part {name}.mp4"));
            run(
                &engine.ffmpeg(),
                &fast_args(asked, &source, &[0, 1], "mp4", &output).unwrap(),
            );
            let info = |path: &Path| crate::media_inspect::inspect_file(&engine, path).unwrap();
            let expected = 4.5 - from as f64 / 1000.0;
            assert_eq!(
                validate_fast(&info(&source), expected, &info(&output)),
                Ok(())
            );
            // The reported end is where the last frame shown ends, measured on its own from
            // every packet: never before the requested end, and B-frames add a few frames.
            let cut = info(&output);
            let stream = sync_stream(&cut).unwrap();
            let args = shown_span_args(&output, stream, cut.duration_seconds).unwrap();
            let shown = parse_shown_span(&run(&engine.ffprobe(), &args));
            let end = actual_end_ms(from, shown, &cut).unwrap();
            let packets = run(
                &engine.ffprobe(),
                &probe_args(
                    &output,
                    &[
                        "-select_streams",
                        "0",
                        "-show_entries",
                        "packet=pts_time,duration_time",
                    ],
                )
                .unwrap(),
            );
            let spans: Vec<(f64, f64)> = String::from_utf8(packets)
                .unwrap()
                .lines()
                .filter_map(|line| {
                    let (pts, length) = line.trim().split_once(',')?;
                    Some((pts.parse().ok()?, length.parse().ok()?))
                })
                .collect();
            let first = spans
                .iter()
                .map(|span| span.0)
                .fold(f64::INFINITY, f64::min);
            let last = spans.iter().map(|span| span.0 + span.1).fold(0.0, f64::max);
            let shown = from as f64 + (last - first) * 1000.0;
            assert!(
                (end as f64 - shown).abs() <= 2.0,
                "{name}: {end} ms, shown {shown}"
            );
            assert!((4_480..=4_600).contains(&end), "{name}: {end}");
            if b_frames != "0" {
                assert!(end > asked.end_ms, "{name}: {end}");
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_fast_cut_starts_at_its_keyframe_and_ends_with_its_last_shown_frame() {
        let asked = part(2_500, 4_500);
        assert_eq!(actual_start_ms(asked, Some(2.0)), Some(2_000));
        // Never later than asked, nor before the file starts.
        assert_eq!(actual_start_ms(asked, Some(2.5004)), Some(2_500));
        assert_eq!(actual_start_ms(part(0, 1_000), Some(-0.021)), Some(0));
        assert_eq!(actual_start_ms(asked, None), None);

        // The shown span counts, not the file's length.
        assert_eq!(
            actual_end_ms(2_000, Some(2.566667), &clip(2.5)),
            Some(4_567)
        );
        // Without one, the file's.
        assert_eq!(actual_end_ms(2_000, None, &clip(2.5)), Some(4_500));
        assert_eq!(
            actual_end_ms(2_000, Some(f64::NAN), &clip(2.5)),
            Some(4_500)
        );
        assert_eq!(actual_end_ms(2_000, None, &clip(f64::NAN)), None);
        assert_eq!(actual_end_ms(2_000, None, &media(None, vec![])), None);
    }

    #[test]
    fn the_shown_span_runs_from_the_earliest_packet_shown_to_the_end_of_the_last() {
        let output = PathBuf::from(r"C:\In\.convertit-1.tmp");
        assert_eq!(
            strings(&shown_span_args(&output, 1, Some(7.5)).unwrap())[5..],
            [
                "-select_streams",
                "1",
                "-read_intervals",
                "%+#16,4.500000%",
                "-show_entries",
                "packet=pts_time,duration_time",
                "-of",
                "csv=p=0",
                "-i",
                r"file:C:\In\.convertit-1.tmp"
            ]
        );
        // A short cut is read from its start twice, which changes nothing.
        assert_eq!(
            strings(&shown_span_args(&output, 0, Some(1.0)).unwrap())[8],
            "%+#16,0.000000%"
        );
        // Without a length, every packet.
        assert_eq!(
            strings(&shown_span_args(&output, 0, None).unwrap())[5..9],
            [
                "-select_streams",
                "0",
                "-show_entries",
                "packet=pts_time,duration_time"
            ]
        );
        assert_eq!(
            shown_span_args(Path::new("part.mp4"), 0, None),
            Err(SplitError::UnusablePath)
        );

        // B-frames store a frame before the ones shown ahead of it.
        let packets = b"0.5,0.25\n0.25,0.25\r\n1.5,N/A\n\nN/A,0.1\n1.0,0.25\n";
        assert_eq!(parse_shown_span(packets), Some(1.25));
        for output in [&b""[..], b"N/A,N/A\n", b"1.0,0.0\n", b"nan,1\n", b"\xff,1"] {
            assert_eq!(parse_shown_span(output), None, "{output:?}");
        }
    }

    #[test]
    fn fast_cuts_copy_the_streams_from_the_start() {
        let args = fast_args(
            part(2_500, 4_750),
            Path::new(r"C:\In\talk.mp4"),
            &[0, 1],
            "mp4",
            Path::new(r"C:\In\.convertit-1.tmp"),
        )
        .unwrap();
        assert_eq!(
            strings(&args),
            [
                "-hide_banner",
                "-nostdin",
                "-v",
                "error",
                "-nostats",
                "-progress",
                "pipe:1",
                "-protocol_whitelist",
                "file",
                "-ss",
                "2.500",
                "-t",
                "2.250",
                "-i",
                r"file:C:\In\talk.mp4",
                "-map",
                "0:0",
                "-map",
                "0:1",
                "-c",
                "copy",
                "-sn",
                "-dn",
                "-map_chapters",
                "-1",
                "-avoid_negative_ts",
                "make_zero",
                "-f",
                "mp4",
                "-y",
                r"file:C:\In\.convertit-1.tmp",
            ]
        );
        let input = Path::new(r"C:\In\talk.mp4");
        assert_eq!(
            fast_args(part(0, 1_000), input, &[], "mp4", input),
            Err(SplitError::NothingToCopy)
        );
        assert_eq!(
            fast_args(part(0, 1_000), Path::new("talk.mp4"), &[0], "mp4", input),
            Err(SplitError::UnusablePath)
        );
    }

    #[test]
    fn accurate_cuts_re_encode_the_audio_track() {
        let input = Path::new(r"C:\In\talk.mp4");
        let output = Path::new(r"C:\In\.convertit-2.tmp");
        let args = accurate_args(part(1_234, 3_234), Preset::Mp3, input, 2, output).unwrap();
        let args = strings(&args);
        assert_eq!(
            args[9..15],
            ["-ss", "1.234", "-t", "2.000", "-i", r"file:C:\In\talk.mp4"]
        );
        assert_eq!(
            args[15..],
            [
                "-map",
                "0:2",
                "-vn",
                "-sn",
                "-dn",
                "-map_chapters",
                "-1",
                "-c:a",
                "libmp3lame",
                "-q:a",
                "2",
                "-f",
                "mp3",
                "-y",
                r"file:C:\In\.convertit-2.tmp",
            ]
        );
        for copy in [Preset::M4aCopy, Preset::Original, Preset::WavCopy] {
            assert_eq!(
                accurate_args(part(0, 1_000), copy, input, 1, output),
                Err(SplitError::CopyNotAccurate)
            );
        }
        assert_eq!(
            accurate_args(
                part(0, 1_000),
                Preset::M4aSmall,
                input,
                1,
                Path::new("out.tmp")
            ),
            Err(SplitError::UnusablePath)
        );
    }

    #[test]
    fn a_fast_cut_must_keep_the_streams_and_length() {
        let source = clip(10.0);
        assert_eq!(validate_fast(&source, 2.5, &clip(2.52)), Ok(()));
        assert!(
            validate_fast(&source, 2.5, &clip(3.2))
                .unwrap_err()
                .contains("3.2 seconds long instead of about 2.5")
        );
        let audio_only = media(Some(2.5), vec![stream(0, StreamKind::Audio, "aac")]);
        assert!(validate_fast(&source, 2.5, &audio_only).is_err());
        let mut other = clip(2.5);
        other.streams[1].codec = Some("mp3".into());
        assert!(validate_fast(&source, 2.5, &other).is_err());
        let mut extra = clip(2.5);
        extra
            .streams
            .push(stream(2, StreamKind::Subtitle, "mov_text"));
        assert!(validate_fast(&source, 2.5, &extra).is_err());
        assert!(validate_fast(&source, 2.5, &media(None, clip(2.5).streams)).is_err());
    }
}
