#!/usr/bin/env python3
"""Run an unpacked portable Convertit briefly and check it kept its data beside it (#138).

It starts convertit.exe from FOLDER and waits until WebView2 has made its own folder in
data\\webview, which shows that the window started with the portable data folder. Then it
stops Convertit. It fails if, meanwhile:
- anything new appeared at the top of %APPDATA% or %LOCALAPPDATA%, apart from Temp;
- a registry key, value name or text value under HKEY_CURRENT_USER\\Software that names
  Convertit appeared. Windows' own records of programs that ran are not counted:
  AppCompatFlags and the MuiCache.

Usage: python scripts/smoke_portable.py FOLDER
"""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
import time
from pathlib import Path

WAIT = 90
# How long Convertit keeps running once WebView2's folder is there, for what it writes once the
# page has loaded.
SETTLE = 5
# Where Windows itself records programs that ran; Convertit does not write there.
WINDOWS_RECORDS = (
    'software\\microsoft\\windows nt\\currentversion\\appcompatflags',
    'software\\classes\\local settings\\software\\microsoft\\windows\\shell\\muicache',
)


def profile_entries() -> set[str]:
    """The entries at the top of %APPDATA% and %LOCALAPPDATA%, apart from Temp."""
    found = set()
    for variable in ('APPDATA', 'LOCALAPPDATA'):
        folder = Path(os.environ[variable])
        found |= {str(path) for path in folder.iterdir() if path.name.lower() != 'temp'}
    return found


def registry_mentions(word: str = 'convertit') -> set[str]:
    """Keys, value names and text values under HKCU\\Software that contain `word`."""
    import winreg

    found = set()
    pending = ['Software']
    while pending:
        path = pending.pop()
        if path.lower().startswith(WINDOWS_RECORDS):
            continue
        try:
            key = winreg.OpenKey(winreg.HKEY_CURRENT_USER, path)
        except OSError:
            continue
        with key:
            if word in path.lower():
                found.add(path)
            index = 0
            while True:
                try:
                    pending.append(f'{path}\\{winreg.EnumKey(key, index)}')
                except OSError:
                    break
                index += 1
            index = 0
            while True:
                try:
                    name, data, _ = winreg.EnumValue(key, index)
                except OSError:
                    break
                index += 1
                if word in name.lower() or (isinstance(data, str) and word in data.lower()):
                    found.add(f'{path}\\{name} = {data}')
    return found


def watch(app: subprocess.Popen, marker: Path, wait: float = WAIT, settle: float = SETTLE) -> list[str]:
    """Waits up to `wait` seconds for WebView2's folder `marker`, then `settle` seconds more, and
    gives the problems: no folder, or `app` ending by itself at any point. `app` is left running."""
    deadline = time.monotonic() + wait
    while not marker.is_dir() and app.poll() is None and time.monotonic() < deadline:
        time.sleep(0.25)
    if app.poll() is None and not marker.is_dir():
        return [f'WebView2 made no folder in {marker.parent} within {wait} s']
    end = time.monotonic() + settle
    while app.poll() is None and time.monotonic() < end:
        time.sleep(0.25)
    if app.poll() is not None:
        return [f'convertit.exe ended by itself, with exit code {app.returncode}']
    return []


def smoke(folder: Path) -> list[str]:
    """The problems found; empty if the portable copy ran as it should."""
    exe = folder / 'convertit.exe'
    marker = folder / 'data' / 'webview' / 'EBWebView'
    profile, registry = profile_entries(), registry_mentions()
    # Started from another folder, as from File Explorer: the data folder is found from the exe.
    # Without the test overrides CI sets, such as CONVERTIT_ENGINE_DIR, as on a user's PC.
    env = {name: value for name, value in os.environ.items() if not name.upper().startswith('CONVERTIT_')}
    app = subprocess.Popen([str(exe)], cwd=os.environ.get('RUNNER_TEMP', folder.anchor), env=env)
    try:
        problems = watch(app, marker)
    finally:
        app.kill()
        app.wait()
    # WebView2's own processes close once Convertit has gone.
    time.sleep(5)
    for entry in sorted(profile_entries() - profile):
        problems.append(f'new in the profile: {entry}')
    for entry in sorted(registry_mentions() - registry):
        problems.append(f'new in the registry: HKCU\\{entry}')
    return problems


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('folder', type=Path, help='the unpacked Convertit folder')
    args = parser.parse_args(argv)
    # Paths may hold characters the console's code page lacks, such as in CI's test folder.
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(errors='backslashreplace')
    problems = smoke(args.folder)
    for problem in problems:
        print(f'error: {problem}', file=sys.stderr)
    if problems:
        return 1
    print(f'{args.folder}: Convertit ran with its data in data, and left nothing in the profile or the registry')
    return 0


if __name__ == '__main__':
    sys.exit(main())
