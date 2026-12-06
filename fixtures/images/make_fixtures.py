"""Makes the small image fixtures for the image adapter tests (#20).

Run from this folder with Pillow installed: python make_fixtures.py
The tests read the files this writes; they are committed so the tests need no Python.
"""

import random

from PIL import Image

# Quadrants: red top left, green top right, blue bottom left, white bottom right.
COLOURS = [(220, 30, 30), (30, 200, 60), (40, 60, 220), (255, 255, 255)]


def quadrants(width, height):
    image = Image.new("RGB", (width, height))
    for y in range(height):
        for x in range(width):
            index = (1 if x >= width // 2 else 0) + (2 if y >= height // 2 else 0)
            image.putpixel((x, y), COLOURS[index])
    return image


# A JPEG stored 32 wide and 16 high, tagged to be shown turned 90 degrees clockwise
# (orientation 6), with a location tag that must not reach the output.
exif = Image.Exif()
exif[0x0112] = 6
exif[0x010F] = "Convertit fixture camera"
gps = exif.get_ifd(0x8825)
gps[1] = "N"
gps[2] = (41.0, 0.0, 0.0)
quadrants(32, 16).save("orientation-6.jpg", quality=95, exif=exif)

# A CMYK JPEG, as print workflows produce, carrying a CMYK colour profile. Only the
# profile's header matters to the tests: it names the CMYK colour space.
header = bytearray(132)
header[0:4] = len(header).to_bytes(4, "big")
header[12:16] = b"prtr"
header[16:20] = b"CMYK"
header[20:24] = b"Lab "
header[36:40] = b"acsp"
quadrants(32, 16).convert("CMYK").save("cmyk.jpg", quality=95, icc_profile=bytes(header))

# Noisy pictures, so that every scan of a progressive JPEG has coefficients to refine.
random.seed(20)


def noisy(width, height, mode="RGB"):
    image = quadrants(width, height)
    for y in range(height):
        for x in range(width):
            r, g, b = image.getpixel((x, y))
            n = random.randint(-60, 60)
            image.putpixel((x, y), (max(0, min(255, r + n)), max(0, min(255, g - n)), b))
    return image.convert(mode)


# JPEGs whose scans the completeness check walks: progressive colour (4:2:0), progressive
# grey, progressive with restart markers (4:4:4), and baseline with optimised tables,
# restart markers every three MCUs and 4:2:2 sampling.
noisy(45, 37).save("progressive.jpg", quality=90, progressive=True)
noisy(45, 37, "L").save("progressive-grey.jpg", quality=90, progressive=True)
noisy(45, 37).save(
    "progressive-restarts.jpg", quality=90, progressive=True, subsampling=0, restart_marker_rows=1
)
noisy(45, 37).save(
    "restarts.jpg", quality=90, optimize=True, subsampling=1, restart_marker_blocks=3
)

# A two-frame animated WebP.
frames = [quadrants(16, 16), quadrants(16, 16).rotate(90)]
frames[0].save("animated.webp", save_all=True, append_images=frames[1:], duration=100, loop=0)
