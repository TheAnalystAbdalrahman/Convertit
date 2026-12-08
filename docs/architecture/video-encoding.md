# Video encoding decision

- Status: Decided 2026-12-08 by the project owner.
- Tracking: #23 (convert and compress common video formats). #132 (subtitles) builds on it.
- Scope: which video encoder Convertit uses, what the engine gains for it, and the rules every video conversion follows. This document makes no legal determination.

## 1. Problem

Convertit's engine (`engine-ffmpeg-9.1-1`, docs/architecture/ffmpeg-packaging.md section 5) decodes H.264, HEVC, MPEG-4 Part 2 and VP9, but its only video encoder is MPEG-4 Part 2, kept to make test fixtures. The build is LGPL-2.1-or-later, so libx264 and libx265 (GPL) are out. #23 needs an encoder that compresses well, plays on common devices, and keeps the engine LGPL.

## 2. Options considered

| Option | For | Against |
|---|---|---|
| **H.264 through Windows Media Foundation (`h264_mf`)** | Windows supplies the encoder: no new third-party code, source or notices in the engine. MP4 with H.264 and AAC plays almost everywhere. | Windows N editions need the Media Feature Pack. Fewer tuning options than x264. |
| VP9 and Opus in WebM (libvpx, libopus) | Royalty-free; BSD licences. | Two more libraries to build and credit; slow encoding; WebM plays in fewer places than MP4. |
| AV1 (SVT-AV1) | Smallest files; BSD with the AOM patent licence. | One more library; many devices and Windows set-ups cannot play AV1 without an add-on. |
| OpenH264 built from source | BSD. | Cisco's patent licence covers only Cisco's own binaries, which must be downloaded separately; Convertit works offline. |
| MPEG-4 Part 2 (already built) | No engine change. | Poor compression for a "compress" tool; old format. |

## 3. Decision

Video outputs are **MP4 with H.264 from `h264_mf` in software mode, and AAC audio** from FFmpeg's own encoder.

- `-hw_encoding 0` always. Hardware encoders are out of scope for #23 until a separate experiment validates them. In software mode FFmpeg asks Windows only for synchronous (software) encoders.
- FFmpeg loads `mfplat.dll` when the encoder starts, so `ffmpeg.exe` still runs on a Windows without Media Foundation. A conversion there fails with a clear message that names the Media Feature Pack; other tools are unaffected.
- The default H.264 profile is kept. On a 1080p test clip at 3 Mbit/s, the Main and High profiles produced the same SSIM (0.970) as the default, so they add nothing but compatibility risk.
- `-rate_control u_vbr` with a target bitrate. The bitrate landed within 1% of the target in local tests, which keeps sizes predictable.

## 4. What the engine gains (build 2)

| Kind | Added | Why |
|---|---|---|
| Configure | `--enable-mediafoundation` | Needed by `h264_mf`; `--disable-autodetect` keeps it off otherwise. |
| Encoder | `h264_mf` | The video encoder. |
| Decoder | `vp8` | WebM inputs often hold VP8. |

Nothing else changes. Inputs whose video FFmpeg cannot decode (AV1 needs a hardware decoder in FFmpeg's own build) are refused before the job starts, with a message naming the codec. The build PR runs the smoke test on `windows-2025` with an H.264 encode. If that runner has no Media Foundation H.264 encoder, the PR says so and the CI tests that need it are adjusted there.

Licensing: FFmpeg's Media Foundation wrapper is part of FFmpeg (LGPL). The H.264 encoder itself is a Windows component, licensed to the user with Windows. The codec patent review in docs/architecture/ffmpeg-packaging.md section 8 adds two items for #23: the VP8 decoder, and H.264 encoding through Windows.

## 5. Conversion rules

Presets (`b/p/f` is bits per pixel per frame of the output picture):

| Preset | Video target | Cap |
|---|---|---|
| Balanced (default) | 0.08 b/p/f | at most 85% of the source video bitrate |
| Smaller file | 0.045 b/p/f | at most 60% of the source video bitrate |

- The target is clamped to between 250 kbit/s and 20 Mbit/s. When the source bitrate is unknown, only the clamp applies.
- Optional resolution cap: 1080p, 720p or 480p, applied to the shorter side so portrait video is treated like landscape.
- Video is never upscaled: the output picture is the source's, scaled down only to meet the cap, with the aspect ratio kept and both sides rounded down to even numbers (H.264 4:2:0 needs them).
- Rotation metadata is applied by FFmpeg's automatic rotation, so the output stands upright without a rotation flag.
- Variable frame rate stays variable: timestamps are passed through, frames are not duplicated or dropped to force a constant rate.
- A keyframe at least every 2 seconds.

Streams:
- Every audio track is kept, in order. AAC, MP3, AC-3 and E-AC-3 tracks are copied. Other audio is encoded to AAC at 160 kbit/s (stereo) or 384 kbit/s (more channels).
- A source with no audio gives an output with no audio.
- Subtitle, data and attachment streams are not carried. The job result lists each dropped stream, with its kind and codec, so the drop is visible. Extracting or burning in subtitles is #132.
- Only the first video stream is converted; cover-art pictures are not video and are dropped with the same notice.

Checks after each conversion (with FFprobe, before the output is kept):
- One H.264 video stream, and the same number of audio streams as the source.
- Duration within 0.25 s or 0.5% of the source, whichever is larger.
- Width and height no larger than the source's (after rotation).
- An output larger than its source is kept but flagged in the results.

Cancelling stops the engine within two seconds and removes the partial output, as for audio.

## 6. Not decided here

WebM or AV1 outputs, hardware encoding, trimming and joining (stage 5), and filters. Each needs its own decision.
