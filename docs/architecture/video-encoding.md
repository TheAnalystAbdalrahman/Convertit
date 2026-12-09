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
| VP9 and Opus in WebM (libvpx, libopus) | Offered royalty-free by their developers; BSD licences. | Two more libraries to build and credit; slow encoding; WebM plays in fewer places than MP4. |
| AV1 (SVT-AV1) | Smallest files; BSD, with a patent licence offered by the Alliance for Open Media. | One more library; many devices and Windows set-ups cannot play AV1 without an add-on. |
| OpenH264 built from source | BSD. | Cisco offers its patent licence only for the binaries it distributes, which are downloaded from Cisco; Convertit works offline and builds from source. |
| MPEG-4 Part 2 (already built) | No engine change. | Poor compression for a "compress" tool; old format. |

## 3. Decision

Video outputs are **MP4 with H.264 from `h264_mf` in software mode, and AAC audio** from FFmpeg's own encoder.

- `-hw_encoding 0` always. Hardware encoders are out of scope for #23 until a separate experiment validates them. In software mode FFmpeg asks Windows only for synchronous (software) encoders.
- FFmpeg loads `mfplat.dll` when the encoder starts, so `ffmpeg.exe` still runs on a Windows without Media Foundation; other tools are unaffected. A video conversion there fails. FFmpeg's own lines for this ("DLL mfplat.dll failed to open", "could not initialize MediaFoundation", "could not find any MFT for the given media type", "could not create MFT") do not say what to do, so Convertit replaces them with its own message, which names Windows' Media Feature Pack.
- The default H.264 profile is kept. On a 1080p test clip at 3 Mbit/s, the Main and High profiles produced the same SSIM (0.970) as the default, so they add nothing but compatibility risk.
- `-rate_control u_vbr` with a target bitrate. The bitrate landed within 1% of the target in local tests, which keeps sizes predictable.

## 4. What the engine gains (build 2)

| Kind | Added | Why |
|---|---|---|
| Configure | `--enable-mediafoundation` | Needed by `h264_mf`; `--disable-autodetect` keeps it off otherwise. |
| Encoder | `h264_mf` | The video encoder. |
| Decoder | `vp8` | WebM inputs often hold VP8. |

Nothing else changes. Inputs whose video FFmpeg cannot decode (AV1 needs a hardware decoder in FFmpeg's own build) are refused before the job starts, with a message naming the codec. The build PR runs the smoke test on `windows-2025` with an H.264 encode, and a missing encoder fails it. No video test is skipped because of a missing encoder. If that runner has none, the build PR stops there, and the project owner decides how CI gets one, before anything depends on it.

Licensing: FFmpeg's Media Foundation wrapper is part of FFmpeg (LGPL), so the engine's licence does not change. The H.264 encoder itself is a Windows component, not part of the engine. Whether any patent licence is needed is left open, as for the rest of the engine: the codec patent review in docs/architecture/ffmpeg-packaging.md section 8 adds two items for #23, the VP8 decoder and H.264 encoding through Windows.

## 5. Conversion rules

Presets (`b/p/f` is bits per pixel per frame of the output picture):

| Preset | Video target | Cap |
|---|---|---|
| Balanced (default) | 0.08 b/p/f | at most 85% of the source video bitrate |
| Smaller file | 0.045 b/p/f | at most 60% of the source video bitrate |

The video bitrate is worked out in this order:
1. Frames a second: the stream's average frame rate; if FFprobe gives none, its nominal rate; a rate above 240 counts as unknown, and an unknown rate counts as 30. The result is kept between 1 and 60, since faster video needs little more data a second.
2. Target: b/p/f × output width × output height × frames a second.
3. Cap: the source video bitrate is the stream's own, as FFprobe reports it. If it has none, as in many Matroska files, it is estimated: the file's size in bits over its length, less each audio track's bitrate (160 kbit/s for a track that reports none). The target is lowered to the preset's share of it. If neither is known, no cap applies.
4. Clamp: the result is kept between 250 kbit/s and 20 Mbit/s. The floor wins over the cap, so a source below the floor can give a larger output, which is then flagged (below).

- Optional resolution cap: 1080p, 720p or 480p, applied to the shorter side so portrait video is treated like landscape.
- Video is never upscaled: the output picture is the source's, scaled down only to meet the cap, with the aspect ratio kept and both sides rounded down to even numbers (H.264 4:2:0 needs them).
- Rotation metadata is applied by FFmpeg's automatic rotation, so the output stands upright without a rotation flag. A 90° or 270° rotation swaps the stored sides, so the planned size is that of the upright picture: a 1920×1080 source turned 90° is planned, and checked, as 1080×1920. The cap and the rounding above apply to the upright picture.
- Variable frame rate stays variable: timestamps are passed through, frames are not duplicated or dropped to force a constant rate.
- A keyframe at least every 2 seconds.

Streams:
- Every audio track is kept, in order. AAC, AC-3 and E-AC-3 tracks are copied. MP3 is copied only at a sample rate of 16 kHz or more, since FFmpeg's MP4 muxer refuses lower rates. Other audio is encoded to AAC at 160 kbit/s (one or two channels, or an unknown count) or 384 kbit/s (more channels).
- A source with no audio gives an output with no audio.
- The video converted is the first video stream that is not a cover picture. A cover picture is a stream FFprobe marks with the attached-picture disposition (`attached_pic`), whatever its codec. A file with no video stream, or with only cover pictures, has no video to convert and is refused with a message; nothing is handed to the encoder.
- Everything else is not carried: subtitle, data and attachment streams, cover pictures, and any other video stream. The job result lists them by kind and codec, so the drop is visible. Extracting or burning in subtitles is #132.

Checks after each conversion (with FFprobe, before the output is kept):
- Exactly one video stream, H.264, at the planned width and height (the never-upscaled size above, so a cover picture or another stream encoded by mistake fails), and the planned audio tracks in order: a copied track keeps its codec, the others are AAC. Nothing else.
- Duration within 0.25 s or 0.5% of the source, whichever is larger.
- An output file larger than its source file is kept but flagged in the results. Whole files are compared, audio included.

Cancelling stops the engine within two seconds and removes the partial output, as for audio.

## 6. Not decided here

WebM or AV1 outputs, hardware encoding, trimming and joining (stage 5), and filters. Each needs its own decision.
