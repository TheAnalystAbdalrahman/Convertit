# Subtitles decision

- Status: Proposed 2026-12-09, for the project owner to confirm.
- Tracking: #132 (extract subtitles from videos or burn them in). It builds on #23 (docs/architecture/video-encoding.md).
- Scope: what the engine gains for subtitles, where fonts come from, how text files in other encodings are read, how file paths reach FFmpeg's filters, and the rules for extracting and burning in. This document makes no legal determination.

## 1. Problem

The pinned engine (`engine-ffmpeg-9.1-2`) reads subtitle tracks' details through its demuxers, but it has no subtitle decoders, encoders or muxers, and no `subtitles` filter. Its `-filters`, `-decoders` and `-muxers` lists were checked on 2026-12-09: no `subtitles`, `ass` or `overlay` filter, no subtitle decoder, and no `srt`, `ass` or `webvtt` muxer. FFmpeg's `subtitles` filter needs libass. libass shapes text with HarfBuzz, orders right-to-left text with FriBiDi, and draws glyphs with FreeType. So #132 needs a new engine build (build 3).

## 2. Options considered

| Option | For | Against |
|---|---|---|
| **libass with HarfBuzz, FriBiDi and FreeType, statically linked into `ffmpeg.exe`** | FFmpeg's own `subtitles` filter. Shapes Arabic and other scripts and orders right-to-left text. Reads ASS styles and fonts embedded in Matroska files. | Four more libraries to build, pin and credit; a larger `ffmpeg.exe`. |
| Draw subtitles in Convertit and overlay them as pictures | No engine change. | Convertit would need its own text shaping, right-to-left ordering and ASS styling. |
| `drawtext` filter | Smaller. | Needs FreeType and HarfBuzz anyway; no ASS styling and no cue timing from a subtitle file. |

## 3. Decision

The engine gains libass, HarfBuzz, FriBiDi and FreeType, built from source by `scripts/build_ffmpeg.sh` like LAME, with each tarball's SHA-256 pinned. Each is the latest stable release when the build PR is made, recorded in that PR and in `BUILD-INFO.txt`.

| Library | Licence | Built with |
|---|---|---|
| libass | ISC | DirectWrite font provider only; no fontconfig, no libunibreak |
| HarfBuzz | MIT ("Old MIT") | FreeType support; no GLib, ICU, Cairo or Graphite |
| FriBiDi | LGPL-2.1-or-later | the library only |
| FreeType | FreeType License (FTL), one of its two licence choices | no zlib, PNG, bzip2, Brotli or HarfBuzz |

The engine stays LGPL-2.1-or-later: none of these needs `--enable-gpl` or `--enable-version3`. The notices in docs/architecture/ffmpeg-packaging.md section 7 gain each library's licence text. FreeType's licence asks for a credit in the documentation, which goes in `THIRD-PARTY-NOTICES.txt`. FriBiDi's source is offered with the rest, in the release (section 6 there).

Components added to the configure list (docs/architecture/ffmpeg-packaging.md section 5):

| Kind | Added | Why |
|---|---|---|
| Configure | `--enable-libass` | The `subtitles` filter. |
| Configure | `--disable-iconv` | Text encodings are converted by Convertit (section 5), so the engine does not depend on the toolchain's iconv. |
| Filters | `subtitles`, `overlay` | Burning in text tracks, and picture tracks. |
| Decoders | `ass`, `ssa`, `subrip`, `movtext`, `webvtt` | Text tracks: read to burn in, and `mov_text` converted for extraction. |
| Decoders | `pgssub`, `dvdsub`, `dvbsub` | Picture tracks (Blu-ray, DVD, DVB), to burn in. |
| Encoders | `subrip`, `ass`, `webvtt`, `movtext` | `subrip` turns `mov_text` into `.srt`. The others make test fixtures, like `mpeg4`. FFmpeg's `dvdsub` encoder takes only pictures, so it cannot make a picture-track fixture from text; such fixtures are committed instead. |
| Demuxers | `srt`, `ass`, `webvtt` | External subtitle files, and reading back extracted ones. |
| Muxers | `srt`, `ass`, `webvtt` | Extracted files. |
| Muxers | `matroska` | Test fixtures with subtitle tracks; `webm` takes only WebVTT. |

configure also turns on the `pgs_frame_merge` bitstream filter, which the Matroska muxer needs. The build checks that its components are exactly the list, as now. The build's smoke test on `windows-2025` burns an Arabic and a Latin line into a test clip, and copies a SubRip track into Matroska and back out unchanged. `ffmpeg.exe` must still import only Windows' own DLLs: libass's DirectWrite font lookup links `gdi32.dll`, and loads `dwrite.dll` itself when it starts.

Build 3 as first built (versions pinned in `scripts/build_ffmpeg.sh`): FreeType 2.15.0, HarfBuzz 15.2.0, FriBiDi 1.0.18 and libass 0.17.5. `ffmpeg.exe` grows from 12.7 MB to about 15.7 MB, and `ffprobe.exe` from 12.5 MB to about 15.5 MB, since it links libavfilter through the `lavfi` input device.

## 4. Fonts

- Fonts come from Windows, through DirectWrite: the fonts installed for all users and for the current user. Fonts attached to a Matroska file are used for that file's tracks, when the attachment has a file name and a font MIME type (FFmpeg skips other attachments); fonts embedded in an ASS script are used too. Nothing is downloaded, and Convertit ships no fonts.
- When a style names a font Windows does not have, or a font lacks a character, libass asks DirectWrite for a fallback font that has it. Every supported Windows version has fonts with Arabic, Hebrew and other right-to-left scripts, such as Arial, Segoe UI and Tahoma.
- SubRip and WebVTT files have no styles, so FFmpeg's default style applies: white text with a black outline at the bottom, sized to the picture.

