# FFmpeg packaging decision (Windows x64)

- Status: Decided 2026-12-07 (section 4): Convertit builds its own minimal LGPL FFmpeg from source. Sections 1 to 3 describe the development engine it replaced, until `engine-ffmpeg-9.1-1` was pinned.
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
| Scope | Audio, and since build 2 video to H.264 through Windows Media Foundation (#23, docs/architecture/video-encoding.md): the formats in section 5. |
| Network | None: `--disable-network`, and only the `file` and `pipe` protocols. |
| Linking | Static `ffmpeg.exe` and `ffprobe.exe`, with no DLLs. FFmpeg and LAME are LGPL, and so, since build 3, is FriBiDi; their complete corresponding source and build recipe are offered (section 6), so anyone can rebuild and relink them. The MinGW runtime is linked in too, under its own permissive terms, and so is libgcc, which is GPL-3.0 with the GCC Runtime Library Exception (section 7). |
| Toolchain | Cross-compiled on GitHub's `ubuntu-24.04` runner with the distribution's mingw-w64 GCC (`x86_64-w64-mingw32-`). The package versions are recorded with each build. |

Why: the prebuilt archive is about 162 MB installed and includes network, device and GPU code that Convertit never uses. It ships only FFmpeg's own `LICENSE.txt`, and its sources and notices would have to be collected by hand for about 30 libraries. A build from source is much smaller, holds no network code, and needs the sources and notices of only FFmpeg, LAME and the MinGW runtime (since build 3 also FreeType, HarfBuzz, FriBiDi and libass, for subtitles). The cost is a build pipeline, which runs only when the engine changes.

## 5. What the build includes

FFmpeg is configured with `--disable-everything`, then only these are enabled:

| Kind | Enabled (configure names) | Why |
|---|---|---|
| Programs | `ffmpeg`, `ffprobe` (not `ffplay`) | Converting, cutting and joining; reading files' details. |
| Protocols | `file`, `pipe` | Local files only. |
| Input devices | `lavfi` only, so `avdevice` stays | The tests make their fixtures with `-f lavfi`. No capture device is built. |
| Demuxers | `mov` (MP4, M4A), `wav`, `mp3`, `aac`, `ac3`, `eac3`, `concat`, `flac`, `matroska` (WebM), and since build 3 `srt`, `ass`, `webvtt` | Inputs, checking outputs, Merge's file list, test fixtures; external subtitle files (#132). |
| Muxers | `mp4`, `ipod`, `mov`, `mp3`, `wav`, `null`, `pcm_s16le` (`-f s16le`), `flac`, `webm`, and since build 3 `srt`, `ass`, `webvtt`, `matroska` | Outputs and checks; extracted subtitles (#132); `flac`, `webm` and `matroska` for test fixtures. |
| Audio decoders | `aac`, `mp3`, `mp3float`, `alac`, `flac`, `opus`, `vorbis`, `ac3`, `eac3`, and `pcm_u8`, `pcm_s16le`, `pcm_s16be`, `pcm_s24le`, `pcm_s24be`, `pcm_s32le`, `pcm_s32be`, `pcm_f32le`, `pcm_f32be`, `pcm_f64le`, `pcm_f64be`, `pcm_alaw`, `pcm_mulaw`, `adpcm_ms`, `adpcm_ima_wav` | Every audio codec Merge accepts (`JOINABLE_AUDIO` in `media_join.rs`), plus what WAV files commonly hold. Convert and accurate cuts decode them. |
| Video decoders | `h264`, `hevc`, `mpeg4`, `vp8`, `vp9`, `wrapped_avframe` | Reading video tracks' details, converting video (#23; `vp8` since build 2, for WebM inputs), and lavfi's frames in tests. FFmpeg's own `av1` decoder needs a hardware accelerator, so AV1 tracks are read through the `av1` parser and container only. |
| Subtitle decoders (build 3) | `ass`, `ssa`, `subrip`, `movtext`, `webvtt`, `pgssub`, `dvdsub`, `dvbsub` | Burning in text and picture tracks, and converting `mov_text` to SubRip (#132, docs/architecture/subtitles.md). |
| Parsers | `aac`, `ac3` (also E-AC-3), `mpegaudio`, `h264`, `hevc`, `mpeg4video`, `vp9`, `av1`, `opus`, `flac`, `vorbis` | Stream details and copying. |
| Bitstream filters | `aac_adtstoasc`, `h264_mp4toannexb`, `hevc_mp4toannexb`, `extract_extradata`, `vp9_superframe` | Stream copy between containers. |
| Encoders | `libmp3lame`, `aac`, `pcm_s16le`, `flac`, `mpeg4`, `h264_mf`, and since build 3 `subrip`, `ass`, `webvtt`, `movtext` | MP3 and M4A outputs; `h264_mf` (since build 2, with `--enable-mediafoundation`) hands H.264 encoding to Windows' own encoder for video outputs; `flac` and `mpeg4` only make test fixtures; `subrip` turns `mov_text` into SubRip, and the other subtitle encoders make test fixtures. |
| Filters | `aresample`, `aformat`, `anull`, `null`, `format`, `scale`, `atrim`, `trim`, `asetpts`, `setpts`, since build 3 `subtitles` (libass, with `--enable-libass` and `--disable-iconv`) and `overlay`, and the sources `sine`, `aevalsrc`, `anoisesrc`, `testsrc`, `testsrc2`, `color` | Conversions and cuts FFmpeg sets up itself; the sources make test fixtures. The buffer sources and sinks every filter graph uses are always built, so they are not named. |

configure also turns on what these components need: the H.263 decoder and encoder, on which MPEG-4's are built; the `vp9_superframe_split` bitstream filter, which the VP9 decoder uses; the `alphamerge`, `crop`, `hflip`, `rotate`, `transpose` and `vflip` filters, which the `ffmpeg` program needs; and since build 3 the `pgs_frame_merge` bitstream filter, which the Matroska muxer needs. The build checks that the enabled components are exactly this table and those, and nothing else.

Two tests encode transparent VP9 with `libvpx-vp9`, to check that WebM's `alpha_mode` tag is read. That encoder would add libvpx, with its own source and notices, only for a test. Instead, those two clips become small committed fixtures, made by a script with the development engine, and the test reads them; the shipped engine only decodes VP9.

One cutting test also makes an H.264 clip with B-frames, using `h264_nvenc`. It already skips that clip when the engine cannot encode it, which with the shipped engine is always, so the test would pass while checking only MPEG-4 cuts. That clip becomes a committed fixture too, made once with an engine that can encode it; until it is, the test run records the skip.

This list is the starting point. The PR that switches Convertit to the build runs every FFmpeg test against it, and anything they need that is missing is added there, with the reason. Encoders and filters that only make test fixtures add little size and are kept, so the tests run on the engine that ships.

## 6. Build, publication and source offer

- `scripts/build_ffmpeg.sh` downloads the tarballs, checks their SHA-256 (and FFmpeg's signature), and builds LAME, then (since build 3) FreeType, HarfBuzz, FriBiDi and libass, then FFmpeg, with the configuration above.
- A GitHub Actions workflow builds and tests it on pull requests that change the recipe. A manual run (`workflow_dispatch`) from `main` also publishes it; only that publishing job is given `contents: write`, the rest stay read-only. It publishes a prerelease in this repository, tagged `engine-ffmpeg-<version>-<n>`, holding:
  - `convertit-ffmpeg-<version>-<n>-win64.zip` (`ffmpeg.exe`, `ffprobe.exe`) and its SHA-256;
  - the exact source tarballs used, the build script, and the configure line and toolchain versions, as the LGPL source offer;
  - the licence texts (section 7).
- `scripts/dev-media-engine-lock.json` pins that release asset (`engine-ffmpeg-9.1-1` since #140, in place of the FFmpeg-Builds archive; `engine-ffmpeg-9.1-2`, which adds H.264 through Windows Media Foundation and the VP8 decoder, since #23; `engine-ffmpeg-9.1-3`, which adds subtitles through libass, since #132), and `scripts/fetch_engines.py media` fetches and verifies it.

## 7. Notices the installer ships

Through `notices/engines.json`, as for qpdf:
- FFmpeg: its LGPL-2.1 text (`COPYING.LGPLv2.1`) and copyright notice, plus the notices of any code inside FFmpeg that is under other terms. FFmpeg's `LICENSE.md` lists such code. For example, its IDCT, used by the MPEG-4 decoder and encoder, is derived from the Independent JPEG Group's code, which asks for the statement that the software "is based in part on the work of the Independent JPEG Group". The build PR checks every entry in `LICENSE.md` against the objects the configuration compiles, and records which notices apply.
- LAME: its `COPYING` (LGPL-2.0) and the copyright notice in its `README`.
- Since build 3: libass's `COPYING` (ISC), HarfBuzz's `COPYING` (MIT), FriBiDi's `COPYING` (LGPL-2.1), and FreeType's `FTL.TXT` and `LICENSE.TXT`, with the X Window System-style notices `LICENSE.TXT` points to for its BDF and PCF drivers and its hash code (`src/bdf/README`, `src/pcf/README`, and the header of `fthash.c` and `fthash.h`), which the build compiles. FreeType is used under the FreeType License, which asks for a credit in the documentation (docs/architecture/subtitles.md section 3).
- The mingw-w64 runtime and winpthreads, linked in statically: their licence texts, from the toolchain packages.
- libgcc: GPL-3.0 with the GCC Runtime Library Exception, which allows it to be linked into programs under other licences.
- Where the corresponding source is: the release in section 6.

## 8. Before a release includes it

1. The build exists, and `dev-media-engine-lock.json` pins it.
2. Every FFmpeg test passes against it in CI (section 5).
3. The installer bundles it in `engine\`, and CI's install check runs a real conversion with the installed engine.
4. The notices in section 7 are in `THIRD-PARTY-NOTICES.txt`.
5. A network-off test on the release artifact in a clean Windows VM (#28).
6. A codec patent review, kept separate, of every codec the engine ships, not only those Convertit's features use: the AAC encoder and decoder, the H.264, HEVC, MPEG-4 Part 2 and VP9 decoders, the MPEG-4 encoder kept for tests, AC-3 and E-AC-3, and the rest of section 5. FFmpeg's legal page notes that some of these may be patented in some countries; this document does not say whether a licence is needed. #23 then reviews only what it adds.

## Sources

- https://www.ffmpeg.org/download.html
- https://www.ffmpeg.org/legal.html
- https://lame.sourceforge.io/
- https://github.com/FFmpeg-Builds/FFmpeg-Builds
- https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/tag/autobuild-2026-12-04-12-45
