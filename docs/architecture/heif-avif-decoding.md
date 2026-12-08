# Reading HEIC and AVIF photos

- Status: decided 2026-12-08 by the project owner (section 4). Nothing is built yet.
- Tracking: #130
- Scope: how Convertit decodes `.heic`, `.heif` and `.avif` photos on Windows x64, offline, so they can be converted to JPEG, PNG or WebP. This document makes no legal determination.

## 1. What has to work

From #130:
- iPhone photos stored as a grid of tiles convert at full size, not as one tile or the thumbnail.
- Rotation and mirroring stored in the file are applied.
- Display P3 photos keep their colours.
- 10-bit AVIF converts correctly, and transparency is kept in PNG and WebP.
- A file with several images converts its main (primary) image and says so.
- Damaged or oversized files are refused with a clear message.
- HDR gain maps are ignored with a notice. Animated AVIF converts its first frame with a notice.

Decoding stays local, reads only the chosen file, and keeps to the existing limits: 100 megapixels and 256 MiB per source (`src-tauri/src/image_convert.rs`).

## 2. Spike (observed on 2026-12-08)

- **The pinned FFmpeg** (`engine-ffmpeg-9.1-1`) has the `hevc` decoder and the `mov` demuxer, which reads HEIF files. It has no AV1 decoder: FFmpeg's own `av1` decoder needs a hardware accelerator. It also has no `xstack` filter, which FFmpeg's command line uses to join a grid's tiles, and no image encoder or raw output to hand pixels back.
- **A full FFmpeg 9.0 build** (gyan.dev, with dav1d) was given a small AVIF with transparency, made by ImageMagick 7.1.1-47 with libheif 1.19.7. FFprobe lists two AV1 streams: the colour image (12-bit 4:2:0) and a 12-bit grey image. Nothing marks the second stream as the alpha layer; every disposition but `default` is 0. `ffmpeg -i in.avif out.png` writes an opaque 16-bit RGB PNG, so the transparency is lost.
- So with FFmpeg, Convertit would have to read the HEIF item structure itself: the primary item, its alpha and depth layers, the grid, and the rotation, mirroring and crop properties. It would then join the tiles and merge alpha itself. That is most of what libheif already does.

## 3. Options

| Option | HEIC | AVIF | Grid, rotation, alpha, colour | Licence | Cost |
|---|---|---|---|---|---|
| **A. A small helper built on libheif** | Yes, through an HEVC decoder | Yes, through dav1d | libheif handles them: it is the HEIF library most image tools use | libheif LGPL-3.0; dav1d BSD-2-Clause; HEVC decoder LGPL | A new engine: its build, pin, checks and notices |
| B. Extend the FFmpeg engine | Yes | Yes, adding dav1d | Convertit's own container reader, tile joining and alpha merging (section 2) | As FFmpeg, plus dav1d | Fewer engines, but a HEIF reader written and kept up by Convertit. FFmpeg is not in the installer yet (#10). |
| C. Windows' own codecs (WIC) | Only with Microsoft's HEIF and HEVC extensions; the HEVC one is paid on many PCs | With the AV1 extension | Windows handles them | Nothing bundled | Works on some PCs only; CI runners lack the extensions, so the fixtures cannot be tested there |
| D. Pure Rust, inside the app | No mature Rust HEVC decoder | Possible | Convertit's own container reader | Permissive | No HEIC; decoding untrusted video bitstreams inside the app process |

## 4. Decision

Option A. Convertit ships `convertit-heif.exe`, a helper written for Convertit in C under the MIT licence, built from source in CI like the FFmpeg engine. It links statically, so it is one file with no DLLs:

| Part | Version | Licence | Role |
|---|---|---|---|
| libheif | 1.23.7 | LGPL-3.0 | Reads the HEIF and AVIF containers, joins grids, applies rotation, mirroring and crop, adds the alpha layer, and returns the colour profile. Built with decoders only, no encoders and no plugin loading (`ENABLE_PLUGIN_LOADING=OFF`). |
| dav1d | 1.5.5 | BSD-2-Clause | Decodes AV1, for AVIF. |
| HEVC decoder | FFmpeg 9.1's `libavcodec`, with only the `hevc` decoder | LGPL-2.1-or-later | Decodes HEVC, for HEIC, through libheif's FFmpeg decoder (`WITH_FFMPEG_DECODER`). |

