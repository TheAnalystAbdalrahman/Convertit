//! Plans one local audio conversion and checks its result (#15, #16, #17).
//!
//! Everything here is pure: it chooses the audio track, builds the fixed FFmpeg argument
//! vector, turns FFmpeg's `-progress` output into progress events, and validates the
//! FFprobe details of the finished file. Running FFmpeg, reserving the output and
//! publishing it are separate steps.

use std::ffi::OsString;
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::media_probe::{MediaInfo, StreamInfo, StreamKind};

/// The output formats Convertit offers for audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Preset {
    /// MP3, LAME VBR quality 2 (about 190 kbit/s for stereo).
    Mp3,
    /// The selected AAC track copied into M4A without re-encoding.
    M4aCopy,
    /// A smaller MP3: LAME VBR quality 6 (about 115 kbit/s for stereo).
    Mp3Small,
    /// M4A with AAC re-encoded at a fixed 128 kbit/s.
    M4aSmall,
    /// Uncompressed 16-bit WAV, at the source's sample rate and channels.
    Wav,
    /// FLAC, at the source's sample rate and channels. Lossless up to 24 bits a sample;
    /// deeper samples (32-bit or floating point) are stored at 24 bits.
    Flac,
    /// The chosen track kept as it is, in a file of its own type, or converted when no such
    /// file fits it. [`resolve`] decides which, once the track is known.
    Original,
    /// MP3 audio copied into an MP3 file. Only [`resolve`] chooses it.
    #[serde(skip)]
    Mp3Copy,
    /// FLAC audio copied into a FLAC file. Only [`resolve`] chooses it.
    #[serde(skip)]
    FlacCopy,
    /// PCM or ADPCM audio copied into a WAV file. Only [`resolve`] chooses it.
    #[serde(skip)]
    WavCopy,
    /// ALAC audio copied into an M4A file. Only [`resolve`] chooses it.
    #[serde(skip)]
    AlacCopy,
}

impl Preset {
    /// The output's extension, or `None` for [`Preset::Original`], whose type depends on
    /// the track.
    pub fn extension(self) -> Option<&'static str> {
        match self {
            Self::Mp3 | Self::Mp3Small | Self::Mp3Copy => Some("mp3"),
            Self::M4aCopy | Self::M4aSmall | Self::AlacCopy => Some("m4a"),
            Self::Wav | Self::WavCopy => Some("wav"),
            Self::Flac | Self::FlacCopy => Some("flac"),
            Self::Original => None,
        }
    }

    /// Whether the audio is copied as it is, which cannot cut accurately.
    pub fn copies(self) -> bool {
        matches!(
            self,
            Self::M4aCopy
                | Self::Original
                | Self::Mp3Copy
                | Self::FlacCopy
                | Self::WavCopy
                | Self::AlacCopy
        )
    }

    /// The codec FFprobe reports for the output's one audio stream, made from `source`.
    fn output_codec(self, source: &StreamInfo) -> &str {
        match self {
            Self::Mp3 | Self::Mp3Small | Self::Mp3Copy => "mp3",
            Self::M4aCopy | Self::M4aSmall => "aac",
            Self::Wav => "pcm_s16le",
            Self::Flac | Self::FlacCopy => "flac",
            Self::AlacCopy => "alac",
            // A copy keeps the source's codec; with none known, nothing can match.
            Self::WavCopy => source.codec.as_deref().unwrap_or("an unknown codec"),
            // Never validated: it is resolved first.
            Self::Original => "a resolved format",
        }
    }

    /// The channel count to expect from a source track with `channels`. The MP3 encoder
    /// supports mono and stereo only, so FFmpeg downmixes anything wider to stereo.
    fn output_channels(self, channels: u32) -> u32 {
        match self {
            Self::Mp3 | Self::Mp3Small => channels.min(2),
            _ => channels,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {
    RelativePath,
    /// The file has no audio track, so FFmpeg is never started.
    NoAudio,
    /// The requested stream does not exist or is not audio.
    NotAnAudioTrack(u32),
    /// The file has several audio tracks and none was chosen.
    TrackRequired,
    /// M4A copies the track as-is, which only works for AAC.
    NotAac {
        codec: Option<String>,
    },
    /// "Keep original" was not resolved to a file type before FFmpeg's arguments were made.
    Unresolved,
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RelativePath => f.write_str("The file path is not absolute."),
            Self::NoAudio => f.write_str("This file has no audio track to convert."),
            Self::NotAnAudioTrack(index) => write!(f, "Track {index} is not an audio track."),
            Self::TrackRequired => f.write_str("Choose which audio track to convert."),
            Self::NotAac { codec } => write!(
                f,
                "M4A (original quality) needs an AAC track, but this one is {}. Choose MP3 instead.",
                codec.as_deref().unwrap_or("an unknown format")
            ),
            Self::Unresolved => f.write_str("The output's file type was not chosen."),
        }
    }
}

