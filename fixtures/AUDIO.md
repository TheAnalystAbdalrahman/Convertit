# Audio conversion and compression (issue #25)

Convert turns the audio track of a chosen file into one of four formats. Everything runs
locally with the pinned FFmpeg from [FFMPEG.md](FFMPEG.md). The original file is only read.

## Supported scope

**Inputs:** MP4, M4A and WAV files that FFprobe can read and that have at least one audio
track. A file with several tracks converts the track chosen for it; every other file
converts its first track. Video, subtitles, data streams and chapters are never copied.

**Outputs:**

| Choice | Output | FFmpeg settings | Notes |
|---|---|---|---|
| MP3 | `.mp3` | `libmp3lame -q:a 2` (VBR, about 190 kbit/s for stereo music) | Mono stays mono; more than two channels become stereo. |
| M4A, original quality | `.m4a` | `-c:a copy` | Only for AAC tracks; nothing is re-encoded. |
| MP3, smaller | `.mp3` | `libmp3lame -q:a 6` (VBR, about 115 kbit/s for stereo music) | Usually well under the size of MP3 from the same source. |
| M4A, 128 kbit/s | `.m4a` | `aac -b:a 128k` | A fixed rate, so it is not always smaller than VBR MP3. Channels are kept. |

VBR bit rates depend on the sound: quiet or simple audio takes much less.

**Checks on every result:** before an output is published under its final name, FFprobe
must find exactly one audio stream with the expected codec and channel count. Its length must
match the source track's length (within half a second, or 1% for files longer than 50 seconds). Otherwise
the job fails and the temporary file is removed.

**Larger results:** a compressed result can be larger than its source when the source is
already small, such as AAC at 32 kbit/s turned into MP3. The result then says "It is
larger than the original." The file is still kept, because it may be the format the user
needs; nothing is deleted on their behalf.

Out of scope here: choosing an exact bit rate, changing the sample rate or channel count,
loudness normalization, and MP3, FLAC, Opus or OGG inputs.

## Reproducing the check

The automated check is a Rust test that runs the real engine. It needs the development
engine and the MP4 corpus from [VIDEO.md](VIDEO.md):

```powershell
$env:CONVERTIT_ENGINE_DIR = '<engine-dir>'
$env:CONVERTIT_MP4_CORPUS = '<fixture-dir>'
cargo test --manifest-path src-tauri/Cargo.toml --locked audio_presets
```

`audio_presets_compress_and_report_a_larger_result` does the following:

1. It makes 20 seconds of stereo pink noise as WAV, and as M4A with AAC at 32 kbit/s.
2. It converts the WAV and the corpus file `one_aac.mp4` with MP3, MP3 smaller and M4A 128
   kbit/s. Each result must pass the checks above and decode completely with FFmpeg
   (`-xerror -f null`), as a player would. Each must say "larger" exactly when it takes
   more bytes than its source. Both sizes are measured before the result is published:
   the source's when the job starts, the result's once it has been checked.
3. Every result from the WAV must be under a quarter of the WAV's size, and MP3 smaller must
   be smaller than MP3.
4. The 32 kbit/s M4A is converted to MP3 and must be reported as larger than the original,
   also when the source is moved away while the result is being checked.

Without the two environment variables the test is skipped, as in CI.

To check by hand in the app:

1. Choose a WAV file and convert it with MP3, MP3 smaller and M4A 128 kbit/s. (M4A,
   original quality needs an AAC track, which WAV files do not have.)
2. Choose an MP4 or M4A file with AAC audio and convert it with M4A, original quality.
3. Play each result, and compare the sizes in File Explorer.
4. Convert a small M4A to MP3, and expect "It is larger than the original."
