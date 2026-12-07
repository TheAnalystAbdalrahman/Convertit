"""Tests for third_party_notices. Run from the repository root:
    python -m unittest discover -s scripts -p "test_third_party_notices.py"
"""

import json
import tempfile
import unittest
from pathlib import Path

from third_party_notices import NoticeError, Package, attach_texts, gather, licence_files, load_engines, render

MIT = 'MIT License\n\nCopyright (c) Someone\n\nPermission is hereby granted...'
APACHE = 'Apache License\nVersion 2.0, January 2004'


class Fixture(unittest.TestCase):
    def setUp(self):
        self.folder = tempfile.TemporaryDirectory()
        self.addCleanup(self.folder.cleanup)
        self.root = Path(self.folder.name)
        self.notices = self.root / 'notices'
        self.notices.mkdir()

    def package(self, name, version='1.0.0', licence='MIT', files=None, kind='crate'):
        folder = self.root / f'{name}-{version}'
        folder.mkdir()
        for file, text in (files or {}).items():
            (folder / file).parent.mkdir(parents=True, exist_ok=True)
            (folder / file).write_text(text, encoding='utf-8', newline='')
        return Package(kind, name, version, licence, folder)


class LicenceFileTests(Fixture):
    def test_finds_licence_files_at_any_depth_by_name(self):
        package = self.package('a', files={
            'LICENSE-MIT': MIT, 'LICENSE.BSD-3-Clause': 'bsd', 'license-apache-2.0': APACHE, 'COPYING': 'c',
            'NOTICE.md': 'n', 'license.txt': 'l', 'README.md': 'r', 'licenses.rs': 'code', 'src/license.rs': 'code',
            'src/unicode_tables/LICENSE-UNICODE': 'unicode', 'vendor/PATENTS': 'p',
            'node_modules/dep/LICENSE': 'another package', '.git/COPYING': 'not shipped',
        })
        labels = [label for label, _ in licence_files(package.folder)]
        self.assertEqual(labels, [
            'COPYING', 'license-apache-2.0', 'LICENSE-MIT', 'LICENSE.BSD-3-Clause', 'license.txt', 'NOTICE.md',
            'vendor/PATENTS', 'src/unicode_tables/LICENSE-UNICODE',
        ])

    def test_includes_cargo_license_file_and_refuses_a_missing_one(self):
        package = self.package('a', files={'LICENSE': 'top', 'docs/TERMS': 'terms'})
        self.assertEqual([label for label, _ in licence_files(package.folder, 'docs/TERMS')], ['LICENSE', 'docs/TERMS'])
        with self.assertRaisesRegex(NoticeError, 'license-file gone is missing'):
            licence_files(package.folder, 'gone')

    def test_cargo_license_file_is_kept_beside_one_of_the_same_name(self):
        package = self.package('a', files={'LICENSE': 'top', 'docs/LICENSE': 'declared'})
        package.licence_file = 'docs/LICENSE'
        attach_texts([package], {}, self.notices)
        self.assertEqual(package.texts, [('LICENSE', 'top'), ('docs/LICENSE', 'declared')])
        outside = self.package('b', files={'LICENSE': 'top'})
        (self.root / 'TERMS').write_text('declared', encoding='utf-8')
        self.assertEqual([label for label, _ in licence_files(outside.folder, '../TERMS')], ['LICENSE', '../TERMS'])


class AttachTests(Fixture):
    def test_texts_come_from_the_package_then_from_notices(self):
        (self.notices / 'MIT-a.txt').write_text(MIT, encoding='utf-8')
        own = self.package('own', files={'LICENSE': 'own text\r\n'})
        bare = self.package('bare', files={'vendor/COPYING': 'vendored'})
        attach_texts([own, bare], {'bare 1.0.0': {'files': ['MIT-a.txt']}}, self.notices)
        self.assertEqual(own.texts, [('LICENSE', 'own text')])
        self.assertEqual(bare.texts, [('vendor/COPYING', 'vendored'), ('notices/MIT-a.txt', MIT)])

    def test_a_package_without_any_licence_text_stops_the_run(self):
        with self.assertRaisesRegex(NoticeError, r'bare 1.0.0 \(MIT\) holds no licence file'):
            attach_texts([self.package('bare')], {}, self.notices)

    def test_entries_must_match_shipped_packages_and_files(self):
        with self.assertRaisesRegex(NoticeError, 'do not ship: gone 2.0.0'):
            attach_texts([self.package('a', files={'LICENSE': MIT})], {'gone 2.0.0': {'files': []}}, self.notices)
        with self.assertRaisesRegex(NoticeError, 'notices/none.txt is missing'):
            attach_texts([self.package('b')], {'b 1.0.0': {'files': ['none.txt']}}, self.notices)


