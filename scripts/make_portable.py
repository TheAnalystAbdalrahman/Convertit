#!/usr/bin/env python3
"""Make the portable zip (#138): Convertit to run from a folder or USB stick, without installing.

The zip holds a Convertit folder laid out as the installer lays out an installation. The files
come from the installer's own list (`bundle.resources` in src-tauri/tauri.installer.conf.json),
so the two cannot drift apart: convertit.exe, the engines, LICENSE.txt and the notices. It adds
portable.txt, whose presence beside convertit.exe turns portable mode on (src-tauri/src/portable.rs).

Usage, from the repository root, after the release build, fetch_engines.py and
third_party_notices.py:
    python scripts/make_portable.py OUT_DIR
It writes OUT_DIR/Convertit-<version>-portable.zip and prints its path.
"""

from __future__ import annotations

import argparse
import json
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SRC_TAURI = ROOT / 'src-tauri'
FOLDER = 'Convertit'
MARKER = 'portable.txt'
MARKER_TEXT = (
    'This file makes this copy of Convertit portable. It keeps Recent conversions and its other\r\n'
    'data in the data folder beside convertit.exe, not in your user profile, so the data moves\r\n'
    'with the folder. Keep this file beside convertit.exe.\r\n'
)


def layout(src_tauri: Path) -> list[tuple[Path, str]]:
    """Each file of the portable copy: where it comes from, and its path in the copy."""
    config = json.loads((src_tauri / 'tauri.installer.conf.json').read_text(encoding='utf-8'))
    files = [(src_tauri / 'target' / 'release' / 'convertit.exe', 'convertit.exe')]
    for source, target in config['bundle']['resources'].items():
        if source.endswith('/*'):
            folder = src_tauri / source[:-2]
            found = sorted(path for path in folder.iterdir() if path.is_file()) if folder.is_dir() else []
            if not found:
                raise FileNotFoundError(f'{folder} holds no files')
            files += [(path, f'{target.rstrip("/")}/{path.name}') for path in found]
        else:
            files.append(((src_tauri / source).resolve(), target))
    return files


def make(out: Path, src_tauri: Path = SRC_TAURI) -> Path:
    """Writes the zip into `out` and returns its path."""
    version = json.loads((src_tauri / 'tauri.conf.json').read_text(encoding='utf-8'))['version']
    files = layout(src_tauri)
    missing = [str(source) for source, _ in files if not source.is_file()]
    if missing:
        raise FileNotFoundError('missing: ' + ', '.join(missing))
    out.mkdir(parents=True, exist_ok=True)
    path = out / f'{FOLDER}-{version}-portable.zip'
    with zipfile.ZipFile(path, 'w', zipfile.ZIP_DEFLATED) as archive:
        for source, target in files:
            archive.write(source, f'{FOLDER}/{target}')
        archive.writestr(f'{FOLDER}/{MARKER}', MARKER_TEXT)
    return path


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('out', type=Path, help='the folder to write the zip into')
    args = parser.parse_args(argv)
    try:
        path = make(args.out)
    except FileNotFoundError as error:
        print(f'error: {error}', file=sys.stderr)
        return 1
    print(path)
    return 0


if __name__ == '__main__':
    sys.exit(main())
