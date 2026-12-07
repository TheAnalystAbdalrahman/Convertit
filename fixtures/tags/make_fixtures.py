"""Makes the tagged files the music tag tests read (#133): half a second of a tone in each
format Convertit edits tags in, tagged by FFmpeg, so the tag reader is checked against an
independent writer. MP3, M4A and FLAC also carry a cover image.

Run from this folder: python make_fixtures.py <folder holding ffmpeg.exe>
They need FFmpeg's libvorbis and libopus encoders and the ogg muxer, which Convertit's own
engine leaves out; the FFmpeg-Builds development engine that dev-media-engine-lock.json
pinned before engine-ffmpeg-9.1-1 has them. The files are committed, so the tests need
neither.
"""

import subprocess
import sys
from pathlib import Path

ffmpeg = Path(sys.argv[1]) / "ffmpeg.exe"
BASE = [ffmpeg, "-v", "error", "-nostdin", "-fflags", "+bitexact"]
TONE = ["-f", "lavfi", "-i", "sine=f=440:d=0.5"]
TAGS = ["-metadata", "title=Song ü 音", "-metadata", "artist=فرقة الموسيقى",
        "-metadata", "album=Album", "-metadata", "album_artist=Various",
        "-metadata", "track=3/12", "-metadata", "date=2024", "-metadata", "genre=Jazz"]
EXACT = ["-flags:a", "+bitexact", "-flags:v", "+bitexact"]

# A 16 x 8 cover in each image format.
for name in ["cover.png", "cover.jpg"]:
    subprocess.run([*BASE, "-f", "lavfi", "-i", "color=c=blue:s=16x8", "-frames:v", "1",
                    "-n", name], check=True)

COVER = {"png": ["-i", "cover.png"], "jpg": ["-i", "cover.jpg"]}
for name, codec, muxer, cover in [
        ("v24.mp3", ["-c:a", "libmp3lame", "-b:a", "32k"], ["-f", "mp3"], "png"),
        ("v23.mp3", ["-c:a", "libmp3lame", "-b:a", "32k"], ["-f", "mp3", "-id3v2_version", "3"], "png"),
        ("aac.m4a", ["-c:a", "aac", "-b:a", "32k"], ["-f", "ipod"], "jpg"),
        ("tone.flac", ["-c:a", "flac", "-ar", "8000"], ["-f", "flac"], "png"),
        ("vorbis.ogg", ["-c:a", "libvorbis", "-ar", "8000"], ["-f", "ogg"], None),
        ("tone.opus", ["-c:a", "libopus", "-b:a", "16k"], ["-f", "opus"], None)]:
    inputs = [*TONE, *COVER[cover]] if cover else TONE
    maps = ["-map", "0:a", "-map", "1:v", "-c:v", "copy", "-disposition:v", "attached_pic"] if cover else []
    subprocess.run([*BASE, *inputs, *maps, *codec, *TAGS, *EXACT, *muxer, "-n", name], check=True)

# A file with no tags at all.
subprocess.run([*BASE, *TONE, "-c:a", "libmp3lame", "-b:a", "32k", "-write_id3v2", "0",
                "-write_xing", "0", *EXACT, "-f", "mp3", "-n", "untagged.mp3"], check=True)
Path("cover.png").unlink()
Path("cover.jpg").unlink()
