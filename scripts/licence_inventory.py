"""List the licences of the third-party code Convertit ships, and check each one is allowed.

What ships:
- Rust crates linked into convertit.exe: the normal (not dev or build) dependencies reachable
  from the convertit package for x86_64-pc-windows-msvc, read from `cargo metadata --locked`.
  Procedural macros are counted too, although they only run at build time.
- Native code inside those crates: C and C++ sources, assembly and prebuilt libraries carry
  their own notices, which a crate's declared licence does not cover. Each crate holding such
  files must be reviewed by hand and listed in NATIVE_REVIEWED.
- npm packages bundled into the frontend: every package-lock.json entry not marked dev.

Engines (FFmpeg, a PDF engine) are separate programs with their own obligations; they are not
read here. See docs/licensing.md.

Usage, from the repository root:
    python scripts/licence_inventory.py            # print the inventory as Markdown
    python scripts/licence_inventory.py --check    # also exit 1 if any licence is not allowed
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TARGET = 'x86_64-pc-windows-msvc'

# Permissive licences: shipping needs only their notices.
PERMISSIVE = {
    '0BSD', 'Apache-2.0', 'BSD-2-Clause', 'BSD-3-Clause', 'BSL-1.0', 'CC0-1.0', 'ISC', 'MIT',
    'MIT-0', 'Unicode-3.0', 'Unicode-DFS-2016', 'Unlicense', 'Zlib',
    # The Independent JPEG Group's licence. A release must also say that the software "is based
    # in part on the work of the Independent JPEG Group": see docs/licensing.md.
    'IJG',
}
# File-level copyleft: allowed, but a release must also say where each package's source is.
WEAK_COPYLEFT = {'MPL-2.0'}

NATIVE_SUFFIXES = {'.a', '.asm', '.c', '.cc', '.cpp', '.cxx', '.dll', '.lib', '.o', '.obj', '.s'}
# Crates whose package holds native code, reviewed by hand: what reaches convertit.exe, and the
# notices a release must ship for it. Keyed by name and version, so an update is reviewed again.
NATIVE_REVIEWED = {
    'brotli-decompressor 6.4.2': 'Not compiled: scripts/dict_corpus/harness.c is a test harness.',
    'walkdir 2.5.1': 'Not compiled: compare/nftw.c is a comparison program.',
    'libwebp-sys 0.9.6': (
        'Compiles the vendored libwebp C library (BSD-3-Clause, Google) into convertit.exe. '
        'Ship vendor/COPYING and vendor/PATENTS from the crate.'
    ),
    'webview2-com-sys 0.39.1': (
        "Links Microsoft's WebView2LoaderStatic.lib from the WebView2 SDK into convertit.exe. "
        "Ship the WebView2 SDK's licence, which the crate does not include."
    ),
}


class LicenceError(ValueError):
    pass


def _tokens(expression: str) -> list[str]:
    # Older crates write "MIT/Apache-2.0" or "Apache-2.0 / MIT" for "MIT OR Apache-2.0".
    expression = re.sub(r'\s*/\s*', ' OR ', expression.strip())
    token = r'\(|\)|[A-Za-z0-9.+-]+'
    # Anything else, such as "MIT*", is not a licence this check can vouch for.
    if not re.fullmatch(r'[\sA-Za-z0-9.+()-]*', expression):
        raise LicenceError(f'cannot read {expression!r}')
    return re.findall(token, expression)


def choose(expression: str | None) -> str | None:
    """The licence Convertit can ship a package under, or None if none is allowed.

    Prefers a permissive licence over MPL-2.0. Raises LicenceError on an expression it cannot
    read, including a missing one.
    """
    if not expression:
        raise LicenceError('no licence declared')
    tokens = _tokens(expression)
    at = 0

    def rank(choice: str | None) -> int:
        return 2 if choice in PERMISSIVE else 1 if choice is not None else 0

    def term() -> str | None:
        nonlocal at
        if at >= len(tokens):
            raise LicenceError(f'cannot read {expression!r}')
        token = tokens[at]
        at += 1
        if token == '(':
            found = either()
            if at >= len(tokens) or tokens[at] != ')':
                raise LicenceError(f'cannot read {expression!r}')
            at += 1
            return found
        if token in ('OR', 'AND', ')', 'WITH'):
            raise LicenceError(f'cannot read {expression!r}')
        # An exception, such as LLVM-exception, only adds permissions.
        if at < len(tokens) and tokens[at] == 'WITH':
            if at + 1 >= len(tokens) or tokens[at + 1] in ('(', ')', 'OR', 'AND', 'WITH'):
                raise LicenceError(f'cannot read {expression!r}')
            at += 2
        return token if token in PERMISSIVE or token in WEAK_COPYLEFT else None

    def both() -> str | None:
        nonlocal at
        found = term()
        parts = [found]
        while at < len(tokens) and tokens[at] == 'AND':
            at += 1
            parts.append(term())
        if any(part is None for part in parts):
            return None
        # All must be honoured: the most demanding of them decides.
        return min(parts, key=rank) if len(parts) == 1 else ' AND '.join(parts)

    def either() -> str | None:
        nonlocal at
        options = [both()]
        while at < len(tokens) and tokens[at] == 'OR':
            at += 1
            options.append(both())
        allowed = [option for option in options if option is not None]
        if not allowed:
            return None
        return max(allowed, key=lambda option: min(rank(part) for part in option.split(' AND ')))

    found = either()
    if at != len(tokens):
        raise LicenceError(f'cannot read {expression!r}')
    return found


def _shipped(metadata: dict) -> list[dict]:
    """The package entry of each crate convertit.exe links, itself left out."""
    packages = {package['id']: package for package in metadata['packages']}
    nodes = {node['id']: node for node in metadata['resolve']['nodes']}
    root = metadata['resolve']['root']
    seen: set[str] = set()
    stack = [root]
    while stack:
        current = stack.pop()
        if current in seen:
            continue
        seen.add(current)
        for dep in nodes[current]['deps']:
            if any(kind['kind'] is None for kind in dep['dep_kinds']):
                stack.append(dep['pkg'])
    seen.discard(root)
    return [packages[i] for i in seen]


def rust_packages(metadata: dict) -> list[tuple[str, str, str | None]]:
    """(name, version, licence) of each crate convertit.exe links, itself left out."""
    return sorted((package['name'], package['version'], package['license']) for package in _shipped(metadata))


def native_code(metadata: dict) -> dict[str, list[str]]:
    """For each shipped crate whose package holds native code, 'name version' and those files."""
    found = {}
    for package in _shipped(metadata):
        folder = Path(package['manifest_path']).parent
        files = []
        for directory, subdirectories, names in os.walk(folder):
            subdirectories.sort()
            files += [
                (Path(directory) / name).relative_to(folder).as_posix()
                for name in sorted(names)
                if Path(name).suffix.lower() in NATIVE_SUFFIXES
            ]
        if files:
            found[f"{package['name']} {package['version']}"] = files
    return dict(sorted(found.items()))


def npm_packages(lock: dict) -> list[tuple[str, str, str | None]]:
    """(name, version, licence) of each package the frontend bundles, the app itself left out."""
    found = []
    for path, entry in lock['packages'].items():
        # devOptional entries are kept: an optional dependency of a shipped package can be bundled.
        if not path or entry.get('dev'):
            continue
        name = path.rsplit('node_modules/', 1)[-1]
        found.append((name, entry.get('version', '?'), entry.get('license')))
    return sorted(found)


def inventory(rust: list, npm: list, native: dict[str, list[str]]) -> tuple[str, list[str]]:
    """The inventory as Markdown, and one problem line per package that cannot ship."""
    problems: list[str] = []
    lines = ['# Third-party licences', '']
    for title, packages in (('Rust crates in convertit.exe', rust), ('npm packages in the frontend', npm)):
        groups: dict[str, list[str]] = defaultdict(list)
        for name, version, declared in packages:
            try:
                chosen = choose(declared)
            except LicenceError as error:
                problems.append(f'{name} {version}: {error}')
                continue
            if chosen is None:
                problems.append(f'{name} {version}: {declared} is not an allowed licence')
                continue
            groups[chosen].append(f'{name} {version}')
        lines += [f'## {title} ({len(packages)})', '', '| Licence | Count | Packages |', '|---|---|---|']
        for chosen in sorted(groups, key=lambda key: (-len(groups[key]), key)):
            lines.append(f'| {chosen} | {len(groups[chosen])} | {", ".join(groups[chosen])} |')
        lines.append('')
    lines += ['## Native code in Rust crates', '', '| Crate | Files | Review |', '|---|---|---|']
    for crate, files in native.items():
        review = NATIVE_REVIEWED.get(crate)
        if review is None:
            problems.append(f'{crate}: holds native code not yet reviewed, such as {files[0]}')
            review = 'Not reviewed.'
        lines.append(f'| {crate} | {len(files)} | {review} |')
    lines.append('')
    return '\n'.join(lines), problems


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('--check', action='store_true', help='exit 1 if any licence is not allowed')
    args = parser.parse_args(argv)
    metadata = json.loads(
        subprocess.run(
            ['cargo', 'metadata', '--format-version', '1', '--locked', '--filter-platform', TARGET],
            cwd=ROOT / 'src-tauri', check=True, capture_output=True,
        ).stdout.decode('utf-8')
    )
    lock = json.loads((ROOT / 'package-lock.json').read_text(encoding='utf-8'))
    text, problems = inventory(rust_packages(metadata), npm_packages(lock), native_code(metadata))
    sys.stdout.reconfigure(encoding='utf-8')
    print(text)
    for problem in problems:
        print(f'error: {problem}', file=sys.stderr)
    return 1 if args.check and problems else 0


if __name__ == '__main__':
    sys.exit(main())