class RenderTests(Fixture):
    def test_each_text_once_with_its_users_and_mpl_source(self):
        a = self.package('a', files={'LICENSE-MIT': MIT, 'LICENSE-APACHE': APACHE}, licence='MIT OR Apache-2.0')
        b = self.package('b', files={'LICENSE': APACHE}, licence='Apache-2.0')
        mpl = self.package('m', licence='MPL-2.0', files={'LICENSE': 'MPL text'})
        ui = self.package('react', version='19.0.0', files={'LICENSE': MIT}, kind='npm')
        attach_texts([a, b, mpl, ui], {}, self.notices)
        text = render('0.1.0', [a, b, mpl], [ui])
        self.assertTrue(text.startswith('Third-party notices for Convertit 0.1.0\n'))
        self.assertIn('a 1.0.0: MIT OR Apache-2.0; texts [1], [2]\n', text)
        self.assertIn('b 1.0.0: Apache-2.0; texts [1]\n', text)
        self.assertIn('m 1.0.0: MPL-2.0; texts [3]; source: https://crates.io/crates/m/1.0.0\n', text)
        self.assertIn('react 19.0.0: MIT; texts [2]\n', text)
        self.assertEqual(text.count(APACHE), 1)
        self.assertEqual(text.count(MIT), 1)
        self.assertIn('[1] Used by: a 1.0.0, b 1.0.0\n', text)
        self.assertIn('[2] Used by: a 1.0.0, react 19.0.0\n', text)
        self.assertTrue(text.endswith('MPL text\n'))


class EngineTests(Fixture):
    def setUp(self):
        super().setUp()
        (self.notices / 'tool-LICENSE.txt').write_text(APACHE, encoding='utf-8')
        (self.notices / 'lib-LICENSE.txt').write_text('lib terms', encoding='utf-8')
        self.lock = {
            'version': '2.0.0',
            'source': {'release': 'https://github.com/o/tool/releases/tag/v2.0.0', 'asset': 'tool.zip'},
            'archive': {'sha256': 'a' * 64},
            'files': [{'name': 'tool.exe', 'sha256': 'b' * 64}, {'name': 'tool.dll', 'sha256': 'c' * 64}],
        }
        self.config = {'engines': [{
            'name': 'tool', 'lock': 'tool-lock.json', 'folder': 'tool-engine', 'version': '2.0.0',
            'archive_sha256': 'a' * 64,
            'components': [
                {'name': 'tool 2.0.0', 'licence': 'Apache-2.0', 'binaries': ['tool.exe', 'tool.dll'],
                 'files': ['tool-LICENSE.txt']},
                {'name': 'lib 1.1', 'licence': 'Lib', 'binaries': ['tool.dll'], 'files': ['lib-LICENSE.txt'],
                 'statement': 'Based in part on lib.'},
            ],
        }]}

    def load(self):
        (self.root / 'tool-lock.json').write_text(json.dumps(self.lock), encoding='utf-8')
        return load_engines(self.config, self.notices, self.root)

    def test_engine_parts_files_and_statements_are_written(self):
        crate = self.package('a', licence='Apache-2.0', files={'LICENSE': APACHE})
        attach_texts([crate], {}, self.notices)
        text = render('0.1.0', [crate], [], self.load())
        self.assertIn('Engines installed beside convertit.exe (1)\n', text)
        self.assertIn('tool 2.0.0, in the tool-engine folder\n', text)
        self.assertIn(f'  From https://github.com/o/tool/releases/tag/v2.0.0, tool.zip, SHA-256 {"a" * 64}\n', text)
        self.assertIn(f'  tool.dll: SHA-256 {"c" * 64}\n', text)
        self.assertIn('  tool 2.0.0 (tool.exe, tool.dll): Apache-2.0; texts [1]\n', text)
        self.assertIn('  lib 1.1 (tool.dll): Lib; texts [2]\n    Based in part on lib.\n', text)
        self.assertIn('[1] Used by: a 1.0.0, tool 2.0.0\n', text)
        self.assertEqual(text.count(APACHE), 1)

    def test_a_lock_out_of_step_with_the_entry_stops_the_run(self):
        self.lock['archive']['sha256'] = 'd' * 64
        with self.assertRaisesRegex(NoticeError, 'tool: tool-lock.json pins 2.0.0 .* check its notices again'):
            self.load()

    def test_every_engine_file_needs_a_part_and_every_part_a_text(self):
        self.lock['files'].append({'name': 'new.dll', 'sha256': 'e' * 64})
        with self.assertRaisesRegex(NoticeError, 'no part in notices/engines.json covers new.dll'):
            self.load()
        self.lock['files'].pop()
        self.lock['files'].pop()
        with self.assertRaisesRegex(NoticeError, 'tool-lock.json has no tool.dll'):
            self.load()
        self.lock['files'].append({'name': 'tool.dll', 'sha256': 'c' * 64})
        self.config['engines'][0]['components'][1]['files'] = ['gone.txt']
        with self.assertRaisesRegex(NoticeError, 'lib 1.1: notices/gone.txt is missing'):
            self.load()
        (self.notices / 'blank.txt').write_text(' \n\n', encoding='utf-8')
        self.config['engines'][0]['components'][1]['files'] = ['blank.txt']
        with self.assertRaisesRegex(NoticeError, 'lib 1.1: notices/blank.txt is empty'):
            self.load()
        with self.assertRaisesRegex(NoticeError, 'b 1.0.0: notices/blank.txt is empty'):
            attach_texts([self.package('b', files={'LICENSE': MIT})], {'b 1.0.0': {'files': ['blank.txt']}}, self.notices)
        self.config['engines'][0]['components'][1]['files'] = []
        with self.assertRaisesRegex(NoticeError, 'lib 1.1 has no licence text'):
            self.load()


