"""Makes the HEIC and AVIF fixtures for issue #130 (docs/architecture/heif-avif-decoding.md).

Run from this folder with Pillow installed and a full FFmpeg build on PATH, one with libx265
and libaom: python make_heif_fixtures.py
The files are committed, so the tests need neither. fixtures/HEIF.md lists them.

FFmpeg encodes each picture into a one-frame MP4, from which this script takes the coded
picture and its decoder configuration (hvcC or av1C). It then writes the HEIF container
itself, so each fixture holds exactly the structure it tests: a grid of tiles, rotation and
mirroring, a colour profile, an alpha layer, several images or a gain map. Only animated.avif
is FFmpeg's own AVIF output.
"""

import math
import shutil
import struct
import subprocess
import tempfile
from pathlib import Path

from PIL import Image

HERE = Path(__file__).resolve().parent
FFMPEG = shutil.which("ffmpeg")

# Quadrants: red top left, green top right, blue bottom left, white bottom right, as in
# fixtures/images. The red is pure red in the image's own colour space, so a Display P3
# image's red lies outside sRGB.
COLOURS = [(255, 0, 0), (30, 200, 60), (40, 60, 220), (255, 255, 255)]


def quadrants(width, height):
    image = Image.new("RGB", (width, height))
    for y in range(height):
        for x in range(width):
            image.putpixel((x, y), COLOURS[(x >= width // 2) + 2 * (y >= height // 2)])
    return image


def alpha_mask(width, height):
    """Opaque on the left, half transparent top right, fully transparent bottom right."""
    mask = Image.new("L", (width, height), 255)
    for y in range(height):
        for x in range(width // 2, width):
            mask.putpixel((x, y), 128 if y < height // 2 else 0)
    return mask


# --- ISO BMFF boxes


def box(kind, payload=b""):
    return struct.pack(">I4s", 8 + len(payload), kind) + payload


def full_box(kind, version, flags, payload=b""):
    return box(kind, struct.pack(">I", version << 24 | flags) + payload)


def children(data):
    """(kind, payload) of each box in data."""
    at = 0
    while at < len(data):
        size, kind = struct.unpack_from(">I4s", data, at)
        yield kind, data[at + 8 : at + size]
        at += size


def child(data, *path):
    for kind, payload in children(data):
        if kind == path[0]:
            return payload if len(path) == 1 else child(payload, *path[1:])
    raise ValueError(f"no {path[0]!r} box")


def mp4_picture(mp4):
    """The first sample and the decoder configuration box of a one-track MP4."""
    data = mp4.read_bytes()
    stbl = child(data, b"moov", b"trak", b"mdia", b"minf", b"stbl")
    stsd = child(stbl, b"stsd")
    entry = stsd[8:]  # version, flags and entry count
    entry_size = struct.unpack_from(">I", entry)[0]
    # A visual sample entry has 78 bytes of fields before its child boxes.
    config = None
    for kind, payload in children(entry[8 + 78 : entry_size]):
        if kind in (b"hvcC", b"av1C"):
            config = box(kind, payload)
    stsz = child(stbl, b"stsz")
    size = struct.unpack_from(">I", stsz, 4)[0] or struct.unpack_from(">I", stsz, 12)[0]
    offset = struct.unpack_from(">I", child(stbl, b"stco"), 8)[0]
    return data[offset : offset + size], config


def encode(image, codec, work, bits=8, matrix="smpte170m", primaries="bt709", transfer="iec61966-2-1"):
    """Encodes a Pillow image (RGB, or L for a monochrome alpha layer) into a coded picture."""
    work.mkdir(exist_ok=True)
    source = work / f"in{len(list(work.iterdir()))}.png"
    image.save(source)
    out = source.with_suffix(".mp4")
    grey = image.mode == "L"
    if grey:
        pixels = ["-pix_fmt", "gray10le" if codec == "av1" else "gray"]
    else:
        layout = "yuv420p10le" if bits == 10 else "yuv420p"
        pixels = ["-vf", f"scale=out_color_matrix=bt601:out_range=pc,format={layout}"]
    if codec == "hevc":
        encoder = ["-c:v", "libx265", "-x265-params", "info=0:log-level=error", "-crf", "8", "-tag:v", "hvc1"]
    else:
        encoder = ["-c:v", "libaom-av1", "-crf", "8", "-cpu-used", "6"]
    colour = ["-color_range", "pc", "-colorspace", "bt709" if grey else matrix]
    if not grey:
        colour += ["-color_primaries", primaries, "-color_trc", transfer]
    subprocess.run(
        [FFMPEG, "-v", "error", "-y", "-i", str(source), *pixels, *encoder, *colour, "-frames:v", "1", str(out)],
        check=True,
    )
    return mp4_picture(out)


# --- HEIF item properties


def ispe(width, height):
    return full_box(b"ispe", 0, 0, struct.pack(">II", width, height))


def irot(quarter_turns_anticlockwise):
    return box(b"irot", bytes([quarter_turns_anticlockwise]))


def imir(axis):
    """axis 0 mirrors top to bottom (about a horizontal axis), 1 left to right."""
    return box(b"imir", bytes([axis]))


def nclx(primaries, transfer, matrix, full_range=True):
    return box(b"colr", b"nclx" + struct.pack(">HHHB", primaries, transfer, matrix, full_range << 7))


def prof(icc):
    return box(b"colr", b"prof" + icc)


def pixi(bits, channels=3):
    return full_box(b"pixi", 0, 0, bytes([channels] + [bits] * channels))


def aux_type(urn):
    return full_box(b"auxC", 0, 0, urn.encode() + b"\0")


ALPHA = "urn:mpeg:mpegB:cicp:systems:auxiliary:alpha"
APPLE_GAIN_MAP = "urn:com:apple:photo:2020:aux:hdrgainmap"


class Item:
    def __init__(self, kind, data, properties, hidden=False):
        self.kind, self.data, self.properties, self.hidden = kind, data, properties, hidden
        self.id = 0


def heif(brand, compatible, items, primary, references):
    """A HEIF file: items get IDs from 1 in order; references are (type, from, [to])."""
    for number, item in enumerate(items, 1):
        item.id = number
    ftyp = box(b"ftyp", brand + b"\0\0\0\0" + b"".join(compatible))
    hdlr = full_box(b"hdlr", 0, 0, b"\0\0\0\0pict" + b"\0" * 12 + b"\0")
    pitm = full_box(b"pitm", 0, 0, struct.pack(">H", primary.id))
    iinf = full_box(
        b"iinf",
        0,
        0,
        struct.pack(">H", len(items))
        + b"".join(
            full_box(b"infe", 2, 1 if item.hidden else 0, struct.pack(">HH4s", item.id, 0, item.kind) + b"\0")
            for item in items
        ),
    )
    iref = full_box(
        b"iref",
        0,
        0,
        b"".join(
            box(kind, struct.pack(">HH", source.id, len(targets)) + b"".join(struct.pack(">H", t.id) for t in targets))
            for kind, source, targets in references
        ),
    )
    unique = []
    for item in items:
        for prop in item.properties:
            if prop not in unique:
                unique.append(prop)
    ipco = box(b"ipco", b"".join(unique))
    # Every property is marked essential except ispe and pixi, as HEIF writers do.
    ipma = full_box(
        b"ipma",
        0,
        0,
        struct.pack(">I", len(items))
        + b"".join(
            struct.pack(">HB", item.id, len(item.properties))
            + bytes(
                (0 if prop[4:8] in (b"ispe", b"pixi") else 0x80) | (unique.index(prop) + 1)
                for prop in item.properties
            )
            for item in items
        ),
    )
    iprp = box(b"iprp", ipco + ipma)

    def meta(offsets):
        iloc = full_box(
            b"iloc",
            0,
            0,
            bytes([0x44, 0x00])
            + struct.pack(">H", len(items))
            + b"".join(
                struct.pack(">HHHII", item.id, 0, 1, offset, len(item.data)) for item, offset in zip(items, offsets)
            ),
        )
        return full_box(b"meta", 0, 0, hdlr + pitm + iloc + iinf + (iref if references else b"") + iprp)

    start = len(ftyp) + len(meta([0] * len(items))) + 8
    offsets, at = [], start
    for item in items:
        offsets.append(at)
        at += len(item.data)
    return ftyp + meta(offsets) + box(b"mdat", b"".join(item.data for item in items))


HEIC = (b"heic", [b"mif1", b"heic"])
AVIF = (b"avif", [b"avif", b"mif1", b"miaf"])


# --- A Display P3 ICC profile (version 4, matrix and sRGB tone curve), made here so that
# no third-party profile is copied into the repository.


def s15f16(value):
    return struct.pack(">i", round(value * 65536))


def xyz_of(x, y):
    return [x / y, 1.0, (1 - x - y) / y]


def matmul(a, b):
    return [[sum(a[i][k] * b[k][j] for k in range(3)) for j in range(3)] for i in range(3)]


def inverse(m):
    (a, b, c), (d, e, f), (g, h, i) = m
    det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g)
    return [
        [(e * i - f * h) / det, (c * h - b * i) / det, (b * f - c * e) / det],
        [(f * g - d * i) / det, (a * i - c * g) / det, (c * d - a * f) / det],
        [(d * h - e * g) / det, (b * g - a * h) / det, (a * e - b * d) / det],
    ]


def rgb_to_xyz_d50(red, green, blue, white):
    columns = [xyz_of(*red), xyz_of(*green), xyz_of(*blue)]
    m = [[columns[j][i] for j in range(3)] for i in range(3)]
    w = xyz_of(*white)
    s = [sum(inverse(m)[i][k] * w[k] for k in range(3)) for i in range(3)]
    m = [[m[i][j] * s[j] for j in range(3)] for i in range(3)]
    bradford = [[0.8951, 0.2664, -0.1614], [-0.7502, 1.7135, 0.0367], [0.0389, -0.0685, 1.0296]]
    d50 = [0.9642, 1.0, 0.8249]
    cone_w, cone_d50 = (
        [sum(bradford[i][k] * v[k] for k in range(3)) for i in range(3)] for v in (w, d50)
    )
    scale = [[cone_d50[i] / cone_w[i] if i == j else 0 for j in range(3)] for i in range(3)]
    adapt = matmul(inverse(bradford), matmul(scale, bradford))
    return matmul(adapt, m), adapt


def mluc(text):
    encoded = text.encode("utf-16-be")
    return b"mluc" + b"\0" * 4 + struct.pack(">II2s2sII", 1, 12, b"en", b"US", len(encoded), 28) + encoded


def display_p3_icc():
    matrix, adapt = rgb_to_xyz_d50((0.680, 0.320), (0.265, 0.690), (0.150, 0.060), (0.3127, 0.3290))
    xyz = lambda v: b"XYZ " + b"\0" * 4 + b"".join(s15f16(c) for c in v)  # noqa: E731
    # sRGB's curve: parametric type 3.
    curve = b"para" + b"\0" * 4 + struct.pack(">H2x", 3) + b"".join(
        s15f16(v) for v in (2.4, 1 / 1.055, 0.055 / 1.055, 1 / 12.92, 0.04045)
    )
    tags = [
        (b"desc", mluc("Convertit fixture Display P3")),
        (b"cprt", mluc("No copyright, use freely")),
        (b"wtpt", xyz([0.9642, 1.0, 0.8249])),
        (b"chad", b"sf32" + b"\0" * 4 + b"".join(s15f16(adapt[i][j]) for i in range(3) for j in range(3))),
        (b"rXYZ", xyz([matrix[i][0] for i in range(3)])),
        (b"gXYZ", xyz([matrix[i][1] for i in range(3)])),
        (b"bXYZ", xyz([matrix[i][2] for i in range(3)])),
        (b"rTRC", curve),
        (b"gTRC", curve),
        (b"bTRC", curve),
    ]
    table, data, at = b"", b"", 128 + 4 + 12 * len(tags)
    for signature, body in tags:
        body += b"\0" * (-len(body) % 4)
        table += struct.pack(">4sII", signature, at + len(data), len(body))
        data += body
    size = at + len(data)
    header = struct.pack(">I4sI4s4s4s", size, b"\0\0\0\0", 0x04300000, b"mntr", b"RGB ", b"XYZ ")
    header += b"\0" * 12 + b"acsp" + b"\0" * 4 + struct.pack(">I", 0) + b"\0" * 8 + b"\0" * 8 + struct.pack(">I", 0)
    header += s15f16(0.9642) + s15f16(1.0) + s15f16(0.8249) + b"\0" * 4 + b"\0" * 16 + b"\0" * 28
    assert len(header) == 128, len(header)
    return header + struct.pack(">I", len(tags)) + table + data


# --- The fixtures


def grid_rotated(work, icc):
    """An iPhone-like photo: a 3 by 2 grid of 64-pixel HEVC tiles, cropped to 176 by 112,
    shown turned a quarter clockwise (irot 3) in Display P3 with an ICC profile."""
    width, height, tile = 176, 112, 64
    picture = quadrants(width, height)
    canvas = Image.new("RGB", (3 * tile, 2 * tile), (0, 0, 0))
    canvas.paste(picture, (0, 0))
    tiles = []
    for row in range(2):
        for column in range(3):
            part = canvas.crop((column * tile, row * tile, (column + 1) * tile, (row + 1) * tile))
            data, config = encode(part, "hevc", work, primaries="smpte432")
            tiles.append(Item(b"hvc1", data, [config, ispe(tile, tile)], hidden=True))
    grid = Item(
        b"grid",
        bytes([0, 0, 1, 2]) + struct.pack(">HH", width, height),
        [ispe(width, height), prof(icc), nclx(12, 13, 6), irot(3)],
    )
    return heif(*HEIC, [grid, *tiles], grid, [(b"dimg", grid, tiles)])


def mirrored(work):
    """A 64 by 48 HEVC image mirrored left to right, then turned a quarter clockwise."""
    data, config = encode(quadrants(64, 48), "hevc", work)
    image = Item(b"hvc1", data, [config, ispe(64, 48), nclx(1, 13, 6), imir(1), irot(3)])
    return heif(*HEIC, [image], image, [])


def gain_map(work):
    """A 64 by 48 HEVC image with an Apple HDR gain map beside it."""
    data, config = encode(quadrants(64, 48), "hevc", work)
    gain, gain_config = encode(Image.new("RGB", (32, 24), (128, 128, 128)), "hevc", work)
    image = Item(b"hvc1", data, [config, ispe(64, 48), nclx(1, 13, 6)])
    aux = Item(b"hvc1", gain, [gain_config, ispe(32, 24), aux_type(APPLE_GAIN_MAP)], hidden=True)
    return heif(*HEIC, [image, aux], image, [(b"auxl", aux, [image])])


def alpha_10bit(work):
    """A 10-bit 64 by 48 AVIF with a 10-bit alpha layer (alpha_mask)."""
    data, config = encode(quadrants(64, 48), "av1", work, bits=10)
    alpha, alpha_config = encode(alpha_mask(64, 48), "av1", work)
    image = Item(b"av01", data, [config, ispe(64, 48), pixi(10), nclx(1, 13, 6)])
    layer = Item(b"av01", alpha, [alpha_config, ispe(64, 48), pixi(10, 1), aux_type(ALPHA)], hidden=True)
    return heif(*AVIF, [image, layer], image, [(b"auxl", layer, [image])])


def p3_nclx(work):
    """An 8-bit 64 by 48 AVIF in Display P3, described by nclx only."""
    data, config = encode(quadrants(64, 48), "av1", work, primaries="smpte432")
    image = Item(b"av01", data, [config, ispe(64, 48), pixi(8), nclx(12, 13, 6)])
    return heif(*AVIF, [image], image, [])


def several(work):
    """Two 8-bit AVIF images: the first is all blue; the primary is the second, quadrants."""
    blue, blue_config = encode(Image.new("RGB", (64, 48), COLOURS[2]), "av1", work)
    data, config = encode(quadrants(64, 48), "av1", work)
    first = Item(b"av01", blue, [blue_config, ispe(64, 48), pixi(8), nclx(1, 13, 6)])
    second = Item(b"av01", data, [config, ispe(64, 48), pixi(8), nclx(1, 13, 6)])
    return heif(*AVIF, [first, second], second, [])


def hdr_pq(work):
    """An 8-bit AVIF whose nclx says BT.2020 with the PQ curve: HDR."""
    data, config = encode(quadrants(64, 48), "av1", work, matrix="bt2020nc", primaries="bt2020", transfer="smpte2084")
    image = Item(b"av01", data, [config, ispe(64, 48), pixi(8), nclx(9, 16, 9)])
    return heif(*AVIF, [image], image, [])


def animated(work):
    """FFmpeg's own animated AVIF: three 64 by 48 frames, red, then blue, then blue."""
    out = work / "animated.avif"
    subprocess.run(
        [
            FFMPEG, "-v", "error", "-y", "-f", "lavfi", "-i", "color=c=red:s=64x48:d=1:r=3,format=yuv420p",
            "-vf", "drawbox=x=0:y=0:w=64:h=48:c=blue@1:t=fill:enable='gte(n,1)'",
            "-c:v", "libaom-av1", "-crf", "20", "-cpu-used", "8", "-f", "avif", str(out),
        ],
        check=True,
    )
    return out.read_bytes()


def main():
    if not FFMPEG:
        raise SystemExit("ffmpeg (a full build with libx265 and libaom) must be on PATH")
    icc = display_p3_icc()
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        files = {
            "grid-rotated.heic": grid_rotated(work / "a", icc),
            "mirrored.heic": mirrored(work / "b"),
            "gain-map.heic": gain_map(work / "c"),
            "alpha-10bit.avif": alpha_10bit(work / "d"),
            "p3-nclx.avif": p3_nclx(work / "e"),
            "several.avif": several(work / "f"),
            "hdr-pq.avif": hdr_pq(work / "g"),
            "animated.avif": animated(work),
        }
    # Damaged: p3-nclx.avif cut short inside its coded picture.
    files["damaged.avif"] = files["p3-nclx.avif"][:-40]
    # Oversized: mirrored.heic claiming 20,000 by 10,000 pixels (200 megapixels).
    files["oversized.heic"] = files["mirrored.heic"].replace(ispe(64, 48), ispe(20000, 10000), 1)
    assert files["oversized.heic"] != files["mirrored.heic"]
    for name, data in files.items():
        (HERE / name).write_bytes(data)
        print(f"{name}: {len(data)} bytes")
    (HERE / "display-p3.icc").write_bytes(icc)


if __name__ == "__main__":
    main()
