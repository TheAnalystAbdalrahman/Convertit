#!/usr/bin/env python3
"""Check File Explorer's "Convert with Convertit" menu entry in the current user's registry (#134).

With --present, every file type src-tauri/windows/explorer-menu.nsh lists must have the verb, and
its icon and command must name INSTALL_DIR's convertit.exe, the command passing the selected
file. With --absent, no file type may keep any part of the verb, not even an empty key, as
after an uninstall.

--plant, before the install, writes values another app could keep in the keys the uninstaller
tidies up, and refuses if any is there already. --absent --planted then also checks that each
was kept, and removes them.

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
# Values that are not Convertit's, in keys the uninstaller removes when they are empty: a
# default value that is a number, a default string longer than NSIS reads, and a named binary
# value. The uninstaller must keep them and the keys that hold them.
KEEPERS = (
    (r'Software\Classes\SystemFileAssociations\.png', '', 'dword', 7),
    (r'Software\Classes\SystemFileAssociations\.jpg\shell', '', 'string', 'kept ' * 2000),
    (r'Software\Classes\SystemFileAssociations\.webp\shell', 'Kept', 'binary', b'\x01\x02'),
)


class Registry(Protocol):
    """Keys under HKEY_CURRENT_USER."""

    def exists(self, key: str) -> bool: ...

    def read(self, key: str, value: str) -> Optional[str]:
        """A string value; None when the key or value is missing or not a string."""

    def raw(self, key: str, value: str) -> Optional[tuple[str, object]]:
        """A value's kind, 'dword', 'string', 'binary' or 'other', and data; None when missing."""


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


def check_kept(registry: Registry) -> list[str]:
    """The planted values the uninstaller did not keep as they were."""
    return [
        f'{key}: {value or "the default value"} was not kept'
        for key, value, kind, data in KEEPERS
        if registry.raw(key, value) != (kind, data)
    ]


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

    KINDS = {'dword': 'REG_DWORD', 'string': 'REG_SZ', 'binary': 'REG_BINARY'}

    def raw(self, key: str, value: str) -> Optional[tuple[str, object]]:
        try:
            with self.winreg.OpenKey(self.winreg.HKEY_CURRENT_USER, key) as handle:
                data, kind = self.winreg.QueryValueEx(handle, value)
        except FileNotFoundError:
            return None
        names = {getattr(self.winreg, name): short for short, name in self.KINDS.items()}
        return names.get(kind, 'other'), data

    def plant(self) -> list[str]:
        """Writes KEEPERS, unless any is there already, which it reports instead."""
        there = [
            f'{key}: {value or "the default value"} is there already'
            for key, value, *_ in KEEPERS
            if self.raw(key, value) is not None
        ]
        if there:
            return there
        for key, value, kind, data in KEEPERS:
            with self.winreg.CreateKey(self.winreg.HKEY_CURRENT_USER, key) as handle:
                self.winreg.SetValueEx(handle, value, 0, getattr(self.winreg, self.KINDS[kind]), data)
        return []

    def unplant(self) -> None:
        """Removes KEEPERS, and then each key that holds them, and its parents up to
        SystemFileAssociations, while it holds nothing else."""
        for key, value, *_ in KEEPERS:
            try:
                access = self.winreg.KEY_ALL_ACCESS
                with self.winreg.OpenKey(self.winreg.HKEY_CURRENT_USER, key, 0, access) as handle:
                    self.winreg.DeleteValue(handle, value)
            except FileNotFoundError:
                pass
            while not key.endswith('SystemFileAssociations'):
                try:
                    with self.winreg.OpenKey(self.winreg.HKEY_CURRENT_USER, key) as handle:
                        subkeys, values, _ = self.winreg.QueryInfoKey(handle)
                    if subkeys or values:
                        break
                    self.winreg.DeleteKey(self.winreg.HKEY_CURRENT_USER, key)
                except FileNotFoundError:
                    pass
                key = key.rsplit('\\', 1)[0]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--present', metavar='INSTALL_DIR', help='the folder the installer wrote')
    mode.add_argument('--absent', action='store_true', help='check that the uninstaller removed the entry')
    mode.add_argument(
        '--plant', action='store_true', help='before an install, write values the uninstaller must keep'
    )
    parser.add_argument(
        '--planted',
        action='store_true',
        help='with --absent, check the planted values were kept, and remove them',
    )
    args = parser.parse_args(argv)
    if args.planted and not args.absent:
        parser.error('--planted goes with --absent')
    if args.plant:
        problems = WindowsRegistry().plant()
        for problem in problems:
            print(f'error: {problem}', file=sys.stderr)
        if problems:
            return 1
        print(f'planted {len(KEEPERS)} values the uninstaller must keep')
        return 0
    types = listed_types(HOOK.read_text(encoding='utf-8'))
    if not types:
        print(f'error: {HOOK} lists no file types', file=sys.stderr)
        return 1
    registry = WindowsRegistry()
    problems = check(types, registry, None if args.absent else args.present)
    if args.planted:
        problems += check_kept(registry)
        registry.unplant()
    for problem in problems:
        print(f'error: {problem}', file=sys.stderr)
    if problems:
        return 1
    print(f'the menu entry is {"gone from" if args.absent else "set for"} {len(types)} file types')
    return 0


if __name__ == '__main__':
    sys.exit(main())