Why libavcodec for HEVC rather than libde265 (LGPL-3.0), libheif's default: Convertit already ships FFmpeg's HEVC decoder in its media engine. It is built from the same pinned FFmpeg 9.1 source, so there is one HEVC decoder to patch and review. FFmpeg's decoder is fuzzed continuously by OSS-Fuzz. libheif's README says libde265 is maintained by a single developer. FFmpeg's decoder reads 8, 9, 10 and 12 bits per sample; phones write 8 or 10. A file with another bit depth is refused as unreadable. If the build step finds a blocker, libde265 1.1.3 is the fallback, and this document is updated.

The versions are the latest releases on 2026-12-08. The build pins each source by SHA-256.

### How Convertit runs it

- It is an engine like FFmpeg and qpdf: pinned by size and SHA-256 in a lock file, checked before first use, started without a shell, and run in a Windows job object that kills it when Convertit closes the job. Cancelling a conversion kills it.
- Convertit passes the source path and a reserved output path. The helper reads no other file and has no network code.
- Before decoding, the helper sets libheif's security limits: at most 100 megapixels (Convertit's limit), a cap on total memory, and libheif's defaults for the rest. It then reports, as JSON on its standard output: the primary image's size and bit depth, whether it has alpha, its colour profile (ICC, or the nclx colour description), how many top-level images the file has, and whether it holds a gain map, depth map or image sequence.
- It decodes only the primary image, with rotation, mirroring and crop applied, into interleaved RGB or RGBA: 8 bits per channel, or 16 for sources with more than 8. It writes the pixels to the output path. Convertit checks the JSON and that the file is exactly the expected length, then encodes as it does today.
- Colour: an ICC profile passes through to the output, as today. An nclx description is turned into an equivalent ICC profile, so a Display P3 AVIF keeps its colours. sRGB and BT.709 need no profile. HDR transfer curves (PQ, HLG) are refused with a message, because converting them needs tone mapping.
- Notices, shown with the result: several images (the primary one was converted); a gain map (ignored); an image sequence or animated AVIF (the first frame was converted). Depth maps and Live Photo video, which is a separate file, are ignored without a notice. A panorama is an ordinary large image and is converted within the limits.
- A damaged file, an unsupported codec or bit depth, or an image over the limits ends the job with a message that names the reason. The source is never changed.

## 5. Patents

- HEVC is covered by patents held by several pools and by individual companies. Distributing an HEVC decoder may need a patent licence in some countries. Windows, for example, offers HEVC decoding as a separate paid extension.
- Convertit already distributes an HEVC decoder in its FFmpeg engine. The codec patent review that [ffmpeg-packaging.md](ffmpeg-packaging.md) section 8 requires before a release must also cover this helper's HEVC and AV1 decoders.
- AV1 is offered royalty-free by the Alliance for Open Media's members. A separate pool claims patents on AV1 too; the same review covers it.
- If that review finds the HEVC decoder cannot ship, the helper is built without it, Convertit reads AVIF only, and HEIC stays refused with its current message. Decoding HEIC through Windows' own extensions (option C) would then be a separate decision.

## 6. Steps

Each is its own pull request, linked to #130:

1. This decision, and the licensing record in [licensing.md](../licensing.md).
2. The helper's source, build script and CI workflow. A manual run from `main` publishes it as a prerelease with its sources, as the FFmpeg engine is. This step records its size.
3. Pinning it: a lock file, `scripts/fetch_engines.py`, the checks before first use, the notices and the installer.
4. Decoding in Rust through the helper, with committed fixtures and tests.
5. Accepting `.heic`, `.heif` and `.avif` in the app and Explorer's menu, with the notices in English and Arabic.
6. README.

## 7. Fixtures and tests

- Fixtures are made by a script in the repository and committed, as the VP9 fixtures are, because the encoders they need (x265, libaom) are not part of any shipped engine. No downloaded or personal photos are used.
- The HEIC fixtures are tiles encoded with x265 and wrapped by the script in a HEIF container with a grid, rotation and mirroring, and a Display P3 profile. The AVIF fixtures are 8-bit and 10-bit, with and without alpha, with a P3 nclx description, and with several images, a gain map and animation. Damaged and oversized files are made from them.
- Tests check the output's size, orientation and sampled pixel colours against the pattern the script drew.

## Sources

- https://github.com/strukturag/libheif (licence in `COPYING`; codecs and CMake options in the README; security limits in `libheif/api/libheif/heif_security.h`)
- https://github.com/strukturag/libheif/releases/tag/v1.23.7
- https://github.com/videolan/dav1d (licence in `COPYING`; release notes in `NEWS`)
- https://github.com/strukturag/libde265
- https://www.ffmpeg.org/legal.html
