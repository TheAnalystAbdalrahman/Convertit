"""Makes the Matroska clip the video conversion tests use (#23): VP8 video with odd sides
(65x37), an Opus and a Vorbis audio track, and two subtitle tracks (SubRip and ASS), which
a conversion to MP4 drops with a notice.

Run from this folder: python make_fixtures.py <folder holding ffmpeg.exe>
It needs FFmpeg's libvpx, libopus, libvorbis, srt and ass encoders and its Matroska muxer,
which Convertit's own engine leaves out; the FFmpeg-Builds development engine that
dev-media-engine-lock.json pinned before engine-ffmpeg-9.1-1 has them. The file is
committed, so the tests need neither.
"""

import subprocess
import sys
import tempfile
from pathlib import Path

ffmpeg = Path(sys.argv[1]) / "ffmpeg.exe"
with tempfile.TemporaryDirectory() as tmp:
    srt = Path(tmp) / "cues.srt"
    srt.write_text("1\n00:00:00,200 --> 00:00:00,800\nHello\n", encoding="utf-8")
    subprocess.run(
        [ffmpeg, "-v", "error", "-nostdin",
         "-f", "lavfi", "-i", "testsrc=s=65x37:r=25:d=1",
         "-f", "lavfi", "-i", "sine=f=440:d=1:sample_rate=48000",
         "-f", "lavfi", "-i", "sine=f=880:d=1:sample_rate=44100",
         "-i", srt, "-i", srt,
         "-map", "0", "-map", "1", "-map", "2", "-map", "3", "-map", "4",
         "-c:v", "libvpx", "-b:v", "100k", "-c:a:0", "libopus", "-ac:a:0", "2",
         "-c:a:1", "libvorbis", "-c:s:0", "srt", "-c:s:1", "ass",
         "-fflags", "+bitexact", "-f", "matroska", "-n", "tracks.mkv"],
        check=True,
    )