impl std::error::Error for PlanError {}

/// Picks the audio track: the requested one, or the only one.
pub fn choose_track(info: &MediaInfo, requested: Option<u32>) -> Result<&StreamInfo, PlanError> {
    let mut audio = info.audio_streams();
    match requested {
        Some(index) => info
            .streams
            .iter()
            .find(|stream| stream.index == index && stream.kind == StreamKind::Audio)
            .ok_or(PlanError::NotAnAudioTrack(index)),
        None => match (audio.next(), audio.next()) {
            (None, _) => Err(PlanError::NoAudio),
            (Some(only), None) => Ok(only),
            (Some(_), Some(_)) => Err(PlanError::TrackRequired),
        },
    }
}

/// Checks that `preset` can be produced from `track` without silent transcoding.
pub fn check_compatible(preset: Preset, track: &StreamInfo) -> Result<(), PlanError> {
    if preset == Preset::M4aCopy && track.codec.as_deref() != Some("aac") {
        return Err(PlanError::NotAac {
            codec: track.codec.clone(),
        });
    }
    Ok(())
}

/// What a conversion makes: `preset`, which for [`Preset::Original`] is the copy that
/// fits the track's codec, or a conversion when no file Convertit writes can hold it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// Never [`Preset::Original`].
    pub preset: Preset,
    /// The codec that could not be kept as it is, when "Keep original" converted instead.
    pub converted_from: Option<String>,
}

/// Codecs a WAV file holds as they are.
const WAV_CODECS: [&str; 10] = [
    "pcm_u8",
    "pcm_s16le",
    "pcm_s24le",
    "pcm_s32le",
    "pcm_f32le",
    "pcm_f64le",
    "pcm_alaw",
    "pcm_mulaw",
    "adpcm_ms",
    "adpcm_ima_wav",
];

/// Resolves `preset` for `track`, after checking it can be made (see [`check_compatible`]).
/// "Keep original" copies AAC and ALAC into M4A, MP3 into MP3, FLAC into FLAC and what
/// WAV holds into WAV. Any other codec is converted: other PCM (such as big-endian) to
/// FLAC, the rest (such as AC-3, E-AC-3, Opus and Vorbis) to MP3.
pub fn resolve(preset: Preset, track: &StreamInfo) -> Result<Resolved, PlanError> {
    check_compatible(preset, track)?;
    if preset != Preset::Original {
        return Ok(Resolved {
            preset,
            converted_from: None,
        });
    }
    let codec = track.codec.as_deref().unwrap_or_default();
    let copy = match codec {
        "aac" => Some(Preset::M4aCopy),
        "mp3" => Some(Preset::Mp3Copy),
        "flac" => Some(Preset::FlacCopy),
        "alac" => Some(Preset::AlacCopy),
        _ if WAV_CODECS.contains(&codec) => Some(Preset::WavCopy),
        _ => None,
    };
    Ok(match copy {
        Some(preset) => Resolved {
            preset,
            converted_from: None,
        },
        None => Resolved {
            preset: if codec.starts_with("pcm_") {
                Preset::Flac
            } else {
                Preset::Mp3
            },
            converted_from: Some(track.codec.clone().unwrap_or_else(|| "unknown".into())),
        },
    })
}

/// The complete FFmpeg argument vector. `output` is the reserved temporary file, which
/// FFmpeg overwrites in place (`-y`). Both paths get the `file:` prefix, so neither can be
/// read as an option, a URL or another protocol, and the muxer is named explicitly because
/// the temporary name has no media extension.
pub fn ffmpeg_args(
    preset: Preset,
    input: &Path,
    track: u32,
    output: &Path,
) -> Result<Vec<OsString>, PlanError> {
    if !input.is_absolute() || !output.is_absolute() {
        return Err(PlanError::RelativePath);
    }
    if preset == Preset::Original {
        return Err(PlanError::Unresolved);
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
    let map = format!("0:{track}");
    let codec = encode_args(preset);
    let common = [
        "-map",
        map.as_str(),
        "-vn",
        "-sn",
        "-dn",
        "-map_chapters",
        "-1",
    ];
    args.extend(common.iter().chain(codec).map(OsString::from));
    args.push("-y".into());
    args.push(prefixed(output));
    Ok(args)
}

/// The audio codec and muxer arguments for `preset`.
pub fn encode_args(preset: Preset) -> &'static [&'static str] {
    match preset {
        Preset::Mp3 => &["-c:a", "libmp3lame", "-q:a", "2", "-f", "mp3"],
        Preset::M4aCopy => &["-c:a", "copy", "-f", "ipod"],
        Preset::Mp3Small => &["-c:a", "libmp3lame", "-q:a", "6", "-f", "mp3"],
        Preset::M4aSmall => &["-c:a", "aac", "-b:a", "128k", "-f", "ipod"],
        // RF64 once the file passes 4 GiB, where a plain RIFF header can no longer hold
        // its size; smaller files stay ordinary WAV.
        Preset::Wav => &["-c:a", "pcm_s16le", "-rf64", "auto", "-f", "wav"],
        Preset::Flac => &["-c:a", "flac", "-f", "flac"],
        Preset::Mp3Copy => &["-c:a", "copy", "-f", "mp3"],
        Preset::FlacCopy => &["-c:a", "copy", "-f", "flac"],
        Preset::WavCopy => &["-c:a", "copy", "-rf64", "auto", "-f", "wav"],
        Preset::AlacCopy => &["-c:a", "copy", "-f", "ipod"],
        // Refused by `ffmpeg_args` and `accurate_args` before this is used.
        Preset::Original => &[],
    }
}

