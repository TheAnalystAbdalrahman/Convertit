# FFmpeg packaging decision (Windows x64)

- Status: Decided 2026-12-07 (section 4): Convertit builds its own minimal LGPL FFmpeg from source. Sections 1 to 3 describe the development engine it replaces.
- Tracking: GitHub issue #10
- Date: 2026-12-04, decided 2026-12-07
- Scope: how Convertit obtains, pins, bundles and invokes `ffmpeg`/`ffprobe` on Windows x64. This document makes no legal determination.

## 1. Development candidate archive (observed)

| Field | Value |
|---|---|
| Project | FFmpeg-Builds (https://github.com/FFmpeg-Builds/FFmpeg-Builds) |
| Tag | `autobuild-2026-12-04-12-45` |
| Release | https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/tag/autobuild-2026-12-04-12-45 |
| Asset | `ffmpeg-n9.1-10-g918444b930-win64-lgpl-shared-9.1.zip` |
| SHA-256 | `a10520afb9358a049ced472f598f4bbefbdf57ae38e0c49e6474518375e264cd` |
| Archive size | 82,802,849 bytes (~82.8 MB) |
| Engine + DLLs installed | 162,174,976 bytes (~162.2 MB) |
| Version | `ffmpeg version n9.1-10-g918444b930-20261204` (ffprobe identical) |
| Toolchain | gcc 16.2.0 (crosstool-NG 1.29.0.36_fbb6372), cross prefix `x86_64-w64-mingw32-` |

The engine consists of 9 files: `ffmpeg.exe`, `ffprobe.exe`, `avcodec-63.dll`, `avformat-63.dll`, `avfilter-12.dll`, `avdevice-63.dll`, `avutil-61.dll`, `swresample-7.dll`, `swscale-10.dll`.

## 2. Build configuration (observed in `-version` output of both binaries)

- `--enable-version3` is present.
- No `--enable-gpl` or `--enable-nonfree` flag was observed.
- `--disable-libx264 --disable-libx265` (also `--disable-libxvid --disable-libxavs2`). x264 and x265 are absent. **Convertit makes no H.264 encoding claim for this candidate.** `--enable-libopenh264` appears in the configuration. It was not tested and is not a supported feature.
- `--enable-libmp3lame` is present.
- The build is broad. It enables network-capable components (`libcurl`, `libssh`, `librist`, `libsrt`, `libzmq`, `schannel`), GPU/hardware paths (`vulkan`, `opencl`, `amf`, `ffnvcodec`, `vaapi`, `libvpl`) and `avdevice`. The first audio conversion does not require these features.
- In the archive license scan, `LICENSE.txt` was the only license file. The other match was a header, `include/libavutil/threadmessage.h`. No per-dependency notice set was observed.

## 3. Local Windows codec test (observed)

Conditions: a local Windows machine with networking **available**. This was not an offline or clean-VM test. The input was a synthetic file.

| File | Operation | ffprobe streams | Duration |
|---|---|---|---|
| `synthetic.mp4` | input | `mpeg4` video, `aac` audio | 1.000000 / 1.000000 |
| `synthetic.mp3` | MP4 AAC to MP3 via `libmp3lame` (succeeded) | `mp3` audio | 1.000000 |
| `synthetic.m4a` | MP4 AAC to M4A via stream copy (succeeded) | `aac` audio | 1.000000 |

The source was recorded as preserved (`source_preserved: true`, source hash unchanged). The conversion and inspection commands restricted the input protocols to file and pipe. They ran on a normal local Windows session.

## 4. Decision

Decided on 2026-12-07 by the project owner: **Convertit ships its own minimal LGPL build of FFmpeg, compiled from source in CI.** The FFmpeg-Builds archive in sections 1 to 3 stays as the development engine only until that build replaces it.

| Choice | Decided |
|---|---|
| Source | FFmpeg 9.1 release tarball `ffmpeg-9.1.tar.xz` from https://ffmpeg.org/releases/, pinned by SHA-256 and checked against its `.asc` signature from the FFmpeg release key. |
| MP3 encoder | LAME 3.100 (`lame-3.100.tar.gz`), pinned by SHA-256. |
| Licence | LGPL-2.1-or-later. Not `--enable-gpl`, `--enable-version3` or `--enable-nonfree`; LAME is LGPL-2.0-or-later. |
| Scope | Audio, as Convertit does today: the formats in section 5. Video encoders are added when #23 starts, after its own licensing and patent review. |
| Network | None: `--disable-network`, and only the `file` and `pipe` protocols. |
| Linking | Static `ffmpeg.exe` and `ffprobe.exe`, with no DLLs. Every part is LGPL or more permissive, and its full source is offered (section 6), which lets anyone rebuild and relink it. |
| Toolchain | Cross-compiled on GitHub's `ubuntu-24.04` runner with the distribution's mingw-w64 GCC (`x86_64-w64-mingw32-`). The package versions are recorded with each build. |

Why: the prebuilt archive is about 162 MB installed and includes network, device and GPU code that Convertit never uses. It ships only FFmpeg's own `LICENSE.txt`, and its sources and notices would have to be collected by hand for about 30 libraries. A build from source is much smaller, holds no network code, and needs the sources and notices of only FFmpeg, LAME and the MinGW runtime. The cost is a build pipeline, which runs only when the engine changes.

## 5. What the build includes

FFmpeg is configured with `--disable-everything`, then only these are enabled:

| Kind | Enabled | Why |
|---|---|---|
| Programs | `ffmpeg`, `ffprobe` (not `ffplay`) | Converting, cutting and joining; reading files' details. |
| Protocols | `file`, `pipe` | Local files only. |
| Demuxers | `mov` (MP4, M4A), `wav`, `mp3`, `aac`, `concat`, `flac`, `matroska` (WebM in tests) | Inputs, checking outputs, Merge's file list. |
| Muxers | `mp4`, `ipod`, `mov`, `mp3`, `wav`, `null`, `s16le`, `flac`, `webm` | Outputs and checks; `flac` and `webm` for test fixtures. |
| Audio decoders | `aac`, `mp3`, `mp3float`, `alac`, `flac`, `opus`, `vorbis`, PCM | Audio tracks found in MP4, M4A and WAV files. |
| Video decoders | `h264`, `hevc`, `mpeg4`, `vp9`, `av1` (native) | Reading video tracks' details. Video is copied, never re-encoded. |
| Parsers | `aac`, `mpegaudio`, `h264`, `hevc`, `mpeg4video`, `vp9`, `av1`, `opus`, `flac` | Stream details and copying. |
| Bitstream filters | `aac_adtstoasc`, `h264_mp4toannexb`, `hevc_mp4toannexb`, `extract_extradata`, `vp9_superframe` | Stream copy between containers. |
| Encoders | `libmp3lame`, `aac`, `pcm_s16le`, `flac`, `mpeg4` | MP3 and M4A outputs; `flac` and `mpeg4` only make test fixtures. |
| Filters | `aresample`, `aformat`, `anull`, `format`, `null`, `scale`, and the `sine`, `aevalsrc`, `anoisesrc`, `testsrc2` sources | Format conversion FFmpeg inserts itself; the sources make test fixtures. |

This list is the starting point. The PR that switches Convertit to the build runs every FFmpeg test against it, and anything they need that is missing is added there, with the reason. Encoders and filters that only make test fixtures add little size and are kept, so the tests run on the engine that ships.

## 6. Build, publication and source offer

- `scripts/build_ffmpeg.sh` downloads the two tarballs, checks their SHA-256 (and FFmpeg's signature), and builds LAME, then FFmpeg, with the configuration above.
- A GitHub Actions workflow runs it by hand (`workflow_dispatch`) or when the recipe changes. It publishes a prerelease in this repository, tagged `engine-ffmpeg-<version>-<n>`, holding:
  - `convertit-ffmpeg-<version>-<n>-win64.zip` (`ffmpeg.exe`, `ffprobe.exe`) and its SHA-256;
  - the exact source tarballs used, the build script, and the configure line and toolchain versions, as the LGPL source offer;
  - the licence texts (section 7).
- `scripts/dev-media-engine-lock.json` then pins that release asset, as it pins the FFmpeg-Builds archive today, and `scripts/fetch_engines.py media` fetches and verifies it.

## 7. Notices the installer ships

Through `notices/engines.json`, as for qpdf:
- FFmpeg: its LGPL-2.1 text (`COPYING.LGPLv2.1`) and copyright notice;
- LAME: its `COPYING` (LGPL-2.0) and copyright notice;
- mingw-w64's runtime and winpthreads, linked statically: their licence texts;
- GCC's runtime library exception, for libgcc;
- where the corresponding source is: the release in section 6.

## 8. Before a release includes it

1. The build exists, and `dev-media-engine-lock.json` pins it.
2. Every FFmpeg test passes against it in CI (section 5).
3. The installer bundles it in `engine\`, and CI's install check runs a real conversion with the installed engine.
4. The notices in section 7 are in `THIRD-PARTY-NOTICES.txt`.
5. A network-off test on the release artifact in a clean Windows VM (#28).
6. A codec patent review, kept separate: for audio, MP3's patents have expired and AAC encoding uses FFmpeg's native encoder. Video waits for #23.

## Sources

- https://www.ffmpeg.org/download.html
- https://www.ffmpeg.org/legal.html
- https://lame.sourceforge.io/
- https://github.com/FFmpeg-Builds/FFmpeg-Builds
- https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/tag/autobuild-2026-12-04-12-45
