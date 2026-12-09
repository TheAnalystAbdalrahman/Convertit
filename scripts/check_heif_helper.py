"""Runs convertit-heif.exe on every HEIC and AVIF fixture and checks what it returns (#130).

Usage: python -I scripts/check_heif_helper.py HELPER FIXTURES_DIR

For each file in fixtures/HEIF.md this checks the JSON line, the exit status, the length of the
output, and the colours and alpha at the centre of each quadrant. Exits 1 on the first
difference. Needs only Python 3.9 or later.
"""

import json
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

MAX_PIXELS = 100_000_000
RED, GREEN, BLUE, WHITE = (255, 0, 0), (30, 200, 60), (40, 60, 220), (255, 255, 255)
# Colours as shown, at the centre of the top-left, top-right, bottom-left and bottom-right
# quadrants. Coding loses a little, so each sample may differ by up to TOLERANCE.
TOLERANCE = 12

CASES = {
    "grid-rotated.heic": dict(size=(112, 176), bits=8, alpha=False, icc=True, nclx=(12, 13, 6),
                              quadrants=(BLUE, RED, WHITE, GREEN)),
    "mirrored.heic": dict(size=(48, 64), bits=8, alpha=False, icc=False, nclx=(1, 13, 6),
                          quadrants=(WHITE, GREEN, BLUE, RED)),
    "gain-map.heic": dict(size=(64, 48), bits=8, alpha=False, icc=False, nclx=(1, 13, 6),
                          gain_map=True, quadrants=(RED, GREEN, BLUE, WHITE)),
    "alpha-10bit.avif": dict(size=(64, 48), bits=10, alpha=True, icc=False, nclx=(1, 13, 6),
                             quadrants=(RED, GREEN, BLUE, WHITE), alphas=(255, 128, 255, 0)),
    "p3-nclx.avif": dict(size=(64, 48), bits=8, alpha=False, icc=False, nclx=(12, 13, 6),
                         quadrants=(RED, GREEN, BLUE, WHITE)),
    "several.avif": dict(size=(64, 48), bits=8, alpha=False, icc=False, nclx=(1, 13, 6), images=2,
                         quadrants=(RED, GREEN, BLUE, WHITE)),
    "hdr-pq.avif": dict(size=(64, 48), bits=8, alpha=False, icc=False, nclx=(9, 16, 9)),
    "animated.avif": dict(size=(64, 48), bits=8, alpha=False, icc=False, sequence=True,
                          quadrants=(RED, RED, RED, RED)),
}
# animated.avif with its still image hidden and its track tagged Display P3 (see
# sequence_only): the helper must fall back to the first frame of the track, at the frame's own
# depth and with its colour description.
SEQUENCE_ONLY = dict(size=(64, 48), bits=8, alpha=False, icc=False, nclx=(12, 13, 6), images=0,
                     sequence=True, from_sequence=True, quadrants=(RED, RED, RED, RED))
REFUSED = {"damaged.avif": "unreadable", "oversized.heic": "too_large"}


def fail(name, message):
    print(f"{name}: {message}")
    sys.exit(1)


def run(helper, source, output):
    result = subprocess.run(
        [helper, "--max-pixels", str(MAX_PIXELS), str(source), str(output)],
        capture_output=True, timeout=60,
    )
    lines = result.stdout.decode("ascii").splitlines()
    if len(lines) != 1:
        fail(source.name, f"expected one line of JSON, got {result.stdout!r}")
    return result.returncode, json.loads(lines[0])


def find_box(data, start, end, kind):
    """The offset and size of the first `kind` box among the boxes from start to end."""
    at = start
    while at + 8 <= end:
        size, found = struct.unpack_from(">I4s", data, at)
        if size < 8 or at + size > end:
            break
        if found == kind:
            return at, size
        at += size
    raise ValueError(f"no {kind.decode()} box")


def sequence_only(data):
    """animated.avif with no still image, and its track's sample entry tagged nclx (12, 13, 6),
    limited range as the frames are coded.

    The meta box becomes a free box, and the colr box added to the av01 sample entry takes its
    bytes from that free box, so every offset after it stays the same.
    """
    data = bytearray(data)
    free, free_size = find_box(data, 0, len(data), b"meta")
    data[free + 4:free + 8] = b"free"
    colr = struct.pack(">I4s4sHHHB", 19, b"colr", b"nclx", 12, 13, 6, 0)
    # Each box on the way and where its children start: moov, trak, mdia, minf and stbl after
    # their header, stsd after its version, flags and count, av01 after its 78-byte entry.
    path = [(b"moov", 8), (b"trak", 8), (b"mdia", 8), (b"minf", 8), (b"stbl", 8),
            (b"stsd", 16), (b"av01", 78)]
    start, end, boxes = 0, len(data), []
    for kind, children in path:
        at, size = find_box(data, start, end, kind)
        boxes.append(at)
        start, end = at + children, at + size
    for at in boxes:
        struct.pack_into(">I", data, at, struct.unpack_from(">I", data, at)[0] + len(colr))
    data[end:end] = colr
    struct.pack_into(">I", data, free, free_size - len(colr))
    del data[free + free_size - len(colr):free + free_size]
    return bytes(data)