/// `path` with the `file:` prefix, so FFmpeg reads it as a local file and never as an
/// option, a URL or another protocol.
pub fn prefixed(path: &Path) -> OsString {
    let mut value = OsString::from("file:");
    value.push(path.as_os_str());
    value
}

/// One progress report from FFmpeg.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    /// Seconds of output written so far, if FFmpeg reported it.
    pub out_seconds: Option<f64>,
    /// `out_seconds` over the source duration, clamped to 0..=1. `None` when either is
    /// unknown, which the UI shows as indeterminate progress.
    pub fraction: Option<f64>,
    /// FFmpeg reported `progress=end`.
    pub done: bool,
}

/// The longest `-progress` line kept; longer lines are skipped, not buffered without bound.
const MAX_PROGRESS_LINE: usize = 1024;

/// Turns FFmpeg `-progress` output into [`Progress`] events. FFmpeg prints `key=value`
/// lines and ends each block with `progress=continue` or `progress=end`.
#[derive(Debug)]
pub struct ProgressParser {
    duration: Option<f64>,
    line: Vec<u8>,
    overlong: bool,
    out_seconds: Option<f64>,
}

impl ProgressParser {
    pub fn new(duration_seconds: Option<f64>) -> Self {
        Self {
            duration: duration_seconds.filter(|d| d.is_finite() && *d > 0.0),
            line: Vec::new(),
            overlong: false,
            out_seconds: None,
        }
    }

