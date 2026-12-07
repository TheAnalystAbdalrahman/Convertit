#!/usr/bin/env python3
"""Check File Explorer's "Convert with Convertit" menu entry in the current user's registry (#134).

With --present, every file type src-tauri/windows/explorer-menu.nsh lists must have the verb, and
its icon and command must name INSTALL_DIR's convertit.exe, the command passing the selected
file. With --absent, no file type may keep any part of the verb, not even an empty key, as
after an uninstall.

--plant, before the install, writes values another app could keep in the keys the uninstaller
tidies up, and refuses if any is there already. It runs only on a GitHub-hosted runner: a fresh
machine for one job, where nothing else writes those keys while the check runs, so removing them
afterwards cannot race another app. It records each value and key in a key of its own before it
writes it, so the record covers everything written even if a write fails or the run stops.
--absent --planted then also checks that each was kept, and removes them. --unplant removes them
after a failed run. Only what was recorded is removed, and only while it is as it was written.

Usage, on Windows, after the installer or uninstaller has run:
    python scripts/check_explorer_menu.py --present INSTALL_DIR
    python scripts/check_explorer_menu.py --absent
"""

from __future__ import annotations

import argparse
import json
import ntpath
import os
import re
import sys
from collections.abc import Mapping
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
# Where --plant records the values it wrote and the keys it created: a key of its own.
RECORD = r'Software\ConvertitMenuCheck'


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


class Store(Registry, Protocol):
    """Keys under HKEY_CURRENT_USER that can be changed."""

    def create_key(self, key: str) -> None: ...

    def set(self, key: str, value: str, kind: str, data: object) -> None: ...

    def delete_value(self, key: str, value: str) -> None: ...

    def is_empty(self, key: str) -> bool:
        """Whether the key holds no value and no subkey."""

    def delete_key(self, key: str) -> None:
        """Deletes an empty key."""


def parents(key: str) -> list[str]:
    """`key` and the keys above it from SystemFileAssociations down, the outermost first."""
    base = r'Software\Classes\SystemFileAssociations'
    parts = key[len(base) + 1 :].split('\\')
    return [base] + [base + '\\' + '\\'.join(parts[: n + 1]) for n in range(len(parts))]


def load_record(store: Store) -> Optional[dict]:
    """What --plant wrote, or None when nothing is planted."""
    text = store.read(RECORD, 'planted')
    return None if text is None else json.loads(text)


def disposable(env: Mapping[str, str]) -> bool:
    """Whether this runs on a GitHub-hosted runner: a fresh machine for one job, where nothing
    else writes the keys --plant shares with other apps while the check runs."""
    return env.get('GITHUB_ACTIONS') == 'true' and env.get('RUNNER_ENVIRONMENT') == 'github-hosted'


def plant(store: Store) -> list[str]:
    """Writes KEEPERS and records what it wrote, values and the keys it created, so that
    unplant removes only that. Refuses, writing nothing, if any value is there already or
    an earlier planting was not removed. If a write fails, what was written is removed."""
    there = [
        f'{key}: {value or "the default value"} is there already'
        for key, value, *_ in KEEPERS
        if store.raw(key, value) is not None
    ]
    if store.exists(RECORD):
        there.append(f'{RECORD} is there: run --unplant to remove an earlier planting first')
    if there:
        return there
    record: dict = {'values': [], 'keys': []}

    def save() -> None:
        store.set(RECORD, 'planted', 'string', json.dumps(record))

    try:
        store.create_key(RECORD)
        save()
        # Each key and value is recorded before it is written, so the saved record always
        # covers what is there, whichever write fails; one recorded but never written is skipped.
        for index, (key, value, kind, data) in enumerate(KEEPERS):
            for parent in parents(key):
                if not store.exists(parent):
                    record['keys'].append(parent)
                    save()
                    store.create_key(parent)
            record['values'].append(index)
            save()
            store.set(key, value, kind, data)
    except Exception:
        unplant(store)
        raise
    return []


