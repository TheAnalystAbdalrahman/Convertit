# Reading HEIC and AVIF photos

- Status: decided 2026-12-08 by the project owner (section 4). The helper is pinned and installed (step 4 of section 6), and the image job reads HEIC and AVIF files with it (step 5), and Convert and File Explorer's menu offer `.heic`, `.heif` and `.avif` files (step 6).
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
- HDR gain maps are ignored with a notice. Animated AVIF converts its first frame with a notice. Section 4 meets this through the still image, which AVIF writers usually make from the first frame. A file whose still image is another frame converts that still image, the one viewers show.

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
| HEVC decoder | FFmpeg 9.1's `libavcodec` and `libavutil`, with only the `hevc` decoder | LGPL-2.1-or-later | Decodes HEVC, for HEIC, through libheif's FFmpeg decoder (`WITH_FFMPEG_DECODER`). Built without `--enable-version3`, as the FFmpeg engine is. |

Why libavcodec for HEVC rather than libde265 (LGPL-3.0), libheif's default: Convertit already ships FFmpeg's HEVC decoder in its media engine. It is built from the same pinned FFmpeg 9.1 source, so there is one HEVC decoder to patch and review. FFmpeg's decoder is fuzzed continuously by OSS-Fuzz. libheif's README says libde265 is maintained by a single developer. FFmpeg's decoder reads 8, 9, 10 and 12 bits per sample; phones write 8 or 10. A file with another bit depth is refused as unreadable. If the build step finds a blocker, libde265 1.1.3 is the fallback, and the same change updates this document and the table in [licensing.md](../licensing.md).

The versions are the latest releases on 2026-12-08. The build pins each source by SHA-256.

### How Convertit runs it

- It is an engine like FFmpeg and qpdf: pinned by size and SHA-256 in a lock file, checked before first use, started without a shell, and run in a Windows job object that kills it when Convertit closes the job. Cancelling a conversion kills it.
- Convertit passes the source path and a new output path in a folder it controls: a new folder under the system's temporary folder, made for the run and removed after it, though a crash of Convertit can leave it behind. A run may take at most 5 minutes. The helper reads only the source, whole, after checking it is at most 256 MiB, and creates only the output. It has no network code.
- Before decoding, the helper sets libheif's security limits: at most 100 megapixels (`MAX_PIXELS`), at most 2 GiB of memory for libheif's own buffers (`max_total_memory`), an ICC profile of at most 4 MiB, and libheif's defaults for the rest. The helper itself holds the source and the decoded image on top of that. Windows sets no further memory cap.

**Which image.** The helper decodes one image, with rotation, mirroring and crop applied:
- the file's primary image, when it has one;
- otherwise, for an image sequence with no still image, the first frame of its first visual track.

An animated AVIF usually has both: its writers store the first frame as the still primary image too. The fixtures check this for files written by FFmpeg.

**What it returns.** The output file holds the pixels, then the ICC profile, if any. The pixels are interleaved RGB, or RGBA when the image has alpha, row after row with no padding. Each sample is one byte when the image has 8 bits per sample, otherwise two bytes, little-endian, holding the value at its own bit depth (0 to 1023 for 10 bits). One line of JSON on standard output gives:
- `width` and `height` of the decoded image, after rotation, mirroring and crop;
- `bits`, the bit depth of its samples, from 8 to 16;
- `alpha`, and whether that alpha is premultiplied;
- `icc_bytes`, the length of the ICC profile after the pixels, and the nclx colour description, if any;
- `images`, the number of top-level images, as libheif counts them: images that are not hidden, not a thumbnail and not an auxiliary image (alpha, depth or gain map). A grid's tiles are hidden, so a tiled photo counts as one;
- whether the primary image has a gain map or a depth map, whether the file holds an image sequence, and whether the frame came from it.

Convertit refuses the result unless: the JSON is at most 4 KiB; `width` × `height` is at most `MAX_PIXELS`; `bits` is 8 to 16; `icc_bytes` is at most 4 MiB; and the output file is exactly `width` × `height` × channels × bytes per sample + `icc_bytes` long, with 4 channels when `alpha` is true and 3 otherwise. It checks the length before reading, so it reads at most 800,000,000 bytes of pixels (100 megapixels of 16-bit RGBA). The pixels become the image it then encodes, without another copy. A refused result is a damaged file.

**Pixels.** The helper writes samples as decoded, without scaling. Convertit, once, scales samples above 8 bits to the full 16-bit range (`value × 65535 / (2^bits − 1)`, rounded). PNG output keeps 16 bits and alpha. JPEG and WebP output have 8 bits, as Convertit's encoders write today, which reduce 16-bit samples with the image crate's full-range conversion. Premultiplied alpha is turned into straight alpha first, which is what PNG and WebP store.

