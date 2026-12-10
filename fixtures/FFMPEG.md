# FFmpeg engine

These steps set up Convertit's FFmpeg engine, `ffmpeg.exe` and `ffprobe.exe`, on a developer machine, as CI does. It is Convertit's own minimal LGPL build, compiled from source by `.github/workflows/ffmpeg-engine.yml` and published as a prerelease in this repository with its complete source and licence texts. [ffmpeg-packaging.md](../docs/architecture/ffmpeg-packaging.md) explains what it includes and why. Bundling it into the installer is the next step of #10.

## Pinned artifact

- Release: <https://github.com/TheAnalystAbdalrahman/Convertit/releases/tag/engine-ffmpeg-9.1-3>
- Asset: `convertit-ffmpeg-9.1-3-win64.zip`
- Archive: 12,182,959 bytes (~12.2 MB), SHA256 `38fd30e2956a2b43c0dbf2b9300445a9d51792250cc42c0c7d64de41c87677b4`
- Version: FFmpeg 9.1 with LAME 3.100, Convertit build 3, which adds subtitles through libass 0.17.5 with HarfBuzz 15.2.0, FriBiDi 1.0.18 and FreeType 2.15.0 (#132), after build 2's H.264 encoding through Windows Media Foundation and VP8 decoder (#23)
- Prepared output: 2 files from `<asset name without .zip>/bin/`, 31,201,280 bytes (~31 MB) total

Exact per-file names, byte lengths and SHA256 values live in `scripts/dev-media-engine-lock.json`. The scripts trust only that lock. The release also holds `BUILD-INFO.txt`, with the configure line and toolchain, and the notices in `FFmpeg-NOTICES.txt`.

The engine cannot encode VP9, so the two transparent and opaque WebM clips the probe test reads are committed in `fixtures/webm/`, made by `fixtures/webm/make_fixtures.py` with the FFmpeg-Builds engine this lock pinned before. The cutting test's H.264 clip with B-frames needs an encoder the engine lacks, so that clip is skipped and the test says so.

## 0. Session setup

Run every block below in the same PowerShell session, from the repository root. All downloads, the prepared engine and smoke-test outputs go into one new GUID-suffixed directory under the user temp directory, outside the repository. Never commit anything from it.

```powershell
$ErrorActionPreference = "Stop"
function Assert-NativeExit {
  if ($LASTEXITCODE -ne 0) { throw "native command failed with exit code $LASTEXITCODE" }
}
$work = Join-Path ([IO.Path]::GetTempPath()) ("convertit-ffmpeg-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $work | Out-Null
$work
```

## 1. Fetch and check the exact asset

```powershell
gh release download engine-ffmpeg-9.1-3 --repo TheAnalystAbdalrahman/Convertit --pattern "convertit-ffmpeg-9.1-3-win64.zip" --dir $work
Assert-NativeExit
$zip = Join-Path $work "convertit-ffmpeg-9.1-3-win64.zip"
if ((Get-Item -LiteralPath $zip).Length -ne 12182959) { throw "archive size mismatch" }
if ((Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash.ToLower() -ne "38fd30e2956a2b43c0dbf2b9300445a9d51792250cc42c0c7d64de41c87677b4") { throw "archive sha256 mismatch" }
```

If the asset is gone or its size or hash differs, stop. Do not substitute another build; a new engine is a new build number from the workflow, and changing the pin is a reviewed change to the lock file.

## 2. Prepare the engine directory

`--out` must not exist; its parent (`$work`) must.

```powershell
$engine = Join-Path $work "media-engine"
py -3 -I scripts/prepare_dev_media_engine.py --archive $zip --out $engine
Assert-NativeExit
```

The script:

1. Hashes the archive by streaming the same open handle and checks its exact length and SHA256 before reading it as a ZIP.
2. Requires exactly one `bin/` entry per locked file with the locked size; missing or duplicate entries fail and every other entry is ignored.
3. Refuses an existing `--out`, validates the archive before creating anything, then creates the directory and writes each file exclusively, with bounded streaming reads and a SHA256 check per file.
4. Never runs the extracted binaries.

Exit code 0 means both files were verified. Any failure prints `error: ...` and exits nonzero. If a failure happens after the output directory was created, the message says the directory is incomplete; leave its contents for inspection and retry with a new `--out` path.

## In one step

`scripts/fetch_engines.py` does steps 1 and 2 in one go, and CI uses it. It downloads the asset named in the lock from GitHub over HTTPS, refuses anything larger than the pinned size, and then runs the same checks as `prepare_dev_media_engine.py`. With `--from`, it reads the archive from a folder you already downloaded it to instead. It never replaces an existing folder.

```powershell
py -3 -I scripts/fetch_engines.py media --out (Join-Path $work "engines")
Assert-NativeExit
$engine = Join-Path $work "engines\engine"
```

The engine lands in `engines\engine`, the folder name the app looks for next to `convertit.exe`. Without `--out`, it goes to `src-tauri\engines`, which Git ignores.

## 3. Optional manual checks

```powershell
$ff = Join-Path $engine "ffmpeg.exe"
$fp = Join-Path $engine "ffprobe.exe"
& $ff -version | Select-Object -First 1
Assert-NativeExit
& $fp -version | Select-Object -First 1
Assert-NativeExit
```

Local smoke test: generate one synthetic MPEG-4 video with AAC audio, then convert its selected audio stream to MP3 with `libmp3lame` and stream-copy the same AAC stream to M4A. Local file inputs are read with `-protocol_whitelist file,pipe`, and `ffmpeg` runs with `-nostdin`.

```powershell
$smoke = Join-Path $work "smoke"
New-Item -ItemType Directory -Path $smoke | Out-Null
$mp4 = Join-Path $smoke "synthetic.mp4"
$mp3 = Join-Path $smoke "synthetic.mp3"
$m4a = Join-Path $smoke "synthetic.m4a"
& $ff -hide_banner -loglevel error -nostdin -n -f lavfi -i "testsrc=size=320x240:rate=25:duration=1" -f lavfi -i "sine=frequency=440:duration=1" -map 0:v:0 -map 1:a:0 -c:v mpeg4 -c:a aac -shortest $mp4
Assert-NativeExit
& $ff -hide_banner -loglevel error -nostdin -n -protocol_whitelist "file,pipe" -i $mp4 -map 0:a:0 -c:a libmp3lame $mp3
Assert-NativeExit
& $ff -hide_banner -loglevel error -nostdin -n -protocol_whitelist "file,pipe" -i $mp4 -map 0:a:0 -c:a copy $m4a
Assert-NativeExit
foreach ($f in $mp4, $mp3, $m4a) {
  if (-not (Test-Path -LiteralPath $f -PathType Leaf)) { throw "missing output: $f" }
  & $fp -hide_banner -v error -protocol_whitelist "file,pipe" -show_entries "stream=codec_name,codec_type,duration" -of compact $f
  Assert-NativeExit
}
```

Expected: `synthetic.mp4` has an `mpeg4` video stream and an `aac` audio stream; `synthetic.mp3` has a single `mp3` audio stream; `synthetic.m4a` has a single `aac` audio stream. Every stream is approximately 1 second long; small differences (up to about 0.1 s) from encoder delay and padding are expected.

The work directory is left in place for inspection. It is outside the repository; remove it yourself when you no longer need it.
