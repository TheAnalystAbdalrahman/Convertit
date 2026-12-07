#!/usr/bin/env python3
"""Check File Explorer's "Convert with Convertit" menu entry in the current user's registry (#134).

With --present, every file type src-tauri/windows/explorer-menu.nsh lists must have the verb, and
its command must start INSTALL_DIR's convertit.exe with the selected file. With --absent, none
may have it, as after an uninstall.

Usage, on Windows, after the installer or uninstaller has run:
    python scripts/check_explorer_menu.py --present INSTALL_DIR
    python scripts/check_explorer_menu.py --absent
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path
from typing import Callable, Optional

ROOT = Path(__file__).resolve().parent.parent
HOOK = ROOT / 'src-tauri' / 'windows' / 'explorer-menu.nsh'
VERB = r'Software\Classes\SystemFileAssociations\.{ext}\shell\Convertit'
COMMAND = r'\command'

# Reads a value of a key under HKEY_CURRENT_USER: None when the key or value is missing.
Reader = Callable[[str, str], Optional[str]]


def listed_types(hook: str) -> list[str]:
    """The file types the hook adds the verb to."""
    return re.findall(r'^\s*!insertmacro CONVERTIT_ADD_VERB (\S+)\s*$', hook, re.M)


def check(types: list[str], read: Reader, install: Optional[Path]) -> list[str]:
    """The problems found: with `install`, entries missing or wrong; without, entries left."""
    problems = []
    for ext in types:
        key = VERB.format(ext=ext)
        name = read(key, '')
        if install is None:
            if name is not None or read(key + COMMAND, '') is not None:
                problems.append(f'.{ext}: the menu entry was left behind')
            continue
        exe = install / 'convertit.exe'
        expected = {
            (key, ''): 'Convert with Convertit',
            (key, 'Icon'): f'"{exe}",0',
            (key, 'MultiSelectModel'): 'Player',
            (key + COMMAND, ''): f'"{exe}" "%1"',
        }
        for (path, value), want in expected.items():
            got = read(path, value)
            if got != want:
                problems.append(f'.{ext}: {path} {value or "(default)"} is {got!r}, not {want!r}')
    return problems


def registry_reader() -> Reader:
    import winreg

    def read(path: str, value: str) -> Optional[str]:
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, path) as key:
                data, kind = winreg.QueryValueEx(key, value)
        except OSError:
            return None
        return data if kind in (winreg.REG_SZ, winreg.REG_EXPAND_SZ) else repr(data)

    return read


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--present', type=Path, metavar='INSTALL_DIR', help='the folder the installer wrote')
    mode.add_argument('--absent', action='store_true', help='check that the uninstaller removed the entry')
    args = parser.parse_args(argv)
    types = listed_types(HOOK.read_text(encoding='utf-8'))
    if not types:
        print(f'error: {HOOK} lists no file types', file=sys.stderr)
        return 1
    problems = check(types, registry_reader(), None if args.absent else args.present.resolve())
    for problem in problems:
        print(f'error: {problem}', file=sys.stderr)
    if problems:
        return 1
    print(f'the menu entry is {"gone from" if args.absent else "set for"} {len(types)} file types')
    return 0


if __name__ == '__main__':
    sys.exit(main())
