# FFmpeg development engine

**Development only.** These steps set up FFmpeg/FFprobe on a developer machine for local work. They are not a packaging, bundling or distribution step, and nothing here is a runtime dependency of the app. Whether and how Convertit ships an engine, and which notices must accompany it, is tracked in issue #10 and is not resolved by this document.

## Pinned artifact

- Release: <https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/tag/autobuild-2026-12-04-12-45>
- Asset: `ffmpeg-n9.1-10-g918444b930-win64-lgpl-shared-9.1.zip`
- Archive: 82,802,849 bytes (~80 MB), SHA256 `a10520afb9358a049ced472f598f4bbefbdf57ae38e0c49e6474518375e264cd`
- Version: `n9.1-10-g918444b930-20261204`
- Prepared output: 9 allowlisted files from `<asset name without .zip>/bin/`, 162,174,976 bytes (~162 MB) total

Exact per-file names, byte lengths and SHA256 values live in `scripts/dev-media-engine-lock.json`. The script trusts only that lock.

Observed when the pin was recorded: the configuration printed by `-version` contains no `--enable-gpl` or `--enable-nonfree` flags, and the archive contains a `LICENSE.txt`. These are observations, not a licensing or permissions conclusion. The script does not copy `LICENSE.txt` or any other notice; that decision belongs to issue #10.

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
gh release download autobuild-2026-12-04-12-45 --repo FFmpeg-Builds/FFmpeg-Builds --pattern "ffmpeg-n9.1-10-g918444b930-win64-lgpl-shared-9.1.zip" --dir $work
Assert-NativeExit
$zip = Join-Path $work "ffmpeg-n9.1-10-g918444b930-win64-lgpl-shared-9.1.zip"
if ((Get-Item -LiteralPath $zip).Length -ne 82802849) { throw "archive size mismatch" }
if ((Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash.ToLower() -ne "a10520afb9358a049ced472f598f4bbefbdf57ae38e0c49e6474518375e264cd") { throw "archive sha256 mismatch" }
```

Autobuild releases can be pruned upstream. If the asset is gone or its size or hash differs, stop. Do not substitute another build; changing the pin is a reviewed change to the lock file.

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

Exit code 0 means all 9 files were verified. Any failure prints `error: ...` and exits nonzero. If a failure happens after the output directory was created, the message says the directory is incomplete; leave its contents for inspection and retry with a new `--out` path.

## In one step

`scripts/fetch_engines.py` does steps 1 and 2 in one go, and CI uses it. It downloads the asset named in the lock from GitHub over HTTPS, refuses anything larger than the pinned size, and then runs the same checks as `prepare_dev_media_engine.py`. With `--from`, it reads the archive from a folder you already downloaded it to instead. It never replaces an existing folder.

```powershell
py -3 -I scripts/fetch_engines.py media --out (Join-Path $work "engines")
Assert-NativeExit
$engine = Join-Path $work "engines\engine"
```

The engine lands in `engines\engine`, the folder name the app looks for next to `convertit.exe`. Without `--out`, it goes to `src-tauri\engines`, which Git ignores. This FFmpeg build is not cleared for bundling: see #10.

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
