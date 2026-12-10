//! Inspects chosen media files with the verified FFprobe engine (#14).
//!
//! Each file is probed with the fixed argument vector from `media_probe`, through the bounded
//! runner in `engine_process`. A failure is reported for that file only; the other files'
//! results stand. Nothing here writes to disk, and the source files are only read by FFprobe.

use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;

use crate::engine_locator::{self, Engine};
use crate::engine_process::{self, Limits, NoWatch, RunError, Watch};
use crate::media_probe::{self, MediaInfo, ProbeError, StreamKind};

/// How long one probe may take. Local files normally take well under a second.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
const PROBE_LIMITS: Limits = Limits {
    timeout: PROBE_TIMEOUT,
    max_stdout: media_probe::MAX_PROBE_OUTPUT_BYTES,
    max_stderr: 64 * 1024,
};

/// The verified engine, found once. A failure is not cached, so a repaired install is
/// picked up on the next attempt without restarting the app.
#[derive(Default)]
pub struct EngineCache(Mutex<Option<Engine>>);

impl EngineCache {
    /// Returns the cached engine, or locates and verifies it. Blocking: verification hashes
    /// the engine files.
    pub fn get(&self) -> Result<Engine, String> {
        self.get_with(engine_locator::locate)
    }

    fn get_with(
        &self,
        locate: impl FnOnce() -> Result<Engine, engine_locator::LocateError>,
    ) -> Result<Engine, String> {
        let mut cached = self
            .0
            .lock()
            .map_err(|_| "The media engine state is unavailable.".to_string())?;
        if let Some(engine) = cached.as_ref() {
            return Ok(engine.clone());
        }
        let engine = locate().map_err(|error| error.to_string())?;
        *cached = Some(engine.clone());
        Ok(engine)
    }
}

/// One audio track, as the page shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioTrack {
    pub index: u32,
    pub codec: Option<String>,
    pub channels: Option<u32>,
    pub language: Option<String>,
}

/// What the page needs to know about one inspected file.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaSummary {
    /// The first name in FFprobe's demuxer list, such as `mov` or `wav`.
    pub container: String,
    pub duration_seconds: Option<f64>,
    pub has_video: bool,
    pub audio: Vec<AudioTrack>,
    /// The subtitle tracks, with what each can be used for (#132).
    pub subtitles: Vec<crate::subtitle_extract::SubtitleTrack>,
}

impl From<&MediaInfo> for MediaSummary {
    fn from(info: &MediaInfo) -> Self {
        Self {
            container: info
                .container
                .split(',')
                .next()
                .unwrap_or_default()
                .to_string(),
            duration_seconds: info.duration_seconds,
            // A cover picture is not video.
            has_video: info
                .streams
                .iter()
                .any(|stream| stream.kind == StreamKind::Video && !stream.details.attached_picture),
            audio: info
                .audio_streams()
                .map(|stream| AudioTrack {
                    index: stream.index,
                    codec: stream.codec.clone(),
                    channels: stream.channels,
                    language: stream.language.clone(),
                })
                .collect(),
            subtitles: crate::subtitle_extract::subtitle_tracks(info),
        }
    }
}

/// Probes one file. Every failure becomes a short message for that file.
pub fn inspect_file(engine: &Engine, path: &Path) -> Result<MediaInfo, String> {
    inspect_file_watched(engine, path, &mut NoWatch)
}

