"""Makes the Matroska clip the burn-in tests use (#132): three seconds of black 320x180
MPEG-4 video, a sine in AAC, and a PGS (Blu-ray picture) subtitle track. The track shows a
white 120x20 bar at (100, 140) from 0.5 s to 1.5 s, and again from 2.5 s to 4 s, past the
video's end.

Run from this folder: python make_picture_fixture.py <folder holding ffmpeg.exe>
Convertit's own engine cannot read a .sup file, so this needs a full FFmpeg build (any
recent one with the sup demuxer, mpeg4 and aac). The file is committed, so the tests need
neither.
"""

import struct
import subprocess
import sys
import tempfile
from pathlib import Path

WIDTH, HEIGHT = 320, 180
BAR_W, BAR_H, BAR_X, BAR_Y = 120, 20, 100, 140


def segment(kind, pts_ms, data):
    return b"PG" + struct.pack(">IIBH", pts_ms * 90, 0, kind, len(data)) + data


def composition(number, shown):
    data = struct.pack(">HHBHBBBB", WIDTH, HEIGHT, 0x10, number, 0x80, 0, 0, int(shown))
    if shown:
        data += struct.pack(">HBBHH", 0, 0, 0, BAR_X, BAR_Y)
    return data


def window():
    return struct.pack(">BBHHHH", 1, 0, BAR_X, BAR_Y, BAR_W, BAR_H)


def palette():
    # Entry 1: white and opaque (Y, Cr, Cb, alpha).
    return struct.pack(">BB", 0, 0) + bytes([1, 235, 128, 128, 255])


def picture():
    # Each line is one run of BAR_W pixels of colour 1, then the end of the line.
    line = bytes([0, 0xC0 | (BAR_W >> 8), BAR_W & 0xFF, 1, 0, 0])
    rle = line * BAR_H
    size = (len(rle) + 4).to_bytes(3, "big")
    return struct.pack(">HBB", 0, 0, 0xC0) + size + struct.pack(">HH", BAR_W, BAR_H) + rle


def show(number, ms):
    return (
        segment(0x16, ms, composition(number, True))
        + segment(0x17, ms, window())
        + segment(0x14, ms, palette())
        + segment(0x15, ms, picture())
        + segment(0x80, ms, b"")
    )


def clear(number, ms):
    return (
        segment(0x16, ms, composition(number, False))
        + segment(0x17, ms, window())
        + segment(0x80, ms, b"")
    )


ffmpeg = Path(sys.argv[1]) / "ffmpeg.exe"
with tempfile.TemporaryDirectory() as tmp:
    sup = Path(tmp) / "bar.sup"
    sup.write_bytes(
        clear(0, 0) + show(1, 500) + clear(2, 1500) + show(3, 2500) + clear(4, 4000)
    )
    subprocess.run(
        [ffmpeg, "-v", "error", "-nostdin",
         "-f", "lavfi", "-i", f"color=c=black:s={WIDTH}x{HEIGHT}:r=25:d=3",
         "-f", "lavfi", "-i", "sine=f=440:d=3:sample_rate=48000",
         "-i", sup,
         "-map", "0", "-map", "1", "-map", "2",
         "-c:v", "mpeg4", "-q:v", "10", "-c:a", "aac", "-b:a", "32k", "-c:s", "copy",
         "-fflags", "+bitexact", "-f", "matroska", "-n", "picture.mkv"],
        check=True,
    )
