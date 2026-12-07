#!/usr/bin/env python3
"""Write the third-party notices file the Convertit installer ships (docs/licensing.md section 5).

It covers what licence_inventory.py counts as shipped: the Rust crates linked into
convertit.exe and the npm packages bundled into the frontend. For each, it copies every
licence file anywhere in the package's own folder (LICENSE*, COPYING*, NOTICE*, COPYRIGHT*,
PATENTS* and UNLICENSE*, but not code such as license.rs, and Cargo's license-file), so
notices for code a crate vendors, such as Unicode tables or a C library, are kept too.
Packages that hold none take theirs from notices/packages.json, keyed by name and version. A package with no licence text at all, or an entry in
notices/packages.json for a package that no longer ships, stops the run.

It also covers the engines the installer puts beside convertit.exe, from notices/engines.json:
each engine's version, download and file checksums from its lock file, and the notices of
the engine and every library built into it. An engine whose lock no longer matches that
entry, or a file in the lock that no part of the entry covers, stops the run.

Identical texts are written once, with the packages that use them. Packages under a licence
that requires their source to be available (MPL-2.0) say where it is.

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
ENGINES = NOTICES / 'engines.json'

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


@dataclass
class Component:
    """One part of an engine: the engine itself, or a library built into it."""

    name: str
    licence: str
    binaries: list[str]
    statement: str | None = None
    texts: list[tuple[str, str]] = field(default_factory=list)

    @property
    def key(self) -> str:
        return self.name


@dataclass
class Engine:
    name: str
    version: str
    folder: str
    release: str
    asset: str
    archive_sha256: str
    files: list[tuple[str, str]]  # (file name, SHA-256)
    components: list[Component]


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
        package.texts += notice_texts(package.key, entry.get('files', []), notices)
        if not package.texts:
            raise NoticeError(
                f'{package.key} ({package.licence}) holds no licence file; add its text to notices/packages.json'
            )


def notice_texts(owner: str, names: list[str], notices: Path) -> list[tuple[str, str]]:
    texts = []
    for name in names:
        path = notices / name
        if not path.is_file():
            raise NoticeError(f'{owner}: notices/{name} is missing')
        text = _read(path)
        if not text.strip():
            raise NoticeError(f'{owner}: notices/{name} is empty')
        texts.append((f'notices/{name}', text))
    return texts


def load_engines(config: dict, notices: Path, root: Path = ROOT) -> list[Engine]:
    """The engines in notices/engines.json, checked against their lock files."""
    engines = []
    for entry in config['engines']:
        lock = json.loads((root / entry['lock']).read_text(encoding='utf-8'))
        if (lock['version'], lock['archive']['sha256']) != (entry['version'], entry['archive_sha256']):
            raise NoticeError(
                f"{entry['name']}: {entry['lock']} pins {lock['version']} ({lock['archive']['sha256']}), but "
                f"notices/engines.json describes {entry['version']} ({entry['archive_sha256']}); "
                'check its notices again and update the entry'
            )
        components = []
        for part in entry['components']:
            component = Component(part['name'], part['licence'], part['binaries'], part.get('statement'))
            component.texts = notice_texts(part['name'], part['files'], notices)
            if not component.texts:
                raise NoticeError(f"{part['name']} has no licence text in notices/engines.json")
            components.append(component)
        shipped = {file['name'] for file in lock['files']}
        covered = {name for component in components for name in component.binaries}
        if shipped - covered:
            raise NoticeError(f"{entry['name']}: no part in notices/engines.json covers " + ', '.join(sorted(shipped - covered)))
        if covered - shipped:
            raise NoticeError(f"{entry['name']}: {entry['lock']} has no " + ', '.join(sorted(covered - shipped)))
        engines.append(Engine(
            entry['name'], lock['version'], entry['folder'], lock['source']['release'], lock['source']['asset'],
            lock['archive']['sha256'], [(file['name'], file['sha256']) for file in lock['files']], components,
        ))
    return engines


def render(version: str, crates: list[Package], npm: list[Package], engines: list[Engine] = ()) -> str:
    """The notices file: every package and engine with its licences, then each distinct text once."""
    texts: dict[str, int] = {}
    users: list[list[str]] = []
    components = [component for engine in engines for component in engine.components]
    for package in crates + npm + components:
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
    if engines:
        title = f'Engines installed beside convertit.exe ({len(engines)})'
        lines += [title, '=' * len(title), '']
    for engine in engines:
        lines += [
            f'{engine.name} {engine.version}, in the {engine.folder} folder',
            f'  From {engine.release}, {engine.asset}, SHA-256 {engine.archive_sha256}',
        ]
        lines += [f'  {name}: SHA-256 {digest}' for name, digest in engine.files]
        for component in engine.components:
            numbers = sorted({texts[text] + 1 for _, text in component.texts})
            lines.append(
                f'  {component.name} ({", ".join(component.binaries)}): {component.licence}; '
                f'texts {", ".join(f"[{n}]" for n in numbers)}'
            )
            if component.statement:
                lines.append(f'    {component.statement}')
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
        engines = load_engines(json.loads(ENGINES.read_text(encoding='utf-8')), NOTICES)
        text = render(version, crates, npm, engines)
    except (NoticeError, OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        print(f'error: {error}', file=sys.stderr)
        return 1
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(text, encoding='utf-8', newline='\n')
    print(f'wrote {out}: {len(crates)} crates, {len(npm)} npm packages, {len(engines)} engines')
    return 0


if __name__ == '__main__':
    sys.exit(main())