/// [`inspect_file`], stopping FFprobe when `watch` reports cancellation.
pub fn inspect_file_watched(
    engine: &Engine,
    path: &Path,
    watch: &mut dyn Watch,
) -> Result<MediaInfo, String> {
    let args = media_probe::probe_args(path).map_err(|error| error.to_string())?;
    let run = engine_process::run_engine_watched(&engine.ffprobe(), &args, &PROBE_LIMITS, watch);
    let output = match run {
        Ok(output) => output,
        Err(RunError::TimedOut) => {
            return Err("Reading this file took too long, so it was skipped.".into());
        }
        Err(error) => return Err(error.to_string()),
    };
    match media_probe::parse_probe_output(&output.stdout) {
        Ok(info) if output.status.success() => Ok(info),
        // FFprobe prints `{}` and fails for files it cannot read.
        Ok(_) | Err(ProbeError::NoContainer) => Err(ProbeError::NoContainer.to_string()),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_probe::parse_probe_output;
    use std::cell::Cell;
    use std::path::PathBuf;

    #[test]
    fn summaries_keep_track_indexes_and_short_container_names() {
        let info = parse_probe_output(
            br#"{"streams":[
                {"index":0,"codec_type":"video","codec_name":"h264"},
                {"index":1,"codec_type":"audio","codec_name":"aac","channels":2,
                 "tags":{"language":"eng"}},
                {"index":3,"codec_type":"audio","codec_name":"opus","channels":6}],
                "format":{"format_name":"mov,mp4,m4a,3gp,3g2,mj2","duration":"61.5"}}"#,
        )
        .unwrap();
        let summary = MediaSummary::from(&info);
        assert_eq!(summary.container, "mov");
        assert_eq!(summary.duration_seconds, Some(61.5));
        assert!(summary.has_video);
        assert_eq!(
            summary.audio,
            [
                AudioTrack {
                    index: 1,
                    codec: Some("aac".into()),
                    channels: Some(2),
                    language: Some("eng".into()),
                },
                AudioTrack {
                    index: 3,
                    codec: Some("opus".into()),
                    channels: Some(6),
                    language: None,
                },
            ]
        );
    }

    /// The page reads each subtitle track's index, labels and what it can be used for.
    #[test]
    fn summaries_list_subtitle_tracks_as_the_page_reads_them() {
        let info = parse_probe_output(
            br#"{"streams":[
                {"index":0,"codec_type":"video","codec_name":"h264"},
                {"index":1,"codec_type":"subtitle","codec_name":"mov_text",
                 "tags":{"language":"ara","title":"Forced"},
                 "disposition":{"default":1,"forced":1}},
                {"index":2,"codec_type":"subtitle","codec_name":"hdmv_pgs_subtitle"},
                {"index":3,"codec_type":"data","codec_tag_string":"wvtt"}],
                "format":{"format_name":"mov,mp4","duration":"1.0"}}"#,
        )
        .unwrap();
        let summary = serde_json::to_value(MediaSummary::from(&info)).unwrap();
        assert_eq!(
            summary["subtitles"],
            serde_json::json!([
                {"index":1,"codec":"mov_text","codecTag":null,"language":"ara","title":"Forced",
                 "default":true,"forced":true,"kind":"text","format":"srt","converted":true},
                {"index":2,"codec":"hdmv_pgs_subtitle","codecTag":null,"language":null,
                 "title":null,"default":false,"forced":false,"kind":"picture"},
                {"index":3,"codec":null,"codecTag":"wvtt","language":null,"title":null,
                 "default":false,"forced":false,"kind":"unreadable"}
            ])
        );
        // A file without subtitles lists none.
        let audio = parse_probe_output(
            br#"{"streams":[{"index":0,"codec_type":"audio","codec_name":"mp3"}],
                "format":{"format_name":"mp3","duration":"1.0"}}"#,
        )
        .unwrap();
        assert_eq!(MediaSummary::from(&audio).subtitles, []);
    }

    #[test]
    fn a_cover_picture_is_not_video() {
        let info = parse_probe_output(
            br#"{"streams":[
                {"index":0,"codec_type":"audio","codec_name":"mp3","channels":2},
                {"index":1,"codec_type":"video","codec_name":"mjpeg",
                 "disposition":{"attached_pic":1}}],
                "format":{"format_name":"mp3","duration":"3.0"}}"#,
        )
        .unwrap();
        assert!(!MediaSummary::from(&info).has_video);
    }

    #[test]
    fn the_engine_is_cached_only_after_success() {
        let cache = EngineCache::default();
        let calls = Cell::new(0);
        let missing = || {
            calls.set(calls.get() + 1);
            Err(engine_locator::LocateError::NotFound {
                searched: Vec::new(),
            })
        };
        assert!(cache.get_with(missing).is_err());
        assert!(cache.get_with(missing).is_err());
        assert_eq!(calls.get(), 2, "failures are retried");

        let engine = Engine {
            dir: PathBuf::from(r"C:\engine"),
            version: "v1".into(),
        };
        let found = || {
            calls.set(calls.get() + 1);
            Ok(engine.clone())
        };
        assert_eq!(cache.get_with(found).unwrap(), engine);
        assert_eq!(cache.get_with(found).unwrap(), engine);
        assert_eq!(calls.get(), 3, "success is cached");
    }

    /// Inspects the generated corpus with the verified development engine when
    /// `CONVERTIT_ENGINE_DIR` and `CONVERTIT_MP4_CORPUS` are set; skipped otherwise.
    #[test]
    fn inspects_the_corpus_and_isolates_failures() {
        let (Some(dir), Some(corpus)) = (
            std::env::var_os(engine_locator::ENGINE_DIR_VAR),
            std::env::var_os("CONVERTIT_MP4_CORPUS"),
        ) else {
            eprintln!("skipped: CONVERTIT_ENGINE_DIR and CONVERTIT_MP4_CORPUS are not set");
            return;
        };
        let candidates = engine_locator::candidate_dirs(|| None, Some(dir)).unwrap();
        let (version, pins) = engine_locator::pins().unwrap();
        let engine = engine_locator::locate_in(&candidates, &version, &pins).unwrap();
        let corpus = PathBuf::from(corpus);
        let before = std::fs::read(corpus.join("two aac tracks ü 音.mp4")).unwrap();

        let results: Vec<_> = [
            "one_aac.mp4",
            "invalid_not_mp4.mp4",
            "two aac tracks ü 音.mp4",
            "video_only.mp4",
            "missing.mp4",
        ]
        .iter()
        .map(|name| inspect_file(&engine, &corpus.join(name)))
        .collect();
        let audio = |i: usize| {
            results[i]
                .as_ref()
                .map(|info| MediaSummary::from(info).audio.len())
        };
        assert_eq!(audio(0), Ok(1));
        assert_eq!(
            results[1].as_ref().unwrap_err(),
            "This file is not a readable media file."
        );
        assert_eq!(audio(2), Ok(2));
        assert_eq!(audio(3), Ok(0));
        assert!(results[4].is_err());
        assert_eq!(
            std::fs::read(corpus.join("two aac tracks ü 音.mp4")).unwrap(),
            before
        );
    }
}
