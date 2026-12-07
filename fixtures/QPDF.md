# qpdf development engine

**Development only.** These steps set up qpdf on a developer machine for local work. They are not a packaging or distribution step. Whether and how Convertit ships qpdf, and which notices go with it, is tracked in issue #9 and in [docs/licensing.md](../docs/licensing.md).

## Pinned artifact

- Release: <https://github.com/qpdf/qpdf/releases/tag/v12.4.3>, the qpdf project's own release
- Asset: `qpdf-12.4.3-msvc64.zip`, the Windows x64 build made with Microsoft Visual C++
- Archive: 28,114,690 bytes (~27 MB), SHA256 `ca71e0cf021ba87613d791ac4c5ce735c10b6e21aee3ed1dae40a87f48cb7e30`. The same digest is listed in the release's `qpdf-12.4.3.sha256`.
- Version: `12.4.3`
- Prepared output: 5 allowlisted files from `qpdf-12.4.3-msvc64/bin/`, 8,314,432 bytes (~8 MB) in total:
  - `qpdf.exe` and its library `qpdf30.dll`;
  - the Microsoft C++ runtime files they load: `msvcp140.dll`, `vcruntime140.dll` and `vcruntime140_1.dll`.

  The other files in `bin/` (`fix-qdf.exe`, `zlib-flate.exe` and runtime libraries that qpdf does not load) are left out.

Exact per-file names, byte lengths and SHA256 values live in `scripts/dev-pdf-engine-lock.json`. The script trusts only that lock.

Observed when the pin was recorded:
- `qpdf --copyright` reports the Apache License 2.0.
- `qpdf --show-crypto` lists `openssl` (the default) and `native`. `qpdf30.dll` contains OpenSSL 3, zlib 1.4 and libjpeg-turbo 3.2.1, built in statically.
- `qpdf30.dll` imports Windows' socket library. That library is part of the OpenSSL code built into it. qpdf itself has no option that reads or writes over a network.

These are observations, not a licensing conclusion. The script copies no licence or notice files.

## 0. Session setup

Run every block below in the same PowerShell session, from the repository root. The download and the prepared engine go into one new GUID-suffixed directory under the user temp directory, outside the repository. Never commit anything from it.

```powershell
$ErrorActionPreference = "Stop"
function Assert-NativeExit {
  if ($LASTEXITCODE -ne 0) { throw "native command failed with exit code $LASTEXITCODE" }
}
$work = Join-Path ([IO.Path]::GetTempPath()) ("convertit-qpdf-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $work | Out-Null
$work
```

## 1. Fetch and check the exact asset

```powershell
gh release download v12.4.3 --repo qpdf/qpdf --pattern "qpdf-12.4.3-msvc64.zip" --dir $work
Assert-NativeExit
$zip = Join-Path $work "qpdf-12.4.3-msvc64.zip"
if ((Get-Item -LiteralPath $zip).Length -ne 28114690) { throw "archive size mismatch" }
if ((Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash.ToLower() -ne "ca71e0cf021ba87613d791ac4c5ce735c10b6e21aee3ed1dae40a87f48cb7e30") { throw "archive sha256 mismatch" }
```

If the asset is gone or its size or hash differs, stop. Do not substitute another build. Changing the pin is a reviewed change to the lock file.

## 2. Prepare the engine directory

`--out` must not exist; its parent (`$work`) must.

```powershell
$pdfEngine = Join-Path $work "pdf-engine"
py -3 -I scripts/prepare_dev_media_engine.py --lock scripts/dev-pdf-engine-lock.json --archive $zip --out $pdfEngine
Assert-NativeExit
```

This is the same script as for FFmpeg, and it works the same way. It checks the archive's exact size and hash before reading it, and copies only the locked files, each one checked. It refuses an existing `--out` and never runs what it extracts. See [FFMPEG.md](FFMPEG.md#2-prepare-the-engine-directory) for the details and for what to do if it fails partway.

Exit code 0 means all 5 files were verified.

## In one step

`scripts/fetch_engines.py` does steps 1 and 2 in one go, and CI uses it. It downloads the asset named in the lock from GitHub over HTTPS, refuses anything larger than the pinned size, and then runs the same checks as `prepare_dev_media_engine.py`. With `--from`, it reads the archive from a folder you already downloaded it to instead. It never replaces an existing folder.

```powershell
py -3 -I scripts/fetch_engines.py pdf --out (Join-Path $work "engines")
Assert-NativeExit
$pdfEngine = Join-Path $work "engines\pdf-engine"
```

The engine lands in `engines\pdf-engine`, the folder name the app looks for next to `convertit.exe`. Without `--out`, it goes to `src-tauri\engines`, which Git ignores; the installer will be built from there.

## 3. Use it

Set `CONVERTIT_PDF_ENGINE_DIR` to the prepared folder before starting the app or running the Rust tests that need qpdf. Convertit verifies every pinned file's size and hash before first use, and refuses a folder holding any other `.exe` or `.dll`. Without the variable, it looks only in a `pdf-engine` folder next to `convertit.exe`.

```powershell
$env:CONVERTIT_PDF_ENGINE_DIR = $pdfEngine
```

## 4. Optional check

```powershell
& (Join-Path $pdfEngine "qpdf.exe") --version | Select-Object -First 1
Assert-NativeExit
```

Expected: `qpdf version 12.4.3`.

The work directory is left in place. It is outside the repository; remove it yourself when you no longer need it.
