#!/usr/bin/env python3
"""Check a Convertit installation against the files it should hold (docs/architecture/windows-installer.md).

Given the folder the installer wrote, or with --portable an unpacked portable copy, it checks that:
- convertit.exe and uninstall.exe are there, or for a portable copy convertit.exe and portable.txt,
  and nothing else besides the files below;
- LICENSE.txt is the repository's LICENSE, and THIRD-PARTY-NOTICES.txt is the generated notices file;
- pdf-engine holds exactly the files the qpdf lock pins, engine exactly the files the FFmpeg
  lock pins, and heif-engine exactly the files the HEIC and AVIF helper's lock pins, each with
  the pinned size and SHA-256;
- the installed qpdf runs from there: it reports the pinned version and counts the pages of a
  small PDF this script writes;
- the installed FFmpeg runs from there: it makes two seconds of tone into an MP3, as Convertit's
  MP3 preset does, and the installed FFprobe reads it back as MP3 audio of that length;
- the installed HEIC and AVIF helper runs from there: it reports the pinned libheif version and
  decodes fixtures/heif/mirrored.heic, turned and mirrored, into a file with a non-ASCII name.

Usage, from the repository root, after the installer has run or the portable zip is unpacked:
    python scripts/check_install.py INSTALL_DIR [--notices FILE] [--portable]
"""

from __future__ import annotations

import argparse
import hashlib
import json
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PDF_LOCK = ROOT / 'scripts' / 'dev-pdf-engine-lock.json'
MEDIA_LOCK = ROOT / 'scripts' / 'dev-media-engine-lock.json'
HEIF_LOCK = ROOT / 'scripts' / 'dev-heif-engine-lock.json'
HEIF_SAMPLE = ROOT / 'fixtures' / 'heif' / 'mirrored.heic'
DEFAULT_NOTICES = ROOT / 'src-tauri' / 'generated' / 'THIRD-PARTY-NOTICES.txt'
TIMEOUT = 60


def sample_pdf(pages: int) -> bytes:
    """A minimal valid PDF with the given number of empty pages and a correct xref table."""
    kids = ' '.join(f'{3 + n} 0 R' for n in range(pages))
    objects = [
        '<< /Type /Catalog /Pages 2 0 R >>',
        f'<< /Type /Pages /Kids [{kids}] /Count {pages} >>',
    ] + ['<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << >> >>'] * pages
    out = bytearray(b'%PDF-1.7\n')
    offsets = []
    for number, body in enumerate(objects, start=1):
        offsets.append(len(out))
        out += f'{number} 0 obj\n{body}\nendobj\n'.encode('ascii')
    xref = len(out)
    out += f'xref\n0 {len(objects) + 1}\n0000000000 65535 f \n'.encode('ascii')
    out += b''.join(f'{offset:010d} 00000 n \n'.encode('ascii') for offset in offsets)
    out += f'trailer\n<< /Size {len(objects) + 1} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n'.encode('ascii')
    return bytes(out)


def check_files(install: Path, folder: str, lock: dict) -> list[str]:
    """Problems with an engine folder: missing, extra or changed files."""
    problems = []
    engine = install / folder
    pinned = {file['name']: file for file in lock['files']}
    present = {path.name for path in engine.iterdir()} if engine.is_dir() else set()
    for name in sorted(set(pinned) - present):
        problems.append(f'{folder}/{name} is missing')
    for name in sorted(present - set(pinned)):
        problems.append(f'{folder}/{name} is not in the lock')
    for name in sorted(set(pinned) & present):
        data = (engine / name).read_bytes()
        if len(data) != pinned[name]['bytes'] or hashlib.sha256(data).hexdigest() != pinned[name]['sha256']:
            problems.append(f'{folder}/{name} does not match the lock')
    return problems


