#!/usr/bin/env python3
"""Check File Explorer's "Convert with Convertit" menu entry in the current user's registry (#134).

With --present, every file type src-tauri/windows/explorer-menu.nsh lists must have the verb, and
its icon and command must name INSTALL_DIR's convertit.exe, the command passing the selected
file. With --absent, no file type may keep any part of the verb, not even an empty key, as
after an uninstall.

Usage, on Windows, after the installer or uninstaller has run:
    python scripts/check_explorer_menu.py --present INSTALL_DIR
    python scripts/check_explorer_menu.py --absent
"""

from __future__ import annotations

import argparse
import ntpath
import re
import sys
from pathlib import Path
from typing import Optional, Protocol

ROOT = Path(__file__).resolve().parent.parent
HOOK = ROOT / 'src-tauri' / 'windows' / 'explorer-menu.nsh'
VERB = r'Software\Classes\SystemFileAssociations\.{ext}\shell\Convertit'
COMMAND = r'\command'


class Registry(Protocol):
    """Keys under HKEY_CURRENT_USER."""

    def exists(self, key: str) -> bool: ...

    def read(self, key: str, value: str) -> Optional[str]:
        """A string value; None when the key or value is missing or not a string."""


def listed_types(hook: str) -> list[str]:
    """The file types the hook adds the verb to."""
    return re.findall(r'^\s*!insertmacro CONVERTIT_ADD_VERB (\S+)\s*$', hook, re.M)


def same_file(a: str, b: str) -> bool:
    """Whether two Windows paths name the same file, as far as their text says: case and
    separators are ignored, and `.` and `..` resolved."""
    return ntpath.normcase(ntpath.normpath(a)) == ntpath.normcase(ntpath.normpath(b))


def check(types: list[str], registry: Registry, install: Optional[str]) -> list[str]:
    """The problems found: with `install`, entries missing or wrong; without, entries left."""
    problems = []
    for ext in types:
        key = VERB.format(ext=ext)
        if install is None:
            if registry.exists(key):
                problems.append(f'.{ext}: the menu entry was left behind')
            continue
        exe = ntpath.join(install, 'convertit.exe')
        for value, want in (('', 'Convert with Convertit'), ('MultiSelectModel', 'Player')):
            got = registry.read(key, value)
            if got != want:
                problems.append(f'.{ext}: {value or "the label"} is {got!r}, not {want!r}')
        for path, value, shape in (
            (key, 'Icon', r'"([^"]+)",0'),
            (key + COMMAND, '', r'"([^"]+)" "%1"'),
        ):
            got = registry.read(path, value)
            match = re.fullmatch(shape, got or '')
            if not match or not same_file(match.group(1), exe):
                name = value or 'the command'
                problems.append(f'.{ext}: {name} is {got!r}, not {shape} naming {exe}')
    return problems


class WindowsRegistry:
    def __init__(self) -> None:
        import winreg

        self.winreg = winreg

    def exists(self, key: str) -> bool:
        try:
            self.winreg.OpenKey(self.winreg.HKEY_CURRENT_USER, key).Close()
        except FileNotFoundError:
            return False
        return True

    def read(self, key: str, value: str) -> Optional[str]:
        try:
            with self.winreg.OpenKey(self.winreg.HKEY_CURRENT_USER, key) as handle:
                data, kind = self.winreg.QueryValueEx(handle, value)
        except FileNotFoundError:
            return None
        return data if kind in (self.winreg.REG_SZ, self.winreg.REG_EXPAND_SZ) else None


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--present', metavar='INSTALL_DIR', help='the folder the installer wrote')
    mode.add_argument('--absent', action='store_true', help='check that the uninstaller removed the entry')
    args = parser.parse_args(argv)
    types = listed_types(HOOK.read_text(encoding='utf-8'))
    if not types:
        print(f'error: {HOOK} lists no file types', file=sys.stderr)
        return 1
    problems = check(types, WindowsRegistry(), None if args.absent else args.present)
    for problem in problems:
        print(f'error: {problem}', file=sys.stderr)
    if problems:
        return 1
    print(f'the menu entry is {"gone from" if args.absent else "set for"} {len(types)} file types')
    return 0


if __name__ == '__main__':
    sys.exit(main())
