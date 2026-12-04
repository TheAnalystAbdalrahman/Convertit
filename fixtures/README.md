# Fixtures

## Synthetic audio fixtures

`scripts/make_audio_fixtures.py` generates small deterministic WAV files for offline FFprobe, conversion and file-safety tests. It needs Python 3.9+ and the standard library only; FFmpeg is not required. No generated files are committed, and no recorded or downloaded audio is used.

| File | Size | Sample rate | Channels | Format | Frames | Duration | Content |
|---|---|---|---|---|---|---|---|
| `tone_mono_8k.wav` | 8044 B | 8000 Hz | 1 | PCM s16le | 4000 | 0.5 s | 500 Hz square wave, +/-8000, starts high |
| `stereo_lr_differ_16k.wav` | 16044 B | 16000 Hz | 2 | PCM s16le | 4000 | 0.25 s | left: 250 Hz square +/-8000; right: 1000 Hz square +/-4000 |
| `invalid_header.wav` | 24 B | n/a | n/a | n/a | n/a | n/a | `fmt ` chunk declares 16 bytes but holds 4; no `data` chunk |
| `manifest.json` | varies | | | | | | expected properties and SHA256 of the three WAVs |

Valid files use the canonical 44-byte PCM header followed by interleaved s16le samples, left channel first. Samples use integer arithmetic only, so bytes and hashes are identical on every platform. Probing `invalid_header.wav` must produce an error, not a crash, hang or guessed stream.

`manifest.json` is UTF-8 JSON with sorted keys, two-space indent and LF endings. Each entry has `name`, `size_bytes`, `sha256` and an `expected` object holding the table's properties (`valid`, `codec`, `sample_rate`, `channels`, `sample_width_bits`, `frames`, `duration_seconds`, `description`). `codec` uses the FFprobe `codec_name` spelling. The invalid entry has only `valid: false` and `description`.

### Generate

Run from the repository root in PowerShell. The GUID suffix makes each destination new and unique to this session:

```powershell
$id = [guid]::NewGuid().ToString("N")
$a = Join-Path $env:TEMP "convertit-audio-$id-a"
$b = Join-Path $env:TEMP "convertit-audio-$id-b"
python scripts/make_audio_fixtures.py --out $a
python scripts/make_audio_fixtures.py --out $b
```

`--out` must not exist; its parent must. Any existing entry (file, directory, symlink, junction) is refused and nothing is changed. Every file is opened with exclusive creation, so nothing is overwritten. Exit status: `0` success, `1` a write failed, `2` unusable path or bad arguments.

If a write fails (exit 1), the printed directory is incomplete even if it contains `manifest.json`; do not use it. Fix the cause (disk space, permissions, a lock held by antivirus or indexing), then choose a new destination, for example by generating a fresh `$id`, and rerun. The incomplete directory is left in place for inspection.

### Verify

```powershell
# 1. Each file matches its manifest hash: every line must start with True
$manifest = Get-Content -LiteralPath (Join-Path $a "manifest.json") -Raw | ConvertFrom-Json
foreach ($f in $manifest.files) {
    $hash = (Get-FileHash -LiteralPath (Join-Path $a $f.name) -Algorithm SHA256).Hash
    "{0}  {1}" -f ($hash -eq $f.sha256), $f.name
}
# 2. Determinism: the two manifests are identical (prints True)
(Get-FileHash -LiteralPath (Join-Path $a "manifest.json")).Hash -eq (Get-FileHash -LiteralPath (Join-Path $b "manifest.json")).Hash
# 3. Refusal: rerunning on an existing path prints an error, then 2
python scripts/make_audio_fixtures.py --out $a; $LASTEXITCODE
# 4. Optional, if FFprobe is installed: expect pcm_s16le, 16000, 2
ffprobe -v error -show_entries stream=codec_name,sample_rate,channels -of default=nw=1 (Join-Path $a "stereo_lr_differ_16k.wav")
```

The same FFprobe command on `invalid_header.wav` should exit non-zero.

### Clean up

Remove only the four known files, then the directory itself; `[IO.Directory]::Delete` is not recursive and fails if anything unexpected remains:

```powershell
$names = "tone_mono_8k.wav", "stereo_lr_differ_16k.wav", "invalid_header.wav", "manifest.json"
foreach ($d in $a, $b) {
    foreach ($n in $names) { Remove-Item -LiteralPath (Join-Path $d $n) }
    [IO.Directory]::Delete($d)
}
```
