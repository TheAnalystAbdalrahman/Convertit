# HEIC and AVIF fixtures (issue #130)

Small HEIC and AVIF files for the tests of Convertit's HEIC and AVIF reading
(docs/architecture/heif-avif-decoding.md). They are made by `fixtures/heif/make_heif_fixtures.py`
and committed, because the encoders they need, x265 and libaom, are not part of any engine
Convertit ships. No downloaded or personal photos are used.

The script has FFmpeg encode each picture, then writes the HEIF container itself, so that each
file holds exactly the structure a test needs. Only `animated.avif` is FFmpeg's own output.

Every picture but two shows four quadrants: red top left, green top right, blue bottom left
and white bottom right. The red is (255, 0, 0) in the picture's own colour space. Sizes are
as displayed, after rotation and mirroring.

| File | Size shown | What it tests |
|---|---|---|
| `grid-rotated.heic` | 112 × 176 | An iPhone-like photo: a 3 by 2 grid of 64-pixel HEVC tiles, cropped to 176 × 112, turned a quarter clockwise (`irot` 3). Display P3, as an ICC profile (`display-p3.icc`) beside an nclx description (primaries 12, transfer 13, matrix 6). Shown: blue top left, red top right, white bottom left, green bottom right. |
| `mirrored.heic` | 48 × 64 | One 64 × 48 HEVC image mirrored left to right (`imir` 1, as libheif reads it), then turned a quarter clockwise (`irot` 3). Shown: white top left, green top right, blue bottom left, red bottom right. |
| `gain-map.heic` | 64 × 48 | One HEVC image with an Apple HDR gain map (`urn:com:apple:photo:2020:aux:hdrgainmap`, 32 × 24 grey) as an auxiliary image. |
| `alpha-10bit.avif` | 64 × 48 | A 10-bit AV1 image with a 10-bit alpha layer: the left half is opaque, the top right is half transparent (128 of 255) and the bottom right fully transparent. |
| `p3-nclx.avif` | 64 × 48 | An 8-bit AV1 image in Display P3, described by nclx only (12, 13, 6), with no ICC profile. |
| `several.avif` | 64 × 48 | Two top-level images. The first is all blue; the primary image is the second, with the quadrants. |
| `hdr-pq.avif` | 64 × 48 | nclx BT.2020 with the PQ curve (9, 16, 9): HDR, which Convertit refuses. |
| `animated.avif` | 64 × 48 | FFmpeg's animated AVIF: three frames, red then blue, then blue. Its still primary image is the first frame, all red. Not quadrants. |
| `damaged.avif` | — | `p3-nclx.avif` with its last 40 bytes cut off, inside the coded picture. |
| `oversized.heic` | — | `mirrored.heic` whose image claims to be 20,000 × 10,000 pixels (200 megapixels). |
| `display-p3.icc` | — | The Display P3 profile in `grid-rotated.heic`: ICC version 4, Display P3 primaries and white point adapted to D50, and sRGB's tone curve. The script computes it, so no third-party profile is copied. |

Pictures are coded as 4:2:0 at high quality (`-crf 8`), so sampled colours are close to, not
exactly, the drawn ones; sample away from the quadrant edges.

## Regenerate

From `fixtures/heif`, with Python 3.9 or later, Pillow, and a full FFmpeg build with libx265
and libaom on PATH (these were made with Pillow 12.0.0 and the gyan.dev FFmpeg 9.0 full
build):

```powershell
python make_heif_fixtures.py
```

The output is not byte-for-byte reproducible across encoder versions. Check the result with an
independent reader before committing it, for example ImageMagick with libheif: the sizes and
quadrant colours above must hold.

## The pinned helper

These fixtures test Convertit's HEIC and AVIF helper, `convertit-heif.exe`, which
`.github/workflows/heif-engine.yml` builds from source and publishes.

- Release: <https://github.com/TheAnalystAbdalrahman/Convertit/releases/tag/engine-heif-1.23.7-2>
- Asset: `convertit-heif-1.23.7-2-win64.zip`
- Archive: 2,837,450 bytes (~2.8 MB), SHA256 `e044c93a430d0f63b71ece0130e5dd07f7f4c1203fdd9f48ee7c2594798ce6a5`
- Version: libheif 1.23.7 with dav1d 1.5.5 and FFmpeg 9.1's HEVC decoder, Convertit build 2,
  which adds `FFmpeg-NOTICES.txt` (#231)
- Prepared output: `convertit-heif.exe` from `<asset name without .zip>/bin/`, 7,363,584 bytes
  (~7.0 MiB)

`scripts/dev-heif-engine-lock.json` holds its size and SHA256, and the scripts trust only that
lock. The release also holds `BUILD-INFO.txt`, with the configure options and toolchain, the
licence texts, and the complete corresponding source.

To fetch it and run it on every fixture, from the repository root:

```powershell
python -I scripts/fetch_engines.py heif --out "$env:TEMP\convertit-engines"
python -I scripts/check_heif_helper.py "$env:TEMP\convertit-engines\heif-engine\convertit-heif.exe" fixtures/heif
```

It refuses to replace an existing `heif-engine` folder there. Set `CONVERTIT_HEIF_ENGINE_DIR` to the
`heif-engine` folder for the tests that run the pinned helper.