def sample(data, info, x, y):
    channels = 4 if info["alpha"] else 3
    size = 1 if info["bits"] == 8 else 2
    at = (y * info["width"] + x) * channels * size
    values = struct.unpack_from("<" + ("B" if size == 1 else "H") * channels, data, at)
    top = (1 << info["bits"]) - 1
    return [round(v * 255 / top) for v in values]


def main():
    helper, fixtures = sys.argv[1], Path(sys.argv[2])
    version = subprocess.run([helper, "--version"], capture_output=True, check=True, timeout=30)
    print(version.stdout.decode("ascii").strip())
    with tempfile.TemporaryDirectory() as temp:
        derived = Path(temp) / "sequence-only.avif"
        derived.write_bytes(sequence_only((fixtures / "animated.avif").read_bytes()))
        cases = [(fixtures / name, want) for name, want in CASES.items()]
        cases.append((derived, SEQUENCE_ONLY))
        for source, want in cases:
            name = source.name
            output = Path(temp) / f"{name}.raw"
            status, info = run(helper, source, output)
            if status != 0 or "error" in info:
                fail(name, f"refused: {info}")
            width, height = info["width"], info["height"]
            checks = {
                "size": ((width, height), want["size"]),
                "bits": (info["bits"], want["bits"]),
                "alpha": (info["alpha"], want["alpha"]),
                "icc": (info["icc_bytes"] > 0, want["icc"]),
                "images": (info["images"], want.get("images", 1)),
                "gain_map": (info["gain_map"], want.get("gain_map", False)),
                "sequence": (info["sequence"], want.get("sequence", False)),
                "from_sequence": (info["from_sequence"], want.get("from_sequence", False)),
            }
            if "nclx" in want:
                nclx = info["nclx"] or {}
                checks["nclx"] = ((nclx.get("primaries"), nclx.get("transfer"), nclx.get("matrix")), want["nclx"])
            for what, (got, expected) in checks.items():
                if got != expected:
                    fail(name, f"{what} is {got}, expected {expected}")
            data = output.read_bytes()
            channels = 4 if info["alpha"] else 3
            expected_length = width * height * channels * (1 if info["bits"] == 8 else 2) + info["icc_bytes"]
            if len(data) != expected_length:
                fail(name, f"output is {len(data)} bytes, expected {expected_length}")
            points = [(width // 4, height // 4), (3 * width // 4, height // 4),
                      (width // 4, 3 * height // 4), (3 * width // 4, 3 * height // 4)]
            for index, (x, y) in enumerate(points):
                got = sample(data, info, x, y)
                if "quadrants" in want and any(
                    abs(g - e) > TOLERANCE for g, e in zip(got, want["quadrants"][index])
                ):
                    fail(name, f"pixel ({x}, {y}) is {got[:3]}, expected {want['quadrants'][index]}")
                if "alphas" in want and abs(got[3] - want["alphas"][index]) > TOLERANCE:
                    fail(name, f"alpha at ({x}, {y}) is {got[3]}, expected {want['alphas'][index]}")
            print(f"{name}: ok, {width}x{height}, {info['bits']} bits")
        for name, code in REFUSED.items():
            output = Path(temp) / f"{name}.raw"
            status, info = run(helper, fixtures / name, output)
            if status != 1 or info.get("error") != code:
                fail(name, f"expected refusal {code!r} with exit 1, got {status} {info}")
            if output.exists():
                fail(name, "a refused file left an output")
            print(f"{name}: refused as {code}")
        # An existing output is never replaced.
        existing = Path(temp) / "existing.raw"
        existing.write_bytes(b"keep")
        status, info = run(helper, fixtures / "mirrored.heic", existing)
        if status != 1 or info.get("error") != "io" or existing.read_bytes() != b"keep":
            fail("existing output", f"was not refused: {status} {info}")
        print("existing output: refused, kept")


if __name__ == "__main__":
    main()
