//! Plans burning subtitles into a video (#132, docs/architecture/subtitles.md section 8).
//!
//! A burn-in is a video conversion by the rules of `video_convert`, with one more step for
//! the picture: a text track, or an external `.srt` or `.ass` file, is drawn by FFmpeg's
//! `subtitles` filter after scaling, so the text is sharp at the output size; a picture
//! track is laid over the stored picture before scaling. Everything here is pure; the job
//! decodes an external file, runs FFmpeg and checks the result.

// The burn-in job uses this module in a later PR.
#![cfg_attr(not(test), allow(dead_code))]

use std::fmt;
use std::path::Path;

use crate::filter_escape::filter_path;
use crate::media_probe::{MediaInfo, StreamKind};
use crate::subtitle_extract::{TrackKind, subtitle_tracks};
use crate::video_convert::{self, Picture, PlanError, VideoPlan, VideoPreset};

/// The subtitles the user chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BurnSource {
    /// A subtitle stream of the video, by its index.
    Track(u32),
    /// An external `.srt` or `.ass` file, which the job reads into a UTF-8 copy.
    File,
}

/// How the chosen subtitles reach the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Burned {
    /// Drawn by the `subtitles` filter: from the video's own subtitle stream number
    /// `ordinal` among its subtitle streams, as the filter counts them, or from the UTF-8
    /// copy of an external file when `None`.
    Text { ordinal: Option<u32> },
    /// A picture track, stream `index`, overlaid.
    Picture { index: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BurnPlan {
    /// The conversion. Its `dropped` list leaves out the burned track.
    pub video: VideoPlan,
    pub subtitles: Burned,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BurnError {
    Video(PlanError),
    NoSuchTrack(u32),
    /// Neither text nor pictures this engine reads, such as closed captions; the codec or
    /// tag names it.
    Unreadable(String),
    /// A picture track on a video whose display matrix turns it.
    TurnedPicture,
    /// The subtitles' path is not Unicode, so it cannot be written into the filter.
    UnusablePath,
    NoFile,
}

impl fmt::Display for BurnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Video(error) => error.fmt(f),
            Self::NoSuchTrack(index) => write!(f, "This file has no subtitle track {index}."),
            Self::Unreadable(name) => write!(
                f,
                "Convertit cannot read this subtitle track ({}).",
                name.to_uppercase()
            ),
            Self::TurnedPicture => f.write_str(
                "This subtitle track is made of pictures laid out for the video as it is \
                 stored, but the video is shown turned, so they cannot be burned in. Choose \
                 a text track or a subtitle file.",
            ),
            Self::UnusablePath => {
                f.write_str("The subtitles' file path has characters FFmpeg cannot be given.")
            }
            Self::NoFile => f.write_str("Choose a subtitle file to burn in."),
        }
    }
}

impl std::error::Error for BurnError {}

/// Plans burning `source` into `info`'s video with `preset`. `source_bytes` is as for
/// `video_convert::plan`.
pub fn plan_burn(
    info: &MediaInfo,
    preset: VideoPreset,
    source_bytes: Option<u64>,
    source: BurnSource,
) -> Result<BurnPlan, BurnError> {
    let mut video = video_convert::plan(info, preset, source_bytes).map_err(BurnError::Video)?;
    let BurnSource::Track(index) = source else {
        return Ok(BurnPlan {
            video,
            subtitles: Burned::Text { ordinal: None },
        });
    };
    let track = subtitle_tracks(info)
        .into_iter()
        .find(|track| track.index == index)
        .ok_or(BurnError::NoSuchTrack(index))?;
    let subtitles = match track.kind {
        TrackKind::Text { .. } => Burned::Text {
            ordinal: Some(subtitle_ordinal(info, index)),
        },
        TrackKind::Picture => {
            let stream = info
                .streams
                .iter()
                .find(|stream| stream.index == video.video)
                .ok_or(BurnError::Video(PlanError::NoVideo))?;
            if video_convert::turned(stream).map_err(BurnError::Video)? {
                return Err(BurnError::TurnedPicture);
            }
            Burned::Picture { index }
        }
        TrackKind::Unreadable => {
            return Err(BurnError::Unreadable(
                track
                    .codec
                    .or(track.codec_tag)
                    .unwrap_or_else(|| "unknown".into()),
            ));
        }
    };
    video.dropped.retain(|dropped| dropped.index != index);
    Ok(BurnPlan { video, subtitles })
}

/// The `subtitles` filter's `si` for stream `index`: how many subtitle streams come before
/// it, since the filter counts only those.
fn subtitle_ordinal(info: &MediaInfo, index: u32) -> u32 {
    let before = info
        .streams
        .iter()
        .filter(|stream| stream.kind == StreamKind::Subtitle && stream.index < index)
        .count();
    u32::try_from(before).unwrap_or(u32::MAX)
}