def unplant(store: Store) -> list[str]:
    """Removes what plant recorded: each planted value that is still exactly as it was
    written, then each key it created that is now empty. A value changed since is left, and
    reported. With nothing recorded, nothing else is touched; a record key left empty by a
    planting that stopped before its first save is removed."""
    record = load_record(store)
    if record is None:
        if store.exists(RECORD) and store.is_empty(RECORD):
            store.delete_key(RECORD)
        return []
    left = []
    for index in record['values']:
        key, value, kind, data = KEEPERS[index]
        got = store.raw(key, value)
        if got == (kind, data):
            store.delete_value(key, value)
        elif got is not None:
            left.append(f'{key}: {value or "the default value"} changed after it was planted, so it was left')
    # The innermost first, so a parent is empty once its planted child is gone.
    for key in reversed(record['keys']):
        if store.exists(key) and store.is_empty(key):
            store.delete_key(key)
    store.delete_value(RECORD, 'planted')
    if store.is_empty(RECORD):
        store.delete_key(RECORD)
    return left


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

    def create_key(self, key: str) -> None:
        self.winreg.CreateKey(self.winreg.HKEY_CURRENT_USER, key).Close()

    def set(self, key: str, value: str, kind: str, data: object) -> None:
        with self.winreg.CreateKey(self.winreg.HKEY_CURRENT_USER, key) as handle:
            self.winreg.SetValueEx(handle, value, 0, getattr(self.winreg, self.KINDS[kind]), data)

    def delete_value(self, key: str, value: str) -> None:
        try:
            access = self.winreg.KEY_ALL_ACCESS
            with self.winreg.OpenKey(self.winreg.HKEY_CURRENT_USER, key, 0, access) as handle:
                self.winreg.DeleteValue(handle, value)
        except FileNotFoundError:
            pass

    def is_empty(self, key: str) -> bool:
        with self.winreg.OpenKey(self.winreg.HKEY_CURRENT_USER, key) as handle:
            subkeys, values, _ = self.winreg.QueryInfoKey(handle)
        return not subkeys and not values

    def delete_key(self, key: str) -> None:
        # DeleteKey refuses a key that has subkeys; is_empty is checked first for values.
        self.winreg.DeleteKey(self.winreg.HKEY_CURRENT_USER, key)


def main(argv: list[str] | None = None, env: Optional[Mapping[str, str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--present', metavar='INSTALL_DIR', help='the folder the installer wrote')
    mode.add_argument('--absent', action='store_true', help='check that the uninstaller removed the entry')
    mode.add_argument(
        '--plant', action='store_true', help='before an install, write values the uninstaller must keep'
    )
    mode.add_argument(
        '--unplant', action='store_true', help='remove what --plant wrote, if it is still as written'
    )
    parser.add_argument(
        '--planted',
        action='store_true',
        help='with --absent, check the planted values were kept, and remove them',
    )
    args = parser.parse_args(argv)
    if args.planted and not args.absent:
        parser.error('--planted goes with --absent')
    if args.plant and not disposable(os.environ if env is None else env):
        print(
            'error: --plant writes into keys other apps share, so it runs only on a GitHub-hosted runner',
            file=sys.stderr,
        )
        return 1
    if args.plant or args.unplant:
        registry = WindowsRegistry()
        problems = plant(registry) if args.plant else unplant(registry)
        for problem in problems:
            print(f'error: {problem}', file=sys.stderr)
        if problems:
            return 1
        print(f'planted {len(KEEPERS)} values the uninstaller must keep' if args.plant else 'nothing planted is left')
        return 0
    types = listed_types(HOOK.read_text(encoding='utf-8'))
    if not types:
        print(f'error: {HOOK} lists no file types', file=sys.stderr)
        return 1
    registry = WindowsRegistry()
    problems = check(types, registry, None if args.absent else args.present)
    if args.planted:
        problems += check_kept(registry)
        problems += unplant(registry)
    for problem in problems:
        print(f'error: {problem}', file=sys.stderr)
    if problems:
        return 1
    print(f'the menu entry is {"gone from" if args.absent else "set for"} {len(types)} file types')
    return 0


if __name__ == '__main__':
    sys.exit(main())