    /// Consumes a chunk of stdout, which may split lines anywhere, and returns one event per
    /// completed block.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Progress> {
        let mut events = Vec::new();
        for &byte in bytes {
            if byte == b'\n' {
                if !self.overlong
                    && let Some(event) = self.line_done()
                {
                    events.push(event);
                }
                self.line.clear();
                self.overlong = false;
            } else if self.line.len() < MAX_PROGRESS_LINE {
                self.line.push(byte);
            } else {
                self.overlong = true;
            }
        }
        events
    }

    fn line_done(&mut self) -> Option<Progress> {
        let line = std::str::from_utf8(&self.line).ok()?.trim_end_matches('\r');
        let (key, value) = line.split_once('=')?;
        match key.trim() {
            // Despite its name, `out_time_ms` is also in microseconds.
            "out_time_us" | "out_time_ms" => {
                if let Ok(micros) = value.trim().parse::<i64>() {
                    self.out_seconds = Some(micros.max(0) as f64 / 1_000_000.0);
                }
                None
            }
            "progress" => {
                let done = value.trim() == "end";
                let fraction = match (self.out_seconds, self.duration) {
                    (_, Some(_)) if done => Some(1.0),
                    (Some(out), Some(total)) => Some((out / total).clamp(0.0, 1.0)),
                    _ => None,
                };
                Some(Progress {
                    out_seconds: self.out_seconds,
                    fraction,
                    done,
                })
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ValidationError {
    /// The output must hold exactly one stream, and it must be audio.
    UnexpectedStreams {
        count: usize,
    },
    WrongCodec {
        expected: String,
        found: Option<String>,
    },
    WrongChannels {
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
        match self {
            Self::UnexpectedStreams { count } => {
                write!(f, "it has {count} streams instead of one audio track.")
            }
            Self::WrongCodec { expected, found } => write!(
                f,
                "its audio is {} instead of {expected}.",
                found.as_deref().unwrap_or("unknown")
            ),
            Self::WrongChannels { expected, found } => match found {
                Some(found) => write!(f, "it has {found} channels instead of {expected}."),
                None => write!(f, "its channel count is unknown instead of {expected}."),
            },
            Self::MissingDuration => f.write_str("its length is unknown."),
            Self::DurationMismatch { expected, found } => write!(
                f,
                "it is {found:.2} s long instead of about {expected:.2} s."
            ),
        }
    }
}

impl std::error::Error for ValidationError {}

/// How far the output's length may differ from the source: half a second, or 1% for long
/// files. MP3 encoding adds a few dozen milliseconds of padding.
pub fn duration_tolerance(expected: f64) -> f64 {
    (expected * 0.01).max(0.5)
}

/// Checks the FFprobe details of a finished output against the source track.
/// `expected_seconds` is the source track's duration, or the file's when the track has none
/// (see [`expected_duration`]). The output must always report a positive length.
pub fn validate_output(
    preset: Preset,
    source: &StreamInfo,
    expected_seconds: Option<f64>,
    output: &MediaInfo,
) -> Result<(), ValidationError> {
    let [stream] = output.streams.as_slice() else {
        return Err(ValidationError::UnexpectedStreams {
            count: output.streams.len(),
        });
    };
    if stream.kind != StreamKind::Audio {
        return Err(ValidationError::UnexpectedStreams { count: 1 });
    }
    let expected_codec = preset.output_codec(source);
    if stream.codec.as_deref() != Some(expected_codec) {
        return Err(ValidationError::WrongCodec {
            expected: expected_codec.to_string(),
            found: stream.codec.clone(),
        });
    }
    if let Some(channels) = source.channels {
        let expected = preset.output_channels(channels);
        if stream.channels != Some(expected) {
            return Err(ValidationError::WrongChannels {
                expected,
                found: stream.channels,
            });
        }
    }
    let found = positive(stream.duration_seconds)
        .or(positive(output.duration_seconds))
        .ok_or(ValidationError::MissingDuration)?;
    if let Some(expected) = positive(expected_seconds) {
        // Written so that a NaN difference fails the check instead of passing it.
        let within = (found - expected).abs() <= duration_tolerance(expected);
        if !within {
            return Err(ValidationError::DurationMismatch { expected, found });
        }
    }
    Ok(())
}

/// A duration that is finite and above zero; anything else counts as unknown.
fn positive(seconds: Option<f64>) -> Option<f64> {
    seconds.filter(|s| s.is_finite() && *s > 0.0)
}

/// The duration to expect for `track`: its own, or the file's when FFprobe gave none.
/// Zero, negative and non-finite values count as unknown.
pub fn expected_duration(info: &MediaInfo, track: &StreamInfo) -> Option<f64> {
    positive(track.duration_seconds).or(positive(info.duration_seconds))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_probe::parse_probe_output;
    use std::path::PathBuf;

    fn stream(index: u32, kind: StreamKind, codec: &str, channels: Option<u32>) -> StreamInfo {
        StreamInfo {
            index,
            kind,
            codec: Some(codec.into()),
            channels,
            language: None,
            duration_seconds: Some(1.0),
            tagged_duration_seconds: None,
            details: Default::default(),
            labels: Default::default(),
        }
    }

    fn media(streams: Vec<StreamInfo>) -> MediaInfo {
        MediaInfo {
            container: "mov,mp4,m4a,3gp,3g2,mj2".into(),
            duration_seconds: Some(1.0),
            streams,
        }
    }

    fn two_tracks() -> MediaInfo {
        media(vec![
            stream(0, StreamKind::Video, "mpeg4", None),
            stream(1, StreamKind::Audio, "aac", Some(1)),
            stream(2, StreamKind::Audio, "mp3", Some(2)),
        ])
    }

    #[test]
    fn chooses_the_only_or_the_requested_track() {
        let one = media(vec![
            stream(0, StreamKind::Video, "mpeg4", None),
            stream(1, StreamKind::Audio, "aac", Some(2)),
        ]);
        assert_eq!(choose_track(&one, None).unwrap().index, 1);
        let two = two_tracks();
        assert_eq!(choose_track(&two, None), Err(PlanError::TrackRequired));
        assert_eq!(choose_track(&two, Some(2)).unwrap().index, 2);
        assert_eq!(
            choose_track(&two, Some(0)),
            Err(PlanError::NotAnAudioTrack(0))
        );
        assert_eq!(
            choose_track(&two, Some(9)),
            Err(PlanError::NotAnAudioTrack(9))
        );
        let silent = media(vec![stream(0, StreamKind::Video, "mpeg4", None)]);
        assert_eq!(choose_track(&silent, None), Err(PlanError::NoAudio));
    }

    #[test]
    fn m4a_accepts_only_aac() {
        let two = two_tracks();
        assert_eq!(check_compatible(Preset::M4aCopy, &two.streams[1]), Ok(()));
        assert_eq!(
            check_compatible(Preset::M4aCopy, &two.streams[2]),
            Err(PlanError::NotAac {
                codec: Some("mp3".into())
            })
        );
        assert_eq!(check_compatible(Preset::Mp3, &two.streams[2]), Ok(()));
        // Re-encoding presets take any audio codec.
        assert_eq!(check_compatible(Preset::M4aSmall, &two.streams[2]), Ok(()));
        assert_eq!(check_compatible(Preset::Mp3Small, &two.streams[2]), Ok(()));
    }

    #[test]
    fn keep_original_copies_what_a_file_can_hold_and_converts_the_rest() {
        let keep = |codec: &str| {
            resolve(
                Preset::Original,
                &stream(1, StreamKind::Audio, codec, Some(2)),
            )
            .unwrap()
        };
        let copied = |preset| Resolved {
            preset,
            converted_from: None,
        };
        assert_eq!(keep("aac"), copied(Preset::M4aCopy));
        assert_eq!(keep("mp3"), copied(Preset::Mp3Copy));
        assert_eq!(keep("flac"), copied(Preset::FlacCopy));
        assert_eq!(keep("alac"), copied(Preset::AlacCopy));
        for codec in [
            "pcm_s16le",
            "pcm_s24le",
            "pcm_f32le",
            "pcm_mulaw",
            "adpcm_ms",
        ] {
            assert_eq!(keep(codec), copied(Preset::WavCopy), "{codec}");
        }
        let converted = |preset, codec: &str| Resolved {
            preset,
            converted_from: Some(codec.into()),
        };
        // Lossless audio stays lossless; the rest becomes MP3.
        for codec in ["pcm_s16be", "pcm_f64be"] {
            assert_eq!(keep(codec), converted(Preset::Flac, codec));
        }
        for codec in ["ac3", "eac3", "opus", "vorbis"] {
            assert_eq!(keep(codec), converted(Preset::Mp3, codec));
        }
        let unknown = StreamInfo {
            codec: None,
            ..stream(1, StreamKind::Audio, "aac", Some(2))
        };
        assert_eq!(
            resolve(Preset::Original, &unknown),
            Ok(converted(Preset::Mp3, "unknown"))
        );
        // Every other preset is made as chosen, and still checked.
        let opus = stream(1, StreamKind::Audio, "opus", Some(2));
        assert_eq!(resolve(Preset::Flac, &opus), Ok(copied(Preset::Flac)));
        assert!(matches!(
            resolve(Preset::M4aCopy, &opus),
            Err(PlanError::NotAac { .. })
        ));

        // The copies' arguments, and "Keep original" itself never reaches FFmpeg.
        let input = PathBuf::from(r"C:\Media\clip.mp4");
        let output = PathBuf::from(r"C:\Media\.convertit-1-0.part");
        assert_eq!(
            ffmpeg_args(Preset::Original, &input, 1, &output),
            Err(PlanError::Unresolved)
        );
        assert_eq!(encode_args(Preset::Mp3Copy), ["-c:a", "copy", "-f", "mp3"]);
        assert_eq!(
            encode_args(Preset::FlacCopy),
            ["-c:a", "copy", "-f", "flac"]
        );
        assert_eq!(
            encode_args(Preset::WavCopy),
            ["-c:a", "copy", "-rf64", "auto", "-f", "wav"]
        );
        assert_eq!(
            encode_args(Preset::AlacCopy),
            ["-c:a", "copy", "-f", "ipod"]
        );
        assert_eq!(Preset::AlacCopy.extension(), Some("m4a"));
        assert_eq!(Preset::Original.extension(), None);
        assert!(Preset::Original.copies() && Preset::WavCopy.copies());
        assert!(!Preset::Flac.copies());
        // The page can ask for "Keep original", but never for a copy by name.
        assert_eq!(
            serde_json::from_value::<Preset>(serde_json::json!("original")).unwrap(),
            Preset::Original
        );
        assert!(serde_json::from_value::<Preset>(serde_json::json!("wavCopy")).is_err());
    }

    #[test]
    fn copies_keep_the_source_codec_and_channels() {
        let pcm = stream(1, StreamKind::Audio, "pcm_s24le", Some(6));
        assert_eq!(
            validate_output(
                Preset::WavCopy,
                &pcm,
                Some(1.0),
                &output("pcm_s24le", 6, 1.0)
            ),
            Ok(())
        );
        assert!(matches!(
            validate_output(
                Preset::WavCopy,
                &pcm,
                Some(1.0),
                &output("pcm_s16le", 6, 1.0)
            ),
            Err(ValidationError::WrongCodec { .. })
        ));
        let mp3 = stream(1, StreamKind::Audio, "mp3", Some(2));
        assert_eq!(
            validate_output(Preset::Mp3Copy, &mp3, Some(1.0), &output("mp3", 2, 1.0)),
            Ok(())
        );
        let flac = stream(1, StreamKind::Audio, "flac", Some(6));
        assert!(matches!(
            validate_output(Preset::FlacCopy, &flac, Some(1.0), &output("flac", 2, 1.0)),
            Err(ValidationError::WrongChannels { expected: 6, .. })
        ));
    }

    #[test]
    fn builds_fixed_file_only_arguments() {
        let input = PathBuf::from(r"C:\Media\-two aac ü 音.mp4");
        let output = PathBuf::from(r"\\?\C:\Media\.convertit-1-0.part");
        let args = ffmpeg_args(Preset::Mp3, &input, 2, &output).unwrap();
        let text: Vec<_> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let at = |flag: &str| text.iter().position(|a| a == flag).unwrap();
        assert_eq!(text[at("-i") + 1], r"file:C:\Media\-two aac ü 音.mp4");
        assert_eq!(text[at("-map") + 1], "0:2");
        assert_eq!(text[at("-c:a") + 1], "libmp3lame");
        assert_eq!(text[at("-f") + 1], "mp3");
        assert_eq!(text[at("-protocol_whitelist") + 1], "file");
        assert_eq!(text[at("-progress") + 1], "pipe:1");
        assert!(text.contains(&"-nostdin".to_string()));
        assert_eq!(text[text.len() - 2], "-y");
        assert_eq!(
            text.last().unwrap(),
            r"file:\\?\C:\Media\.convertit-1-0.part"
        );

        let copy = ffmpeg_args(Preset::M4aCopy, &input, 1, &output).unwrap();
        let text: Vec<_> = copy
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(text.windows(2).any(|w| w == ["-c:a", "copy"]));
        assert!(text.windows(2).any(|w| w == ["-f", "ipod"]));

        // The smaller presets re-encode at a lower, fixed quality.
        let codec = |preset| -> Vec<String> {
            let args = ffmpeg_args(preset, &input, 1, &output).unwrap();
            let text: Vec<_> = args
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            let from = text.iter().position(|a| a == "-c:a").unwrap();
            text[from..text.len() - 2].to_vec()
        };
        assert_eq!(
            codec(Preset::Mp3Small),
            ["-c:a", "libmp3lame", "-q:a", "6", "-f", "mp3"]
        );
        assert_eq!(
            codec(Preset::M4aSmall),
            ["-c:a", "aac", "-b:a", "128k", "-f", "ipod"]
        );
        assert_eq!(Preset::M4aSmall.extension(), Some("m4a"));
        // WAV and FLAC keep the source's rate and channels; WAV is always 16-bit.
        assert_eq!(
            codec(Preset::Wav),
            ["-c:a", "pcm_s16le", "-rf64", "auto", "-f", "wav"]
        );
        assert_eq!(codec(Preset::Flac), ["-c:a", "flac", "-f", "flac"]);
        assert_eq!(Preset::Wav.extension(), Some("wav"));
        assert_eq!(Preset::Flac.extension(), Some("flac"));
        assert_eq!(
            serde_json::to_value(Preset::Flac).unwrap(),
            serde_json::json!("flac")
        );
        assert_eq!(
            serde_json::to_value(Preset::Mp3Small).unwrap(),
            serde_json::json!("mp3Small")
        );

        assert_eq!(
            ffmpeg_args(Preset::Mp3, Path::new("in.mp4"), 1, &output),
            Err(PlanError::RelativePath)
        );
        assert_eq!(
            ffmpeg_args(Preset::Mp3, &input, 1, Path::new("out.part")),
            Err(PlanError::RelativePath)
        );
    }

    #[test]
    fn parses_progress_blocks_split_anywhere() {
        let output = b"frame=0\nout_time_us=250000\nprogress=continue\nout_time_ms=1000000\r\nprogress=end\n";
        for split in 0..output.len() {
            let mut parser = ProgressParser::new(Some(2.0));
            let mut events = parser.feed(&output[..split]);
            events.extend(parser.feed(&output[split..]));
            assert_eq!(
                events,
                [
                    Progress {
                        out_seconds: Some(0.25),
                        fraction: Some(0.125),
                        done: false
                    },
                    Progress {
                        out_seconds: Some(1.0),
                        fraction: Some(1.0),
                        done: true
                    },
                ],
                "split at {split}"
            );
        }
    }

    #[test]
    fn unknown_values_give_indeterminate_progress() {
        let mut parser = ProgressParser::new(None);
        let events = parser.feed(b"out_time_us=N/A\nprogress=continue\n");
        assert_eq!(
            events,
            [Progress {
                out_seconds: None,
                fraction: None,
                done: false
            }]
        );
        let mut parser = ProgressParser::new(Some(1.0));
        let events = parser
            .feed(b"out_time_us=-5\nprogress=continue\nout_time_us=9000000\nprogress=continue\n");
        assert_eq!(events[0].fraction, Some(0.0));
        assert_eq!(events[1].fraction, Some(1.0));
    }

    #[test]
    fn overlong_lines_are_skipped_without_growing() {
        let mut parser = ProgressParser::new(Some(1.0));
        let mut noise = vec![b'x'; MAX_PROGRESS_LINE * 4];
        noise.extend_from_slice(b"=1\nprogress=continue\n");
        let events = parser.feed(&noise);
        assert_eq!(events.len(), 1);
        assert!(parser.line.capacity() <= MAX_PROGRESS_LINE * 2);
    }

    fn output(codec: &str, channels: u32, seconds: f64) -> MediaInfo {
        let mut out = stream(0, StreamKind::Audio, codec, Some(channels));
        out.duration_seconds = Some(seconds);
        MediaInfo {
            container: "mp3".into(),
            duration_seconds: Some(seconds),
            streams: vec![out],
        }
    }

    #[test]
    fn validates_codec_channels_and_duration() {
        let source = stream(1, StreamKind::Audio, "aac", Some(2));
        assert_eq!(
            validate_output(Preset::Mp3, &source, Some(1.0), &output("mp3", 2, 1.03)),
            Ok(())
        );
        assert_eq!(
            validate_output(Preset::M4aCopy, &source, Some(1.0), &output("aac", 2, 1.0)),
            Ok(())
        );
        assert!(matches!(
            validate_output(Preset::Mp3, &source, Some(1.0), &output("aac", 2, 1.0)),
            Err(ValidationError::WrongCodec { .. })
        ));
        assert!(matches!(
            validate_output(Preset::Mp3, &source, Some(1.0), &output("mp3", 1, 1.0)),
            Err(ValidationError::WrongChannels { .. })
        ));
        assert!(matches!(
            validate_output(Preset::Mp3, &source, Some(1.0), &output("mp3", 2, 2.0)),
            Err(ValidationError::DurationMismatch { .. })
        ));
        assert_eq!(
            validate_output(Preset::Mp3, &source, None, &output("mp3", 2, 9.0)),
            Ok(())
        );
        // M4A must be AAC whatever the source claims.
        let unknown = StreamInfo {
            codec: None,
            ..source.clone()
        };
        assert!(matches!(
            validate_output(Preset::M4aCopy, &unknown, Some(1.0), &output("mp3", 2, 1.0)),
            Err(ValidationError::WrongCodec { .. })
        ));
        let mut two = output("mp3", 2, 1.0);
        two.streams.push(stream(1, StreamKind::Video, "png", None));
        assert_eq!(
            validate_output(Preset::Mp3, &source, Some(1.0), &two),
            Err(ValidationError::UnexpectedStreams { count: 2 })
        );
        let mut video = output("mp3", 2, 1.0);
        video.streams[0].kind = StreamKind::Video;
        assert_eq!(
            validate_output(Preset::Mp3, &source, Some(1.0), &video),
            Err(ValidationError::UnexpectedStreams { count: 1 })
        );
    }

    #[test]
    fn mp3_expects_wide_sources_downmixed_to_stereo() {
        let surround = stream(1, StreamKind::Audio, "aac", Some(6));
        assert_eq!(
            validate_output(Preset::Mp3, &surround, Some(1.0), &output("mp3", 2, 1.0)),
            Ok(())
        );
        let mono = stream(1, StreamKind::Audio, "aac", Some(1));
        assert_eq!(
            validate_output(Preset::Mp3, &mono, Some(1.0), &output("mp3", 1, 1.0)),
            Ok(())
        );
        // Copying keeps every channel.
        assert!(matches!(
            validate_output(
                Preset::M4aCopy,
                &surround,
                Some(1.0),
                &output("aac", 2, 1.0)
            ),
            Err(ValidationError::WrongChannels { expected: 6, .. })
        ));
        // WAV and FLAC keep every channel too, in their own codec.
        assert_eq!(
            validate_output(
                Preset::Wav,
                &surround,
                Some(1.0),
                &output("pcm_s16le", 6, 1.0)
            ),
            Ok(())
        );
        assert_eq!(
            validate_output(Preset::Flac, &surround, Some(1.0), &output("flac", 6, 1.0)),
            Ok(())
        );
        assert!(matches!(
            validate_output(Preset::Flac, &surround, Some(1.0), &output("flac", 2, 1.0)),
            Err(ValidationError::WrongChannels { expected: 6, .. })
        ));
        assert!(matches!(
            validate_output(Preset::Wav, &surround, Some(1.0), &output("flac", 6, 1.0)),
            Err(ValidationError::WrongCodec { .. })
        ));
    }

    #[test]
    fn empty_or_unmeasurable_outputs_fail() {
        let source = stream(1, StreamKind::Audio, "aac", Some(2));
        // A 0.3 s clip whose output is empty.
        assert!(matches!(
            validate_output(Preset::Mp3, &source, Some(0.3), &output("mp3", 2, 0.0)),
            Err(ValidationError::MissingDuration)
        ));
        for bad in [f64::NAN, f64::INFINITY] {
            assert!(matches!(
                validate_output(Preset::Mp3, &source, Some(1.0), &output("mp3", 2, bad)),
                Err(ValidationError::MissingDuration)
            ));
        }
        let mut unmeasured = output("mp3", 2, 1.0);
        unmeasured.streams[0].duration_seconds = None;
        unmeasured.duration_seconds = None;
        assert_eq!(
            validate_output(Preset::Mp3, &source, None, &unmeasured),
            Err(ValidationError::MissingDuration)
        );
        // A short clip with a real output passes.
        assert_eq!(
            validate_output(Preset::Mp3, &source, Some(0.3), &output("mp3", 2, 0.33)),
            Ok(())
        );
    }

    #[test]
    fn zero_stream_durations_fall_back_to_the_file() {
        let mut info = two_tracks();
        info.duration_seconds = Some(12.0);
        info.streams[1].duration_seconds = Some(0.0);
        assert_eq!(expected_duration(&info, &info.streams[1]), Some(12.0));
        info.duration_seconds = Some(f64::NAN);
        assert_eq!(expected_duration(&info, &info.streams[1]), None);
    }

    #[test]
    fn tolerance_scales_for_long_files() {
        assert_eq!(duration_tolerance(1.0), 0.5);
        assert_eq!(duration_tolerance(3600.0), 36.0);
    }

    /// Removes a folder this test created, even if the test fails.
    struct OwnedDir(PathBuf);

    impl Drop for OwnedDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Converts the generated corpus with the real development engine when
    /// `CONVERTIT_ENGINE_DIR` and `CONVERTIT_MP4_CORPUS` are set; skipped otherwise.
    /// FFmpeg writes into a file reserved by `output_file`, exactly as a job will, and the
    /// result is probed under its temporary name, validated and published. The source hash
    /// is checked afterwards.
    #[cfg(windows)]
    #[test]
    fn converts_the_corpus_with_the_dev_engine() {
        use crate::output_file::ReservedOutput;
        use std::sync::atomic::{AtomicU32, Ordering};

        let (Some(engine), Some(corpus)) = (
            std::env::var_os("CONVERTIT_ENGINE_DIR"),
            std::env::var_os("CONVERTIT_MP4_CORPUS"),
        ) else {
            eprintln!("skipped: CONVERTIT_ENGINE_DIR and CONVERTIT_MP4_CORPUS are not set");
            return;
        };
        let engine = PathBuf::from(engine);
        let source = PathBuf::from(corpus).join("two aac tracks ü 音.mp4");
        let before = std::fs::read(&source).unwrap();
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let out_dir = OwnedDir(std::env::temp_dir().join(format!(
            "convertit-convert-test-{}-{}-ü",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )));
        std::fs::create_dir(&out_dir.0).unwrap();
        let probe = |path: &Path| {
            let out = std::process::Command::new(engine.join("ffprobe.exe"))
                .args(crate::media_probe::probe_args(path).unwrap())
                .output()
                .unwrap();
            parse_probe_output(&out.stdout).unwrap()
        };
        let info = probe(&source);
        for (preset, track) in [(Preset::Mp3, 2), (Preset::M4aCopy, 1)] {
            let chosen = choose_track(&info, Some(track)).unwrap();
            check_compatible(preset, chosen).unwrap();
            let mut reserved = ReservedOutput::create(&out_dir.0).unwrap();
            reserved.keep().unwrap();
            let run = std::process::Command::new(engine.join("ffmpeg.exe"))
                .args(ffmpeg_args(preset, &source, track, reserved.temp_path()).unwrap())
                .output()
                .unwrap();
            assert!(
                run.status.success(),
                "{}",
                String::from_utf8_lossy(&run.stderr)
            );
            let expected = expected_duration(&info, chosen);
            let events = ProgressParser::new(expected).feed(&run.stdout);
            assert!(
                events
                    .last()
                    .is_some_and(|p| p.done && p.fraction == Some(1.0))
            );
            let result = probe(reserved.temp_path());
            validate_output(preset, chosen, expected, &result).unwrap();
            let target = out_dir
                .0
                .join(format!("out.{}", preset.extension().unwrap()));
            let published = reserved.publish_first_free([target.clone()]).unwrap();
            assert_eq!(published, target);
        }
        assert_eq!(std::fs::read(&source).unwrap(), before);
        let names: Vec<_> = std::fs::read_dir(&out_dir.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            names.len(),
            2,
            "only the two published outputs remain: {names:?}"
        );
    }
}