## 5. Text encodings of external files

An external `.srt` or `.ass` file may not be UTF-8. FFmpeg's own conversion (`charenc`) needs iconv, and what iconv offers depends on the toolchain, so build 3 passes `--disable-iconv` and Convertit reads the file itself instead:

1. A byte-order mark says UTF-8, UTF-16LE or UTF-16BE.
2. Without one, a file with NUL bytes is UTF-16, since subtitle text has none. Its timing lines and numbers are ASCII, and each ASCII character puts a NUL byte on one side: at an odd offset in UTF-16LE, at an even one in UTF-16BE. The side with more NUL bytes decides. Other characters can put a NUL on the other side (U+3000, U+4E00, and the second half of an emoji such as U+1F600), but the timing lines outnumber them in any real file. The text must then decode as UTF-16 with no unpaired surrogate, or the file is refused; so is a file with as many NUL bytes on each side.
3. Without NUL bytes, a file that is valid UTF-8 is UTF-8.
4. Otherwise the file is read in the Windows code page the user chooses, by default Windows' own ANSI code page (on Arabic Windows, Windows-1256). The choices are the Windows-125x code pages. Windows does the decoding (`MultiByteToWideChar`, failing on bytes the code page does not define).

Convertit writes the text as UTF-8 to a temporary file next to the output, gives that file to FFmpeg, and removes it when the job ends, whether it succeeds, fails or is cancelled. A file larger than 10 MB, or one that cannot be decoded, is refused with a message. Tracks inside video files are not converted: FFmpeg's subtitle decoders give their text as UTF-8.

## 6. File paths in filter arguments

The `subtitles` filter takes the subtitle file's path inside the filter graph text. One tested function, `filter_path` in Rust, builds that text, and no call site formats a path itself. It escapes two levels, as FFmpeg's filter documentation describes:

1. The option value: `\`, `'` and `:` get a backslash.
2. The filter graph: `\`, `'`, `[`, `]`, `,` and `;` get a backslash.

At both levels a space, tab, carriage return or line feed at either end of the value gets a backslash too, because FFmpeg trims those from the ends of a token.

FFmpeg is started without a shell, so there is no third level. Unit tests cover each special character. Engine tests burn in from files whose paths hold an apostrophe, a colon after the drive letter, brackets, commas, a semicolon, spaces, and Arabic and Chinese characters.

## 7. Extracting

- Text tracks are saved next to the video, named so that players find them: `film.ar.srt` from the track's language, or `film.srt` without one, with ` (1)` and so on added before the extension if the name is taken. The source is only read.
- SubRip is saved as `.srt`, ASS and SSA as `.ass`, and WebVTT (in Matroska and WebM) as `.vtt`, by copying the track without converting it. MP4's `mov_text` is converted to `.srt`, which keeps its text and timing but not its styling. Matroska's text tracks are UTF-8 by its specification, and FFmpeg's decoders give text as UTF-8. The output is checked to be UTF-8 all the same.
- FFmpeg 9.1 does not read WebVTT tracks inside MP4 (`wvtt`): among text tracks, its MP4 reader knows only `mov_text`, closed captions (`c608`) and TTML (`stpp`, `dfxp`). WebVTT in MP4, closed captions and TTML are outside #132's formats, and the engine has no decoder for them. FFmpeg reports closed captions and TTML as subtitle streams with a codec; a WebVTT track in MP4 has no codec and appears as a data stream tagged `wvtt`. Such tracks are listed, by codec or by that tag, as ones Convertit cannot read, for extracting or burning in.
- Picture tracks (PGS, DVD and DVB) cannot become text without character recognition, which Convertit does not do. They are listed, and choosing one to extract says so; they can be burned in.
- The output is checked before it is saved: one subtitle stream of the expected format, as many cues as the source track (not counting the empty samples MP4 uses to clear the screen), and valid UTF-8. A failure, or a cancel, removes the temporary file.

## 8. Burning in

- The user chooses one track of the video, or an external `.srt` or `.ass` file. Forced and default tracks are marked in the list.
- The output is a conversion by the rules of docs/architecture/video-encoding.md: MP4, H.264 from `h264_mf`, the same presets and size cap, and every audio track kept. Other subtitle tracks are left out, and the result says so.
- Text tracks are drawn after scaling, so the text is sharp at the output size. FFmpeg's automatic rotation runs first, so subtitles are drawn on the upright picture.
- Picture tracks are overlaid at the source size, before scaling. A picture track on a turned video is refused, because its pictures are laid out for the stored, unturned frame.
- Cues after the video ends are not shown. The output's length is checked against the video's, as in #23.

## 9. PRs

1. This decision record.
2. The engine recipe: the libraries and components above, with the smoke test (`build:`). Then the owner runs the FFmpeg engine workflow from `main` for build 3.
3. Pin build 3, with its notices (`build:`).
4. Backend: list subtitle tracks and extract text ones, as a job.
5. Backend: burn in, with `filter_path`, the encoding conversion and their tests.
6. The Convert page's subtitle choices, in English and Arabic.
7. The README (Closes #132).

## 10. Not verified yet

- That every supported Windows version's DirectWrite fallback finds an Arabic font for a style that names a Latin-only font. The build PR's smoke test checks `windows-2025` only.
- A manual visual check of burned Arabic and Latin subtitles, which #132 asks for.
