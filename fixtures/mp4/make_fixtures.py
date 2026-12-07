"""Makes the two clips the "Keep original" tests convert because no file Convertit writes
can hold their audio as it is (#131): AC-3 in MP4, and big-endian PCM in MOV.

Run from this folder: python make_fixtures.py <folder holding ffmpeg.exe>
They need FFmpeg's ac3 and pcm_s16be encoders, which Convertit's own engine leaves out; the
FFmpeg-Builds development engine that dev-media-engine-lock.json pinned before
engine-ffmpeg-9.1-1 has them. The files are committed, so the tests need neither.
"""

import subprocess
import sys
from pathlib import Path

ffmpeg = Path(sys.argv[1]) / "ffmpeg.exe"
# Half a second of a 440 Hz tone each.
for name, codec, muxer in [("ac3.mp4", ["-c:a", "ac3", "-b:a", "64k", "-ac", "2"], "mp4"),
                           ("pcm_be.mov", ["-c:a", "pcm_s16be", "-ar", "8000"], "mov")]:
    subprocess.run(
        [ffmpeg, "-v", "error", "-nostdin", "-f", "lavfi", "-i", "sine=f=440:d=0.5",
         *codec, "-fflags", "+bitexact", "-flags:a", "+bitexact", "-f", muxer, "-n", name],
        check=True,
    )
