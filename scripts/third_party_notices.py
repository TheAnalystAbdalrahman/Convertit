#!/usr/bin/env python3
"""Write the third-party notices file the Convertit installer ships (docs/licensing.md section 5).

It covers what licence_inventory.py counts as shipped: the Rust crates linked into
convertit.exe and the npm packages bundled into the frontend. For each, it copies every
licence file anywhere in the package's own folder (LICENSE*, COPYING*, NOTICE*, COPYRIGHT*,
PATENTS* and UNLICENSE*, but not code such as license.rs, and Cargo's license-file), so
notices for code a crate vendors, such as Unicode tables or a C library, are kept too.
Packages that hold none take theirs from notices/packages.json, keyed by name and version. A package with no licence text at all, or an entry in
notices/packages.json for a package that no longer ships, stops the run.

Identical texts are written once, with the packages that use them. Packages under a licence
that requires their source to be available (MPL-2.0) say where it is.

Engines and the WebView2 SDK are not covered here yet; see docs/licensing.md.

Usage, from the repository root:
    python scripts/third_party_notices.py                  # writes src-tauri/generated/THIRD-PARTY-NOTICES.txt
    python scripts/third_party_notices.py --out FILE
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import os
import re
import subprocess
import sys
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
NOTICES = ROOT / 'notices'
DEFAULT_OUT = ROOT / 'src-tauri' / 'generated' / 'THIRD-PARTY-NOTICES.txt'

# Loaded by path, so the script also works under `python -I`.
_spec = importlib.util.spec_from_file_location('licence_inventory', ROOT / 'scripts' / 'licence_inventory.py')
licence_inventory = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(licence_inventory)

LICENCE_FILE = re.compile(r'(licen[cs]e|copying|notice|copyright|patents|unlicense)([-._ ].*)?', re.IGNORECASE)
# Extensions of code and data, which are not notices even when named like one (license.rs).
# Licence files carry no extension, a text one, or a licence name (LICENSE.MIT, LICENSE-APACHE-2.0).
CODE_SUFFIXES = {
    '.rs', '.js', '.mjs', '.cjs', '.ts', '.mts', '.cts', '.jsx', '.tsx', '.map', '.json', '.toml',
    '.py', '.c', '.h', '.cc', '.cpp', '.hpp', '.go', '.java', '.html', '.css', '.sh', '.ps1',
    '.yml', '.yaml', '.lock', '.png', '.svg',
}
# Folders inside a package that hold other packages or version control, not its notices.
SKIPPED_FOLDERS = {'node_modules', '.git'}
# Licences whose terms ask that the source be available to recipients.
SOURCE_NEEDED = licence_inventory.WEAK_COPYLEFT


class NoticeError(ValueError):
    pass


@dataclass
class Package:
    kind: str  # 'crate' or 'npm'
    name: str
    version: str
    licence: str | None
    folder: Path
    licence_file: str | None = None
    texts: list[tuple[str, str]] = field(default_factory=list)

    @property
    def key(self) -> str:
        return f'{self.name} {self.version}'

    def source(self) -> str:
        if self.kind == 'crate':
            return f'https://crates.io/crates/{self.name}/{self.version}'
        return f'https://www.npmjs.com/package/{self.name}/v/{self.version}'


def _read(path: Path) -> str:
    text = path.read_text(encoding='utf-8', errors='replace')
    return '\n'.join(line.rstrip() for line in text.replace('\r\n', '\n').replace('\r', '\n').split('\n')).strip('\n')


def is_licence_file(name: str) -> bool:
    return LICENCE_FILE.fullmatch(name) is not None and Path(name).suffix.lower() not in CODE_SUFFIXES


def licence_files(folder: Path, licence_file: str | None = None) -> list[tuple[str, Path]]:
    """(label, path) of each licence file in the package, at any depth: the top level first,
    then by path. The label is the path within the package."""
    found: dict[str, Path] = {}
    for directory, subdirectories, names in os.walk(folder):
        subdirectories[:] = sorted(name for name in subdirectories if name not in SKIPPED_FOLDERS)
        for name in names:
            path = Path(directory) / name
            if is_licence_file(name) and path.is_file():
                found[path.relative_to(folder).as_posix()] = path
    if licence_file:
        path = (folder / licence_file).resolve()
        if not path.is_file():
            raise NoticeError(f'{folder.name}: license-file {licence_file} is missing')
        # Kept by its own path, even beside another file of the same name.
        if path not in found.values():
            found[licence_file.replace(chr(92), '/')] = path
    order = sorted(found, key=lambda label: (label.count('/'), label.lower()))
    return [(label, found[label]) for label in order]


def attach_texts(packages: list[Package], overrides: dict[str, dict], notices: Path) -> None:
    """Gives every package its licence texts, or raises for one that has none."""
    keys = {package.key for package in packages}
    stale = sorted(set(overrides) - keys)
    if stale:
        raise NoticeError('notices/packages.json names packages that do not ship: ' + ', '.join(stale))
    for package in packages:
        files = licence_files(package.folder, package.licence_file)
        package.texts = [(label, _read(path)) for label, path in files]
        entry = overrides.get(package.key, {})
        for name in entry.get('files', []):
            path = notices / name
            if not path.is_file():
                raise NoticeError(f'{package.key}: notices/{name} is missing')
            package.texts.append((f'notices/{name}', _read(path)))
        if not package.texts:
            raise NoticeError(
                f'{package.key} ({package.licence}) holds no licence file; add its text to notices/packages.json'
            )


def render(version: str, crates: list[Package], npm: list[Package]) -> str:
    """The notices file: every package with its licences, then each distinct text once."""
    texts: dict[str, int] = {}
    users: list[list[str]] = []
    for package in crates + npm:
        for _, text in package.texts:
            if text not in texts:
                texts[text] = len(texts)
                users.append([])
            if package.key not in users[texts[text]]:
                users[texts[text]].append(package.key)
    lines = [
        f'Third-party notices for Convertit {version}',
        '',
        'Convertit is free software under the MIT licence; see LICENSE.txt. It includes the',
        'third-party software listed below, each under the licence shown. Each package\'s licence',
        'texts follow the list, numbered; a text used by several packages appears once.',
        '',
        'Generated by scripts/third_party_notices.py from Cargo.lock and package-lock.json.',
        '',
    ]
    for title, packages in (('Rust crates compiled into convertit.exe', crates), ('npm packages in the window\'s code', npm)):
        lines += [f'{title} ({len(packages)})', '=' * len(f'{title} ({len(packages)})'), '']
        for package in packages:
            numbers = sorted({texts[text] + 1 for _, text in package.texts})
            line = f'{package.key}: {package.licence or "no licence declared"}; texts {", ".join(f"[{n}]" for n in numbers)}'
            if licence_inventory.choose(package.licence or '') in SOURCE_NEEDED:
                line += f'; source: {package.source()}'
            lines.append(line)
        lines.append('')
    lines += ['Licence texts', '=============', '']
    for text, number in texts.items():
        lines += [f'[{number + 1}] Used by: {", ".join(users[number])}', '-' * 72, text, '', '']
    return '\n'.join(lines).rstrip('\n') + '\n'


def gather(metadata: dict, lock: dict, root: Path = ROOT) -> tuple[list[Package], list[Package]]:
    """The shipped crates and npm packages, sorted by name and version."""
    crates = [
        Package(
            'crate',
            package['name'],
            package['version'],
            package['license'],
            Path(package['manifest_path']).parent,
            package.get('license_file'),
        )
        for package in licence_inventory._shipped(metadata)
    ]
    npm = []
    for path, entry in lock['packages'].items():
        if not path or entry.get('dev'):
            continue
        name = path.rsplit('node_modules/', 1)[-1]
        folder = root / path
        if not folder.is_dir():
            raise NoticeError(f'{name} is not installed; run npm ci first')
        npm.append(Package('npm', name, entry.get('version', '?'), entry.get('license'), folder))
    order = lambda package: (package.name, package.version)  # noqa: E731
    return sorted(crates, key=order), sorted(npm, key=order)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('--out', default=str(DEFAULT_OUT), help='file to write (default: %(default)s)')
    args = parser.parse_args(argv)
    try:
        metadata = json.loads(
            subprocess.run(
                ['cargo', 'metadata', '--format-version', '1', '--locked', '--filter-platform', licence_inventory.TARGET],
                cwd=ROOT / 'src-tauri', check=True, capture_output=True,
            ).stdout.decode('utf-8')
        )
        lock = json.loads((ROOT / 'package-lock.json').read_text(encoding='utf-8'))
        overrides = json.loads((NOTICES / 'packages.json').read_text(encoding='utf-8'))['packages']
        version = json.loads((ROOT / 'src-tauri' / 'tauri.conf.json').read_text(encoding='utf-8'))['version']
        crates, npm = gather(metadata, lock)
        attach_texts(crates + npm, overrides, NOTICES)
        text = render(version, crates, npm)
    except (NoticeError, OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        print(f'error: {error}', file=sys.stderr)
        return 1
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(text, encoding='utf-8', newline='\n')
    print(f'wrote {out}: {len(crates)} crates, {len(npm)} npm packages')
    return 0


if __name__ == '__main__':
    sys.exit(main())
