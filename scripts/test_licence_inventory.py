"""Tests for licence_inventory. Run from the repository root:
    python -m unittest discover -s scripts -p "test_licence_inventory.py"
"""

import tempfile
import unittest
from pathlib import Path

from licence_inventory import LicenceError, choose, inventory, native_code, npm_packages, rust_packages


class ChooseTests(unittest.TestCase):
    def test_single_licences(self):
        self.assertEqual(choose('MIT'), 'MIT')
        self.assertEqual(choose('MPL-2.0'), 'MPL-2.0')
        self.assertIsNone(choose('GPL-3.0-only'))

    def test_or_prefers_a_permissive_option(self):
        self.assertEqual(choose('MIT OR Apache-2.0'), 'MIT')
        self.assertEqual(choose('MPL-2.0 OR MIT'), 'MIT')
        self.assertEqual(choose('GPL-2.0-only OR MPL-2.0'), 'MPL-2.0')
        self.assertIsNone(choose('GPL-2.0-only OR AGPL-3.0-only'))

    def test_old_slash_spelling_means_or(self):
        self.assertEqual(choose('MIT/Apache-2.0'), 'MIT')
        self.assertEqual(choose('Apache-2.0 / MIT'), 'Apache-2.0')

    def test_and_needs_every_part(self):
        self.assertEqual(choose('MIT AND Unicode-3.0'), 'MIT AND Unicode-3.0')
        self.assertIsNone(choose('MIT AND GPL-3.0-only'))

    def test_parentheses(self):
        self.assertEqual(choose('(MIT OR Apache-2.0) AND Unicode-3.0'), 'MIT AND Unicode-3.0')
        self.assertEqual(choose('GPL-3.0-only OR (MIT AND BSD-3-Clause)'), 'MIT AND BSD-3-Clause')

    def test_an_exception_keeps_the_licence(self):
        self.assertEqual(choose('Apache-2.0 WITH LLVM-exception OR MIT'), 'Apache-2.0')
        self.assertIsNone(choose('GPL-2.0-only WITH Classpath-exception-2.0'))

    def test_ijg_code_beside_a_permissive_choice_is_allowed(self):
        self.assertEqual(choose('(MIT OR Apache-2.0) AND IJG'), 'MIT AND IJG')

    def test_a_permissive_and_beats_mpl(self):
        self.assertEqual(choose('MPL-2.0 OR (MIT AND Zlib)'), 'MIT AND Zlib')

    def test_unreadable_expressions_fail(self):
        for expression in (None, '', 'MIT OR', '(MIT', 'MIT)', 'AND MIT', 'MIT WITH', 'MIT Apache-2.0',
                           'MIT*', 'MIT, Apache-2.0', 'MIT; see LICENSE'):
            with self.subTest(expression=expression), self.assertRaises(LicenceError):
                choose(expression)


def _package(name, licence):
    return {'id': name, 'name': name, 'version': '1.0.0', 'license': licence}


def _dep(name, *kinds):
    return {'pkg': name, 'dep_kinds': [{'kind': kind} for kind in kinds]}


class RustPackagesTests(unittest.TestCase):
    def test_follows_normal_dependencies_only(self):
        metadata = {
            'packages': [_package(n, 'MIT') for n in ('app', 'lib', 'deep', 'dev', 'build', 'both')],
            'resolve': {
                'root': 'app',
                'nodes': [
                    {'id': 'app', 'deps': [_dep('lib', None), _dep('dev', 'dev'), _dep('build', 'build'),
                                           _dep('both', 'dev', None)]},
                    {'id': 'lib', 'deps': [_dep('deep', None)]},
                    {'id': 'deep', 'deps': [_dep('lib', None)]},
                    {'id': 'dev', 'deps': []},
                    {'id': 'build', 'deps': []},
                    {'id': 'both', 'deps': []},
                ],
            },
        }
        self.assertEqual([name for name, _, _ in rust_packages(metadata)], ['both', 'deep', 'lib'])


class NpmPackagesTests(unittest.TestCase):
    def test_skips_the_app_and_dev_packages_only(self):
        lock = {'packages': {
            '': {'name': 'convertit', 'license': 'MIT'},
            'node_modules/react': {'version': '19.0.0', 'license': 'MIT'},
            'node_modules/@scope/tool': {'version': '1.0.0', 'license': 'MIT', 'dev': True},
            'node_modules/a/node_modules/b': {'version': '2.0.0', 'license': 'ISC'},
            'node_modules/optional': {'version': '3.0.0', 'license': 'MIT', 'devOptional': True},
        }}
        self.assertEqual(
            npm_packages(lock),
            [('b', '2.0.0', 'ISC'), ('optional', '3.0.0', 'MIT'), ('react', '19.0.0', 'MIT')],
        )


class NativeCodeTests(unittest.TestCase):
    def test_finds_native_files_in_shipped_crates_only(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name, files in (('app', ['build.c']), ('sys', ['src/lib.rs', 'vendor/a.C', 'x64/l.lib']),
                                ('plain', ['src/lib.rs', 'wrap.h']), ('dev', ['t.c'])):
                for file in ['Cargo.toml', *files]:
                    (root / name / file).parent.mkdir(parents=True, exist_ok=True)
                    (root / name / file).write_text('', encoding='utf-8')
            packages = [{**_package(n, 'MIT'), 'manifest_path': str(root / n / 'Cargo.toml')}
                        for n in ('app', 'sys', 'plain', 'dev')]
            metadata = {'packages': packages, 'resolve': {'root': 'app', 'nodes': [
                {'id': 'app', 'deps': [_dep('sys', None), _dep('plain', None), _dep('dev', 'dev')]},
                {'id': 'sys', 'deps': []}, {'id': 'plain', 'deps': []}, {'id': 'dev', 'deps': []},
            ]}}
            self.assertEqual(native_code(metadata), {'sys 1.0.0': ['vendor/a.C', 'x64/l.lib']})



class InventoryTests(unittest.TestCase):
    def test_groups_and_reports_problems(self):
        rust = [('a', '1', 'MIT'), ('b', '1', 'MIT OR Apache-2.0'), ('c', '1', 'MPL-2.0'), ('d', '1', 'GPL-3.0')]
        npm = [('e', '1', None)]
        native = {'libwebp-sys 0.9.6': ['vendor/src/a.c'], 'new-sys 1.0.0': ['src/b.c']}
        text, problems = inventory(rust, npm, native)
        self.assertIn('| MIT | 2 | a 1, b 1 |', text)
        self.assertIn('| MPL-2.0 | 1 | c 1 |', text)
        self.assertIn('## Rust crates in convertit.exe (4)', text)
        self.assertIn('| new-sys 1.0.0 | 1 | Not reviewed. |', text)
        self.assertEqual(problems, [
            'd 1: GPL-3.0 is not an allowed licence', 'e 1: no licence declared',
            'new-sys 1.0.0: holds native code not yet reviewed, such as src/b.c',
        ])


if __name__ == '__main__':
    unittest.main()
