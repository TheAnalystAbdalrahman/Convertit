"""Makes the two VP9 WebM fixtures for the transparency check in media_probe.rs (#10).

Run from this folder: python make_fixtures.py <folder holding ffmpeg.exe>
They need FFmpeg's libvpx-vp9 encoder, which Convertit's own engine leaves out; the
FFmpeg-Builds development engine that dev-media-engine-lock.json pinned before
engine-ffmpeg-9.1-1 has it. The files are committed, so the tests need neither.
"""

import subprocess
import sys
from pathlib import Path

ffmpeg = Path(sys.argv[1]) / "ffmpeg.exe"
# The same five 64x48 frames, transparent (yuva420p, so WebM's alpha_mode tag is set) and opaque.
for name, pixels in [("clear.webm", "yuva420p"), ("solid.webm", "yuv420p")]:
    subprocess.run(
        [ffmpeg, "-v", "error", "-nostdin", "-f", "lavfi", "-i", f"testsrc2=s=64x48:d=0.2,format={pixels}",
         "-c:v", "libvpx-vp9", "-frames:v", "5", "-fflags", "+bitexact", "-n", name],
        check=True,
    )