/// What is done to the picture. `video` is the source video, which holds a chosen track;
/// `text_file` is the UTF-8 copy of an external file, which a `File` plan needs.
pub fn picture(
    plan: &BurnPlan,
    video: &Path,
    text_file: Option<&Path>,
) -> Result<Picture, BurnError> {
    match plan.subtitles {
        Burned::Text { ordinal } => {
            let path = match ordinal {
                Some(_) => video,
                None => text_file.ok_or(BurnError::NoFile)?,
            };
            // `file:` keeps a path from being read as another protocol's address.
            let mut prefixed = std::ffi::OsString::from("file:");
            prefixed.push(path.as_os_str());
            let path = filter_path(Path::new(&prefixed)).ok_or(BurnError::UnusablePath)?;
            let stream = ordinal.map(|n| format!(":si={n}")).unwrap_or_default();
            Ok(Picture::ScaledThen(format!(
                "subtitles=filename={path}{stream}"
            )))
        }
        Burned::Picture { index } => Ok(Picture::Overlaid { subtitles: index }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_probe::{StreamDetails, StreamInfo, StreamLabels};
    use crate::video_convert::Quality;

    const PRESET: VideoPreset = VideoPreset {
        video: Quality::Balanced,
        max_size: None,
    };

    fn stream(index: u32, kind: StreamKind, codec: &str) -> StreamInfo {
        StreamInfo {
            index,
            kind,
            codec: Some(codec.into()),
            channels: None,
            language: None,
            duration_seconds: None,
            tagged_duration_seconds: None,
            details: StreamDetails::default(),
            labels: StreamLabels::default(),
        }
    }

    fn video(side_data: &str) -> StreamInfo {
        let mut video = stream(0, StreamKind::Video, "h264");
        video.details.width = Some(1920);
        video.details.height = Some(1080);
        video.details.side_data = Some(side_data.into());
        video
    }

    /// A film with audio, a data stream, then SubRip, PGS, closed captions and ASS.
    fn film(side_data: &str) -> MediaInfo {
        let mut wvtt = stream(7, StreamKind::Data, "none");
        wvtt.codec = None;
        wvtt.labels.codec_tag = Some("wvtt".into());
        MediaInfo {
            container: "matroska,webm".into(),
            duration_seconds: Some(60.0),
            streams: vec![
                video(side_data),
                stream(1, StreamKind::Audio, "aac"),
                stream(2, StreamKind::Data, "bin_data"),
                stream(3, StreamKind::Subtitle, "subrip"),
                stream(4, StreamKind::Subtitle, "hdmv_pgs_subtitle"),
                stream(5, StreamKind::Subtitle, "eia_608"),
                stream(6, StreamKind::Subtitle, "ass"),
                wvtt,
            ],
        }
    }

    fn dropped(plan: &BurnPlan) -> Vec<u32> {
        plan.video.dropped.iter().map(|d| d.index).collect()
    }

    #[test]
    fn text_tracks_are_counted_among_subtitle_streams_only() {
        let info = film("");
        let srt = plan_burn(&info, PRESET, None, BurnSource::Track(3)).unwrap();
        assert_eq!(srt.subtitles, Burned::Text { ordinal: Some(0) });
        let ass = plan_burn(&info, PRESET, None, BurnSource::Track(6)).unwrap();
        assert_eq!(ass.subtitles, Burned::Text { ordinal: Some(3) });
        // The burned track is not reported as left out; the others are.
        assert_eq!(dropped(&ass), [2, 3, 4, 5, 7]);
        let file = plan_burn(&info, PRESET, None, BurnSource::File).unwrap();
        assert_eq!(file.subtitles, Burned::Text { ordinal: None });
        assert_eq!(dropped(&file), [2, 3, 4, 5, 6, 7]);
    }

    #[test]
    fn picture_tracks_are_overlaid_unless_the_video_is_turned() {
        let pgs = plan_burn(&film(""), PRESET, None, BurnSource::Track(4)).unwrap();
        assert_eq!(pgs.subtitles, Burned::Picture { index: 4 });
        for turn in [90, 180, -90] {
            let side_data = format!(r#"[{{"rotation":{turn}}}]"#);
            assert_eq!(
                plan_burn(&film(&side_data), PRESET, None, BurnSource::Track(4)),
                Err(BurnError::TurnedPicture),
                "{turn}"
            );
            // A text track is drawn on the upright picture, so it is fine.
            assert!(plan_burn(&film(&side_data), PRESET, None, BurnSource::Track(3)).is_ok());
        }
        // FFprobe's own output: a flip alone is reported as rotation 0 (and a mirror as
        // -180), but its matrix is not the identity.
        let matrix = |numbers: &str| {
            let lines: Vec<String> = numbers
                .split(';')
                .enumerate()
                .map(|(n, row)| format!("0000000{n}: {row}"))
                .collect();
            format!(
                r#"[{{"side_data_type":"Display Matrix","displaymatrix":"\n{}\n","rotation":0}}]"#,
                lines.join("\\n")
            )
        };
        let flipped = matrix("65536 0 0;0 -65536 0;0 0 1073741824");
        assert_eq!(
            plan_burn(&film(&flipped), PRESET, None, BurnSource::Track(4)),
            Err(BurnError::TurnedPicture)
        );
        let upright = matrix("65536 0 0;0 65536 0;0 0 1073741824");
        for side_data in [upright.as_str(), r#"[{"rotation":360}]"#, "[]"] {
            assert!(
                plan_burn(&film(side_data), PRESET, None, BurnSource::Track(4)).is_ok(),
                "{side_data}"
            );
        }
        let unreadable = r#"[{"side_data_type":"Display Matrix","displaymatrix":"0: x"}]"#;
        assert!(plan_burn(&film(unreadable), PRESET, None, BurnSource::Track(4)).is_err());
    }

    #[test]
    fn other_choices_are_refused_with_a_reason() {
        let info = film("");
        assert_eq!(
            plan_burn(&info, PRESET, None, BurnSource::Track(5)),
            Err(BurnError::Unreadable("eia_608".into()))
        );
        assert_eq!(
            plan_burn(&info, PRESET, None, BurnSource::Track(7)),
            Err(BurnError::Unreadable("wvtt".into()))
        );
        for index in [1, 2, 42] {
            assert_eq!(
                plan_burn(&info, PRESET, None, BurnSource::Track(index)),
                Err(BurnError::NoSuchTrack(index))
            );
        }
        let mut audio_only = film("");
        audio_only.streams.remove(0);
        assert_eq!(
            plan_burn(&audio_only, PRESET, None, BurnSource::File),
            Err(BurnError::Video(PlanError::NoVideo))
        );
        assert!(
            BurnError::TurnedPicture
                .to_string()
                .contains("Choose a text track")
        );
    }

    #[test]
    fn builds_the_filter_for_each_kind() {
        let info = film("");
        let video = Path::new(r"C:\Films\Director's cut, [v2].mkv");
        let srt = plan_burn(&info, PRESET, None, BurnSource::Track(6)).unwrap();
        assert_eq!(
            picture(&srt, video, None),
            Ok(Picture::ScaledThen(
                r"subtitles=filename=file\\:C\\:\\\\Films\\\\Director\\\'s cut\, \[v2\].mkv:si=3"
                    .into()
            ))
        );
        let file = plan_burn(&info, PRESET, None, BurnSource::File).unwrap();
        let copy = Path::new(r"C:\Films\copy.tmp");
        assert_eq!(
            picture(&file, video, Some(copy)),
            Ok(Picture::ScaledThen(
                r"subtitles=filename=file\\:C\\:\\\\Films\\\\copy.tmp".into()
            ))
        );
        assert_eq!(picture(&file, video, None), Err(BurnError::NoFile));
        let pgs = plan_burn(&info, PRESET, None, BurnSource::Track(4)).unwrap();
        assert_eq!(
            picture(&pgs, video, None),
            Ok(Picture::Overlaid { subtitles: 4 })
        );
    }

    #[test]
    fn the_arguments_carry_the_filter() {
        // video_convert's tests pin the plain conversion's arguments; each kind of burn-in
        // changes only the picture's part of them.
        let info = film("");
        let plan = plan_burn(&info, PRESET, None, BurnSource::Track(4)).unwrap();
        let args = |picture: &Picture| -> Vec<String> {
            let input = Path::new(r"C:\in.mkv");
            let output = Path::new(r"C:\out.tmp");
            video_convert::ffmpeg_args_with(&plan.video, input, output, picture)
                .unwrap()
                .into_iter()
                .map(|arg| arg.into_string().unwrap())
                .collect()
        };
        let plain = args(&Picture::Scaled);
        let video = plain.iter().position(|a| a == "0:0").unwrap() - 1;
        let filter = plain.iter().position(|a| a == "-vf").unwrap();
        assert_eq!(plain[video], "-map");
        assert_eq!(plain[filter + 1], "scale=1920:1080");

        let mut drawn = plain.clone();
        drawn[filter + 1] = "scale=1920:1080,subtitles=filename=x".into();
        assert_eq!(
            args(&Picture::ScaledThen("subtitles=filename=x".into())),
            drawn
        );

        let mut overlaid = plain.clone();
        overlaid.drain(filter..filter + 2);
        overlaid.splice(
            video..video + 2,
            [
                "-filter_complex",
                "[0:0][0:4]overlay=eof_action=pass,scale=1920:1080[video]",
                "-map",
                "[video]",
            ]
            .map(String::from),
        );
        assert_eq!(args(&Picture::Overlaid { subtitles: 4 }), overlaid);
    }
}
