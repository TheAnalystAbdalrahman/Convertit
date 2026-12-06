# Image conversion and compression (issue #20)

Convertit converts JPEG, PNG and WebP images into any of the three, locally, with the
`image` crate and libwebp. The original file is only read.

## Supported scope

**Inputs:** JPEG (including CMYK), PNG (including 16-bit and transparent) and still WebP
files of at most 256 MB and 100 megapixels. The file's contents decide its type, not its
name. Other images are refused with a reason that names them when they are recognized: GIF,
BMP, TIFF, AVIF, HEIC and animated WebP. A JPEG that ends early, one with a scan whose
coded data stops before its last block even though the file's markers line up, or one with
a colour component that no scan sends, and a WebP
whose parts claim to be longer than the file, are refused as damaged. The JPEG decoder fills
such gaps with grey, so Convertit reads each block's Huffman codes itself, for baseline,
extended and progressive JPEGs, without computing pixels; arithmetic-coded and lossless
JPEGs are refused. A progressive JPEG that ends after a whole scan is converted as the
coarser image it holds, since a progressive file may stop refining early. Anything after a WebP's RIFF data is
ignored, and a WebP with animation chunks is refused as animated even when its header
does not say it is animated. A WebP whose image is not the size its canvas declares, or
that has no image or more than one, is refused as damaged.

**Outputs and presets:**

| Quality | JPEG | WebP | PNG |
|---|---|---|---|
| High | quality 90 | lossy, quality 90 | lossless, normal compression |
| Balanced | quality 80 | lossy, quality 80 | lossless, normal compression |
| Small | quality 65 | lossy, quality 65 | lossless, strongest compression |

PNG is always lossless, so its presets only change how hard it is compressed. WebP output is
at most 16,383 pixels a side and JPEG at most 65,535; a larger image is refused with that
reason. Nothing is resized or edited.

**Orientation:** the image is turned the way its EXIF orientation says it is shown, and
saved upright. The result has the size and orientation the source is displayed with.

**Transparency:** PNG and WebP keep it. JPEG cannot hold it, so transparent and half
transparent pixels are laid on white. An alpha channel with nothing transparent in it may
be dropped from WebP output. Transparency is judged at 8 bits: a 16-bit alpha that rounds
to fully opaque counts as opaque.

**Metadata:** only the pixels and the colour profile (ICC) are kept. All EXIF data,
including location, camera details and orientation (already applied), and XMP and
comments, is left out. 16-bit PNGs stay 16-bit as PNG and become 8-bit in JPEG and WebP.

**Colour:** an RGB profile is kept with RGB pixels, and a grey profile with grey pixels,
which only PNG output keeps grey. Any other profile is left out, because it no longer
describes the pixels: CMYK JPEGs are turned into RGB by the decoder without their profile,
and JPEG and WebP output is always RGB. Without colour management, such colours can shift
slightly. A PNG with a gamma (gAMA) tag other than sRGB's, and no sRGB or profile chunk,
has its pixels re-encoded as sRGB, so it looks the same without the tag. Other PNG colour
chunks (cHRM) are ignored.

**Checks on every result:** before a result is published under a free name next to the
source, it is decoded again. It must be the chosen format, have the source's displayed
width and height, keep transparency exactly when the source has it and the format can hold
it, and look like the source, both laid on white. On a grid of up to 8 by 8 cells, each
at least 4 pixels a side, no cell's average brightness may differ by more than 40 out of
255, and the whole image's average red, green and blue may each differ by at most 64.
Colour is only compared as a whole because lossy formats store it at half resolution and
clip what they rebuild, which can move the colour of tiny, saturated details a lot. Otherwise the job fails and the temporary file is
removed. An existing file is never overwritten.

**Larger results:** a result can be larger than its source, for example a flat PNG turned
into JPEG. The job then reports it as larger, and the file is still kept.

## Fixtures

`images/` holds three small files made by `images/make_fixtures.py` with Pillow:

- `orientation-6.jpg`: 32 by 16 pixels, shown turned clockwise, with a camera name and a
  location in its EXIF data.
- `cmyk.jpg`: a CMYK JPEG with a stand-in CMYK colour profile.
- `animated.webp`: a two-frame animation.

Each has coloured quadrants, so the tests can check where each colour ends up. Every other
test image is generated in the tests.

## Reproducing the check

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --locked image_convert
```

The tests convert generated opaque and transparent images, and the fixtures, with every
format and quality. They check the decoded size, transparency, orientation, colours and
colour profile (kept only when it fits), PNG gamma handling, near-opaque 16-bit alpha,
that EXIF and location data are gone, that damaged, unsupported, animated, oversized and
overrunning inputs fail with their reasons and leave no files behind, that an existing
file is not overwritten, that cancelling leaves nothing, that larger results say so, and
that sources are unchanged.