def run_qpdf(engine: Path, lock: dict) -> list[str]:
    problems = []
    qpdf = str(engine / 'qpdf.exe')
    version = subprocess.run([qpdf, '--version'], capture_output=True, text=True, timeout=TIMEOUT)
    first = version.stdout.splitlines()[0] if version.stdout else ''
    if version.returncode != 0 or first != f"qpdf version {lock['version']}":
        problems.append(f'qpdf --version printed {first!r} (exit {version.returncode})')
    with tempfile.TemporaryDirectory() as folder:
        sample = Path(folder) / 'three pages.pdf'
        sample.write_bytes(sample_pdf(3))
        pages = subprocess.run([qpdf, '--show-npages', str(sample)], capture_output=True, text=True, timeout=TIMEOUT)
        if pages.returncode != 0 or pages.stdout.strip() != '3':
            problems.append(f'qpdf --show-npages printed {pages.stdout.strip()!r} (exit {pages.returncode}): {pages.stderr.strip()}')
    return problems


def run_ffmpeg(engine: Path, lock: dict) -> list[str]:
    problems = []
    ffmpeg, ffprobe = str(engine / 'ffmpeg.exe'), str(engine / 'ffprobe.exe')
    version = subprocess.run([ffmpeg, '-hide_banner', '-version'], capture_output=True, text=True, timeout=TIMEOUT)
    first = version.stdout.splitlines()[0] if version.stdout else ''
    if version.returncode != 0 or not first.startswith(f"ffmpeg version {lock['version'].split()[0]} "):
        problems.append(f'ffmpeg -version printed {first!r} (exit {version.returncode})')
    with tempfile.TemporaryDirectory() as folder:
        mp3 = Path(folder) / 'tone ü.mp3'
        made = subprocess.run(
            [ffmpeg, '-hide_banner', '-loglevel', 'error', '-nostdin', '-f', 'lavfi',
             '-i', 'sine=frequency=440:sample_rate=48000:duration=2', '-ac', '2',
             '-c:a', 'libmp3lame', '-q:a', '2', '-f', 'mp3', str(mp3)],
            capture_output=True, text=True, timeout=TIMEOUT,
        )
        if made.returncode != 0:
            return problems + [f'ffmpeg could not make an MP3 (exit {made.returncode}): {made.stderr.strip()}']
        probe = subprocess.run(
            [ffprobe, '-v', 'error', '-protocol_whitelist', 'file', '-select_streams', 'a:0',
             '-show_entries', 'stream=codec_name,channels:format=duration', '-of', 'json', str(mp3)],
            capture_output=True, text=True, timeout=TIMEOUT,
        )
        try:
            if probe.returncode != 0:
                raise ValueError(probe.returncode)
            info = json.loads(probe.stdout)
            stream, duration = info['streams'][0], float(info['format']['duration'])
        except (ValueError, KeyError, IndexError):
            return problems + [f'ffprobe could not read the MP3 (exit {probe.returncode}): {probe.stderr.strip()}']
        if (stream.get('codec_name'), stream.get('channels')) != ('mp3', 2) or not 1.9 <= duration <= 2.2:
            problems.append(f'ffprobe read {stream.get("codec_name")}, {stream.get("channels")} channels, {duration} s; expected mp3, 2, 2 s')
    return problems


