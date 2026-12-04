# FFmpeg packaging decision (Windows x64)

- Status: Proposed. A dev-feasibility candidate is selected. The redistributable binary is **not decided**.
- Tracking: GitHub issue #10
- Date: 2026-12-04
- Scope: how Convertit obtains, pins, bundles and invokes `ffmpeg`/`ffprobe` as Tauri sidecars on Windows x64. This document makes no legal determination.

## 1. Candidate archive (observed)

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

**Near term (dev feasibility only):** use the exact archive in section 1, pinned by tag, asset name, size and SHA-256. Its advantages are a known version and immediate availability. Its drawbacks are that it is broad, about 162 MB installed, and network-capable.

**Planning alternative:** a project-built, minimal LGPL build:
- `--disable-network`, or `--disable-protocols --enable-protocol=file,pipe`
- only the demuxers, muxers, decoders and encoders that Convertit needs
- no `avdevice` and no hardware or network libraries

Tradeoff: the minimal build is smaller, has less attack surface, and comes with our own reproducible recipe and source set. The cost is that we must maintain the build pipeline and Windows CI for it.

## 5. Gate before any redistributable binary (not yet met)

None of the following is satisfied by the `lgpl` label in the asset name or by the buildconf alone. Running FFmpeg as a separate process does not settle the legal obligations either.

1. Collect the corresponding sources for FFmpeg and every linked dependency at the exact revisions shipped, and arrange to offer them.
2. Include complete license and notice texts for every dependency, beyond the single `LICENSE.txt`.
3. Document provenance: a build recipe or reproducible build tied to the shipped hashes.
4. Complete a redistribution review against https://www.ffmpeg.org/legal.html. Patents and codec licensing require a **separate** review.
5. Run network-off tests on the release artifact in a clean Windows VM.

## 6. Artifact manifest (next work)

Create `src-tauri/ffmpeg-manifest.json` with these fields:
- `tag`, `asset`, `archive_sha256`, `archive_bytes` (the values from section 1)
- `files[]`: `{name, bundled_name, sha256, bytes}` for all 9 files. Keep distribution pins separate from any development engine manifest.
- `notices[]`: the license and notice files that ship with the build

The build and the app both **fail closed** on any mismatch in hash, size or file set.

## 7. Sidecar packaging steps (next work)

These steps follow https://v2.tauri.app/develop/sidecar/.

1. Download the asset into a new, empty directory. Verify its byte size and SHA-256 against the manifest, and abort on mismatch.
2. Extract only the 9 expected engine files. Compare each against its pinned size and SHA-256 before use.
3. Rename the executables to `src-tauri/binaries/ffmpeg-x86_64-pc-windows-msvc.exe` and `src-tauri/binaries/ffprobe-x86_64-pc-windows-msvc.exe`. Register them in `tauri.conf.json` as `bundle.externalBin: ["binaries/ffmpeg", "binaries/ffprobe"]`. The suffix follows Tauri's target-triple naming for the app. The binaries themselves are MinGW-built.
4. Bundle the 7 DLLs so that they resolve from the **installed sidecar's directory**. Verify that location in the actual MSI/NSIS install layout, not only in dev mode. Add a CI check that fails if any DLL is missing or misplaced.
5. Verify the sidecars and DLLs before their first use. Run the verification outside the UI thread and refuse conversion on mismatch.
6. Spawn the sidecars from Rust only. Frontend capabilities grant **no** shell permissions (no execute, spawn or open).
7. The frontend calls narrow typed commands. Rust validates the paths and builds the argument vectors. Pass validated native paths as individual argument values. Do not interpolate them into shell command strings.
8. Until the minimal build lands, use allowlisted demuxers and scope an explicit local protocol allowlist to engine inputs. Reject URLs.
9. Ship `LICENSE.txt` and the full notice set with the app.

## 8. Observed vs next work

- **Observed:** archive identity, hash and size; installed size; version and buildconf; the license-file scan; the local MP4 to MP3/M4A test with networking available.
- **Next work:** the source and notice set; provenance; redistribution and patent reviews; the manifest with per-file hashes; DLL install-layout verification; offline clean-VM test of the release; prototype of the minimal build.

## Sources

- https://www.ffmpeg.org/download.html
- https://www.ffmpeg.org/legal.html
- https://github.com/FFmpeg-Builds/FFmpeg-Builds
- https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/tag/autobuild-2026-12-04-12-45
- https://v2.tauri.app/develop/sidecar/
