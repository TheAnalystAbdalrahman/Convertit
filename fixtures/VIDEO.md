# Synthetic video fixtures (issue #12)

Fixtures are generated locally, never committed as binaries.

## Usage

    py -3 -I scripts/make_video_fixtures.py --engine-dir <engine-dir> --out <new-dir>

- `--engine-dir`: directory from `scripts/prepare_dev_media_engine.py`. It must hold
  exactly the regular files in `scripts/dev-media-engine-lock.json`; sizes and SHA256
  are verified before `ffmpeg.exe`/`ffprobe.exe` run.
- `--out`: must not exist. Existing output is never overwritten. On failure the
  directory is incomplete and must be disregarded entirely, even if a partial
  `manifest.json` exists; choose a new path to retry. A symlink at `--out`
  (even a dangling one) counts as existing.

Inputs are fixed `lavfi` color/sine sources; no shell, `-nostdin -n`, 60 s timeouts.

## Expected streams

| File | Streams |
|---|---|
| `one_aac.mp4` | mpeg4 64x64 video + AAC mono (440 Hz) |
| `two aac tracks ü 音.mp4` | mpeg4 video + AAC mono 440 Hz + AAC stereo 880 Hz |
| `video_only.mp4` | mpeg4 video only |
| `invalid_not_mp4.mp4` | none; ffprobe must fail |

All valid files are 0.75–1.25 s. `manifest.json` records `manifest_version` and the
locked `engine_version`, plus bytes, sha256 and streams for every file; only valid
files carry `duration` and `audio_channels`.

Fresh generation may not be byte-identical across machines (or engine builds), so
compare streams, channels and duration rather than sha256 between runs.

## Manual smoke test

1. Run the command above; expect `wrote 4 fixtures and manifest.json`.
2. Rerun with the same `--out`; expect `refusing to reuse existing output`.
Convertit file inspection is not implemented yet, so check with the locked ffprobe:

3. For each valid file run
   `<engine-dir>/ffprobe.exe -v error -show_streams -show_format "file:<path>"`;
   confirm the listed streams, channels and ~1 s duration.
4. Run the same on `invalid_not_mp4.mp4`; expect a non-zero exit.
5. Probe the Unicode file to confirm path handling with spaces and non-ASCII.

## Committed conversion clip (#23)

`fixtures/video/tracks.mkv` (29,929 bytes) is committed, like the WebM clips in
`fixtures/webm/`, because Convertit's engine cannot make it: it is VP8 video with odd
sides (65x37), an Opus and a Vorbis audio track, and a SubRip and an ASS subtitle track,
in Matroska. The video conversion tests convert it and expect a 64x36 H.264 MP4 with two
AAC tracks and a notice for the two subtitle tracks. `fixtures/video/make_fixtures.py`
made it with the FFmpeg-Builds development engine that the lock pinned before build 1.
The tests' other clips are made at run time with the pinned engine.