def run_heif(engine: Path, lock: dict) -> list[str]:
    problems = []
    helper = str(engine / 'convertit-heif.exe')
    version = subprocess.run([helper, '--version'], capture_output=True, text=True, timeout=TIMEOUT)
    lines = version.stdout.splitlines()
    libheif = lock['version'].split(' (')[0]
    if version.returncode != 0 or lines[:2] != ['convertit-heif 1', libheif]:
        problems.append(f'convertit-heif --version printed {lines[:2]!r} (exit {version.returncode})')
    with tempfile.TemporaryDirectory() as folder:
        output = Path(folder) / 'photo ü.raw'
        run = subprocess.run(
            [helper, '--max-pixels', '100000000', str(HEIF_SAMPLE), str(output)],
            capture_output=True, text=True, timeout=TIMEOUT,
        )
        try:
            if run.returncode != 0:
                raise ValueError(run.returncode)
            info = json.loads(run.stdout)
            size = (info['width'], info['height'], output.stat().st_size)
        except (ValueError, KeyError, OSError):
            return problems + [f'convertit-heif could not decode {HEIF_SAMPLE.name} (exit {run.returncode}): {run.stdout.strip()}']
        # Shown 48 by 64 after its mirror and quarter turn; 8-bit RGB with no profile.
        if size != (48, 64, 48 * 64 * 3):
            problems.append(f'convertit-heif decoded {HEIF_SAMPLE.name} to {size}; expected (48, 64, 9216)')
    return problems


PORTABLE_FILES = {
    'convertit.exe', 'portable.txt', 'LICENSE.txt', 'THIRD-PARTY-NOTICES.txt', 'engine', 'pdf-engine', 'heif-engine',
}


def check(
    install: Path, notices: Path, pdf_lock: dict, media_lock: dict, heif_lock: dict, portable: bool = False,
) -> list[str]:
    """The problems found; empty if the installation, or the portable copy, is as expected."""
    problems = []
    for name in ('convertit.exe', 'portable.txt' if portable else 'uninstall.exe'):
        if not (install / name).is_file():
            problems.append(f'{name} is missing')
    if portable:
        # Before its first start a portable copy holds only what the zip put there.
        for name in sorted({path.name for path in install.iterdir()} - PORTABLE_FILES):
            problems.append(f'{name} is not part of the portable copy')
    for installed, expected in (('LICENSE.txt', ROOT / 'LICENSE'), ('THIRD-PARTY-NOTICES.txt', notices)):
        path = install / installed
        if not path.is_file():
            problems.append(f'{installed} is missing')
        elif path.read_bytes().replace(b'\r\n', b'\n') != expected.read_bytes().replace(b'\r\n', b'\n'):
            problems.append(f'{installed} differs from {expected.relative_to(ROOT) if expected.is_relative_to(ROOT) else expected}')
    problems += check_files(install, 'pdf-engine', pdf_lock)
    problems += check_files(install, 'engine', media_lock)
    problems += check_files(install, 'heif-engine', heif_lock)
    if problems:
        return problems
    return (
        run_qpdf(install / 'pdf-engine', pdf_lock)
        + run_ffmpeg(install / 'engine', media_lock)
        + run_heif(install / 'heif-engine', heif_lock)
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('install', type=Path, help='the folder the installer wrote, or the unpacked portable copy')
    parser.add_argument('--notices', type=Path, default=DEFAULT_NOTICES, help='the generated notices file (default: %(default)s)')
    parser.add_argument('--portable', action='store_true', help='check an unpacked portable copy instead')
    args = parser.parse_args(argv)
    # Paths may hold characters the console's code page lacks, such as in CI's test folder.
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(errors='backslashreplace')
    pdf_lock = json.loads(PDF_LOCK.read_text(encoding='utf-8'))
    media_lock = json.loads(MEDIA_LOCK.read_text(encoding='utf-8'))
    heif_lock = json.loads(HEIF_LOCK.read_text(encoding='utf-8'))
    problems = check(args.install, args.notices, pdf_lock, media_lock, heif_lock, args.portable)
    for problem in problems:
        print(f'error: {problem}', file=sys.stderr)
    if problems:
        return 1
    print(
        f'{args.install}: {"portable copy" if args.portable else "installation"} matches; qpdf {pdf_lock["version"]} runs from pdf-engine, and '
        f'FFmpeg {media_lock["version"]} from engine made an MP3, and the HEIC and AVIF helper '
        f'({heif_lock["version"]}) from heif-engine decoded a HEIC'
    )
    return 0


if __name__ == '__main__':
    sys.exit(main())