**Colour.**
- An ICC profile passes through to the output, as today.
- Without one, the nclx description is turned into an equivalent ICC profile, so a Display P3 AVIF keeps its colours. sRGB and BT.709 colours need no profile.
- HDR is refused with a message, because converting it needs tone mapping: a PQ or HLG transfer curve in the nclx description, or in an ICC profile's `cicp` tag.
- A gain map is not HDR in this sense: the primary image is an ordinary SDR image, often Display P3, and is converted with a notice.

**Notices,** shown with the result:
- `images` above 1: the file holds several images, and the primary one was converted;
- a gain map: it was ignored;
- an image sequence: only one frame was converted, true whichever of the two images above was decoded.

Depth maps and Live Photo video, which is a separate file, are ignored without a notice. A panorama is an ordinary large image and is converted within the limits.

**Before converting.** Convert shows each chosen image's type and size. For HEIC and AVIF, Convertit reads them itself from the file's boxes, without the helper, as libheif works them out: the primary image's `ispe` size, then its crops (`clap`, placed by their offsets from the centre with libheif's own fraction arithmetic, and clipped to the image) and quarter turns (`irot`) in the order the image lists them. A file with no image `meta` box (none, or one whose handler is not `pict`), an image sequence alone, is shown at the size of its first visual (`pict` or `vide`) track's frames, from the sample entry its first chunk uses; libheif refuses an image `meta` box without a primary image, or with a hidden one, and so does Convertit. It reads at most 16 MiB of item or track tables. Like the helper, it refuses an image whose `ispe` size, or whose size with each crop rounded but not clipped, is over `MAX_PIXELS`. Damage in the coded pictures shows only when converting.

**Refusals.** A damaged file, an unsupported codec or bit depth, HDR, or an image over the limits ends the job with a message that names the reason. The source is never changed.

## 5. Patents

- Several patent pools and individual companies say they hold patents on HEVC. Distributing an HEVC decoder may need a patent licence in some countries. Windows, for example, offers HEVC decoding as a separate paid extension.
- Convertit already distributes an HEVC decoder in its FFmpeg engine. The codec patent review that [ffmpeg-packaging.md](ffmpeg-packaging.md) section 8 requires before a release must also cover this helper's HEVC and AV1 decoders.
- AV1 is offered royalty-free by the Alliance for Open Media's members. A separate pool says it holds patents on AV1 too; the same review covers it.
- If that review finds the HEVC decoder cannot ship, the helper is built without it, Convertit reads AVIF only, and HEIC stays refused with its current message. Decoding HEIC through Windows' own extensions (option C) would then be a separate decision.

## 6. Steps

Each is its own pull request, linked to #130:

1. This decision, and the licensing record in [licensing.md](../licensing.md).
2. The fixtures and the script that makes them (section 7).
3. The helper's source, build script and CI workflow. A manual run from `main` publishes it as a prerelease with its sources, as the FFmpeg engine is. This step records its size.
4. Pinning it: a lock file, `scripts/fetch_engines.py`, the checks before first use, the notices and the installer.
5. Decoding in Rust through the helper, with its tests.
6. Accepting `.heic`, `.heif` and `.avif` in the app and Explorer's menu, with the notices in English and Arabic.
7. README.

## 7. Fixtures and tests

- Fixtures are made by a script in the repository and committed, as the VP9 fixtures are, because the encoders they need (x265, libaom) are not part of any shipped engine. No downloaded or personal photos are used.
- The HEIC fixtures are tiles encoded with x265 and wrapped by the script in a HEIF container with a grid, rotation and mirroring, and a Display P3 profile. The AVIF fixtures are 8-bit and 10-bit, with and without alpha, with a P3 nclx description, and with several images, a gain map and animation. Damaged and oversized files are made from them.
- Tests check, for each fixture: the output's size and orientation; sampled pixel colours against the pattern the script drew; the alpha of sampled transparent and opaque pixels in PNG and WebP output; that P3 output carries a P3 profile (the source's, or one made from nclx), since sampled colours alone would not show a missing profile; each notice; and the message of each refusal.

## Sources

- https://github.com/strukturag/libheif (licence in `COPYING`; codecs and CMake options in the README; security limits in `libheif/api/libheif/heif_security.h`)
- https://github.com/strukturag/libheif/releases/tag/v1.23.7
- https://github.com/videolan/dav1d (licence in `COPYING`; release notes in `NEWS`)
- https://github.com/strukturag/libde265
- https://www.ffmpeg.org/legal.html
