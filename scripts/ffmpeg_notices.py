#!/usr/bin/env python3
"""Write the notices of the FFmpeg code a build compiled under terms other than the LGPL.

usage: ffmpeg_notices.py FFMPEG_BUILD_DIR OUTPUT_FILE [PROGRAM ...]

PROGRAM names the executables the build's FFmpeg code goes into, for the notice's first
paragraph: ffmpeg.exe and ffprobe.exe unless given.

FFmpeg as a whole is LGPL-2.1-or-later, but some of its files carry their own terms
(FFmpeg's LICENSE.md). The dependency files (*.d) the compiler and assembler write next to
each object name every source file and header the build used; this reads each one's licence
header. LGPL files need nothing beyond FFmpeg's LGPL text. A GPL file stops the build, since
this engine must not contain one. Every other header is copied out, grouped by identical text,
after the statement the Independent JPEG Group's licence asks for if any of them is derived
from its code. See docs/architecture/ffmpeg-packaging.md section 7.
"""

import re
import sys
import textwrap
from pathlib import Path

PROGRAMS = ("ffmpeg.exe", "ffprobe.exe")
IJG_STATEMENT = "This software is based in part on the work of the Independent JPEG Group."
# A source file's first comment: a C block comment, or a run of ; or // lines (assembly).
FIRST_COMMENT = re.compile(r"\s*(/\*.*?\*/|(?:[ \t]*(?:;|//)[^\n]*\n)+)", re.S)
OTHER_TERMS = re.compile(r"permission|redistribution|licen[cs]e|public domain|independent jpeg", re.I)
ASM_INCLUDE = re.compile(r'^[ \t]*%include[ \t]+"([^"]+)"', re.M | re.I)
DECORATION = re.compile(r"^\s*(?:/\*+|\*+/|;\**|//|\*)?[ \t]?")


class NoticeError(Exception):
    """The build includes code it must not, or its dependency files are unusable."""


def compiled_sources(build):
    """The files inside `build` that its objects' dependency files name, relative to it, sorted.

    Every object needs its dependency file, so none is missed. ffbuild/ holds tools the build
    runs on its own machine, which are not part of the programs."""
    root = build.resolve()
    objects = [o for o in root.rglob("*.o") if o.relative_to(root).parts[0] != "ffbuild"]
    if not objects:
        raise NoticeError(f"no objects under {build}; was it built?")
    found = set()
    missing = []
    for obj in objects:
        dep = obj.with_suffix(".d")
        # A resource the programs embed, such as fftools/resources/graph.css.o, is its own source.
        embedded = obj.with_suffix("")
        if not dep.is_file():
            if embedded.suffix and embedded.is_file():
                found.add(embedded.relative_to(root).as_posix())
            else:
                missing.append(obj.relative_to(root).as_posix())
            continue
        text = dep.read_text(encoding="utf-8", errors="replace").replace("\\\n", " ")
        for token in text.split():
            if token.endswith(":") or token.endswith(".o"):
                continue
            path = (root / token).resolve()
            if path.is_file() and path.is_relative_to(root):
                found.add(path.relative_to(root).as_posix())
    if missing:
        raise NoticeError(f"{len(missing)} objects have no dependency file, such as {', '.join(sorted(missing)[:5])}")
    # nasm's dependency files name only the file assembled, so follow its %include lines.
    pending = [name for name in found if name.endswith(".asm")]
    while pending:
        source = root / pending.pop()
        for included in ASM_INCLUDE.findall(source.read_text(encoding="utf-8", errors="replace")):
            for path in ((root / included).resolve(), (source.parent / included).resolve()):
                name = path.relative_to(root).as_posix() if path.is_relative_to(root) else None
                if name and path.is_file():
                    if name not in found:
                        found.add(name)
                        pending.append(name)
                    break
    print(f"{len(objects)} objects built from {len(found)} source files and headers")
    return sorted(found)


def licence_header(path):
    """The file's first comment, or "" if it does not start with one."""
    text = path.read_text(encoding="utf-8", errors="replace")[:8000]
    match = FIRST_COMMENT.match(text)
    return match.group(1) if match else ""


def classify(header):
    if "Lesser General Public" in header:
        return "lgpl"
    if "General Public License" in header:
        return "gpl"
    return "other" if OTHER_TERMS.search(header) else "none"


def plain(header):
    """The header's text without comment markers and rule lines."""
    lines = [DECORATION.sub("", line).rstrip(" */") for line in header.splitlines()]
    lines = [line for line in lines if not re.fullmatch(r"[*=;/-]+", line.strip())]
    return re.sub(r"\n{3,}", "\n\n", "\n".join(lines)).strip()


def notices(build, programs=PROGRAMS):
    groups = {}
    for name in compiled_sources(build):
        header = licence_header(build / name)
        kind = classify(header)
        if kind == "gpl":
            raise NoticeError(f"{name} is under the GPL, which this engine must not include")
        if kind == "other":
            groups.setdefault(plain(header), []).append(name)
    *others, last = programs
    into = f"{', '.join(others)} and {last}" if others else last
    out = [
        "Notices for the parts of FFmpeg in Convertit's engine under terms other than the LGPL",
        "",
        *textwrap.wrap(
            "FFmpeg as a whole is licensed under the GNU Lesser General Public License version 2.1 "
            f"or later (FFmpeg-COPYING.LGPLv2.1.txt). The files below were compiled into {into} "
            "and carry their own terms, reproduced from their headers. This list was written by "
            "scripts/ffmpeg_notices.py from the build's dependency files.",
            width=90,
        ),
    ]
    if any("Independent JPEG Group" in text for text in groups):
        out += [
            "",
            IJG_STATEMENT,
            "FFmpeg's copies of the files taken from the Independent JPEG Group's libjpeg differ",
            "from the originals. FFmpeg's changes are in the files themselves and in their history",
            "at https://git.ffmpeg.org/ffmpeg.git, and the exact source used is published with this",
            "build. Convertit does not change FFmpeg's source.",
        ]
    for text, names in groups.items():
        out += ["", "=" * 78, "Files: " + ", ".join(names), "", text]
    return "\n".join(out) + "\n"


def main(argv):
    if len(argv) < 3:
        print(__doc__.strip().splitlines()[2], file=sys.stderr)
        return 2
    try:
        text = notices(Path(argv[1]), tuple(argv[3:]) or PROGRAMS)
    except NoticeError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    Path(argv[2]).write_text(text, encoding="utf-8", newline="\n")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
