#!/usr/bin/env python3
"""Generate deterministic synthetic WAV fixtures for Convertit tests.

Standard library only, Python 3.9+. Every sample is computed with integer
arithmetic, so the bytes are identical on every platform and run. The script
creates the --out directory itself and refuses any existing path (directory,
file, symlink or junction); each file is opened with exclusive creation, so
nothing is ever replaced. See fixtures/README.md.
"""
import argparse
import hashlib
import io
import json
import os
import struct
import sys
import wave

MANIFEST_NAME = "manifest.json"
MANIFEST_VERSION = 1


def square_wave(frames, period, amplitude):
    """+amplitude for the first half of each period, -amplitude for the rest."""
    half = period // 2
    return [amplitude if i % period < half else -amplitude for i in range(frames)]


def pcm16_wav(sample_rate, channel_samples):
    """Canonical RIFF/WAVE: 44-byte header, PCM signed 16-bit little-endian."""
    channels = len(channel_samples)
    frames = len(channel_samples[0])
    interleaved = [ch[i] for i in range(frames) for ch in channel_samples]
    data = struct.pack("<%dh" % len(interleaved), *interleaved)
    block_align = channels * 2
    header = struct.pack(
        "<4sI4s4sIHHIIHH4sI",
        b"RIFF", 36 + len(data), b"WAVE",
        b"fmt ", 16, 1, channels, sample_rate, sample_rate * block_align, block_align, 16,
        b"data", len(data),
    )
    return header + data


def invalid_wav():
    """24 bytes: RIFF/WAVE magic, RIFF size claims 36, the fmt chunk claims 16
    bytes but only 4 follow, and there is no data chunk."""
    return (b"RIFF" + struct.pack("<I", 36) + b"WAVE"
            + b"fmt " + struct.pack("<I", 16) + b"\x01\x00\x01\x00")


def valid_spec(rate, channels, frames, description):
    return {
        "valid": True,
        "codec": "pcm_s16le",
        "sample_rate": rate,
        "channels": channels,
        "sample_width_bits": 16,
        "frames": frames,
        "duration_seconds": frames / rate,
        "description": description,
    }


def build_fixtures():
    """Return [(name, bytes, expected)], self-checked with the wave module."""
    mono = pcm16_wav(8000, [square_wave(4000, 16, 8000)])
    stereo = pcm16_wav(16000, [square_wave(4000, 64, 8000), square_wave(4000, 16, 4000)])
    fixtures = [
        ("tone_mono_8k.wav", mono, valid_spec(
            8000, 1, 4000, "500 Hz square wave, amplitude +/-8000, starts high")),
        ("stereo_lr_differ_16k.wav", stereo, valid_spec(
            16000, 2, 4000, "left 250 Hz square +/-8000; right 1000 Hz square +/-4000")),
        ("invalid_header.wav", invalid_wav(), {
            "valid": False,
            "description": "truncated fmt chunk, no data chunk; probing must fail cleanly",
        }),
    ]
    for name, data, spec in fixtures:
        try:
            with wave.open(io.BytesIO(data), "rb") as w:
                got = (w.getframerate(), w.getnchannels(), w.getsampwidth() * 8, w.getnframes())
        except (wave.Error, EOFError, struct.error):
            got = None
        want = None if not spec["valid"] else (
            spec["sample_rate"], spec["channels"], spec["sample_width_bits"], spec["frames"])
        if got != want:
            raise RuntimeError("self-check failed for %s: got %r, want %r" % (name, got, want))
    return fixtures


def write_exclusive(path, data):
    # "xb" raises FileExistsError instead of truncating or following an existing entry.
    with open(path, "xb") as fh:
        fh.write(data)


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Write deterministic synthetic WAV fixtures into a NEW directory.")
    parser.add_argument("--out", required=True,
                        help="directory to create; must not exist, its parent must exist")
    out = os.path.abspath(parser.parse_args(argv).out)
    fixtures = build_fixtures()  # built and checked in memory before touching disk
    try:
        os.mkdir(out)  # fails for any existing entry, including dangling symlinks and junctions
    except FileExistsError:
        print("error: %s already exists; choose a new --out path (nothing was changed)" % out,
              file=sys.stderr)
        return 2
    except OSError as exc:
        print("error: cannot create %s: %s (nothing was changed)" % (out, exc), file=sys.stderr)
        return 2
    entries = []
    try:
        for name, data, expected in fixtures:
            write_exclusive(os.path.join(out, name), data)
            entries.append({"name": name, "size_bytes": len(data),
                            "sha256": hashlib.sha256(data).hexdigest(), "expected": expected})
        manifest = {"manifest_version": MANIFEST_VERSION,
                    "generator": "scripts/make_audio_fixtures.py", "files": entries}
        text = json.dumps(manifest, indent=2, sort_keys=True) + "\n"
        write_exclusive(os.path.join(out, MANIFEST_NAME), text.encode("utf-8"))
    except OSError as exc:
        print("error: write failed: %s" % exc, file=sys.stderr)
        print("%s is incomplete and must not be used, even if manifest.json exists. It is "
              "left as is for inspection. Fix the cause (disk space, permissions, a lock held "
              "by antivirus or indexing), then rerun with a new --out path that does not "
              "exist yet." % out, file=sys.stderr)
        return 1
    for entry in entries:
        print("%s  %s  %d bytes" % (entry["sha256"], entry["name"], entry["size_bytes"]))
    print("manifest: %s" % os.path.join(out, MANIFEST_NAME))
    return 0


if __name__ == "__main__":
    sys.exit(main())