class GatherTests(Fixture):
    def test_shipped_crates_and_non_dev_npm_packages_sorted(self):
        def crate(name, version='1.0.0'):
            return {
                'id': f'{name} {version}', 'name': name, 'version': version, 'license': 'MIT',
                'manifest_path': str(self.root / name / 'Cargo.toml'),
            }
        metadata = {
            'packages': [crate('app'), crate('zeta'), crate('alpha'), crate('dev-only')],
            'resolve': {
                'root': 'app 1.0.0',
                'nodes': [
                    {'id': 'app 1.0.0', 'deps': [
                        {'pkg': 'zeta 1.0.0', 'dep_kinds': [{'kind': None}]},
                        {'pkg': 'alpha 1.0.0', 'dep_kinds': [{'kind': None}]},
                        {'pkg': 'dev-only 1.0.0', 'dep_kinds': [{'kind': 'dev'}]},
                    ]},
                    {'id': 'zeta 1.0.0', 'deps': []},
                    {'id': 'alpha 1.0.0', 'deps': []},
                    {'id': 'dev-only 1.0.0', 'deps': []},
                ],
            },
        }
        (self.root / 'node_modules' / 'react').mkdir(parents=True)
        lock = {'packages': {
            '': {}, 'node_modules/react': {'version': '19.0.0', 'license': 'MIT'},
            'node_modules/vite': {'version': '8.0.0', 'dev': True},
        }}
        crates, npm = gather(metadata, lock, self.root)
        self.assertEqual([p.key for p in crates], ['alpha 1.0.0', 'zeta 1.0.0'])
        self.assertEqual([(p.key, p.folder) for p in npm], [('react 19.0.0', self.root / 'node_modules' / 'react')])
        del lock['packages']['node_modules/react']
        lock['packages']['node_modules/left-pad'] = {'version': '1.0.0'}
        with self.assertRaisesRegex(NoticeError, 'left-pad is not installed'):
            gather(metadata, lock, self.root)


class RepositoryTests(unittest.TestCase):
    def test_every_notices_entry_names_existing_files(self):
        notices = Path(__file__).resolve().parent.parent / 'notices'
        entries = json.loads((notices / 'packages.json').read_text(encoding='utf-8'))['packages']
        for key, entry in entries.items():
            with self.subTest(key=key):
                self.assertTrue(entry.get('source'))
                for name in entry['files']:
                    self.assertTrue((notices / name).is_file(), name)

    def test_engines_match_their_locks_and_name_their_sources(self):
        root = Path(__file__).resolve().parent.parent
        config = json.loads((root / 'notices' / 'engines.json').read_text(encoding='utf-8'))
        self.assertTrue(load_engines(config, root / 'notices', root))
        for engine in config['engines']:
            for part in engine['components']:
                with self.subTest(part=part['name']):
                    self.assertTrue(part.get('source'))


if __name__ == '__main__':
    unittest.main()
