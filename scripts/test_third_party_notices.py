"""Tests for third_party_notices. Run from the repository root:
    python -m unittest discover -s scripts -p "test_third_party_notices.py"
"""

import json
import tempfile
import unittest
from pathlib import Path

from third_party_notices import NoticeError, Package, attach_texts, gather, licence_files, render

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
    def test_finds_licence_files_by_name_only_at_the_top(self):
        package = self.package('a', files={
            'LICENSE-MIT': MIT, 'LICENSE-APACHE': APACHE, 'COPYING': 'c', 'NOTICE.md': 'n',
            'license.txt': 'l', 'licenses.rs': 'not a licence', 'README.md': 'r', 'src/LICENSE': 'nested',
        })
        names = [path.name for path in licence_files(package.folder)]
        self.assertEqual(names, ['COPYING', 'LICENSE-APACHE', 'LICENSE-MIT', 'license.txt', 'NOTICE.md'])

    def test_includes_cargo_license_file_and_refuses_a_missing_one(self):
        package = self.package('a', files={'docs/TERMS': 'terms'})
        self.assertEqual([p.name for p in licence_files(package.folder, 'docs/TERMS')], ['TERMS'])
        with self.assertRaisesRegex(NoticeError, 'license-file gone is missing'):
            licence_files(package.folder, 'gone')


class AttachTests(Fixture):
    def test_texts_come_from_the_package_then_from_notices(self):
        (self.notices / 'MIT-a.txt').write_text(MIT, encoding='utf-8')
        own = self.package('own', files={'LICENSE': 'own text\r\n'})
        bare = self.package('bare', files={'vendor/COPYING': 'vendored'})
        overrides = {'bare 1.0.0': {'files': ['MIT-a.txt'], 'extra': ['vendor/COPYING']}}
        attach_texts([own, bare], overrides, self.notices)
        self.assertEqual(own.texts, [('LICENSE', 'own text')])
        self.assertEqual(bare.texts, [('notices/MIT-a.txt', MIT), ('vendor/COPYING', 'vendored')])

    def test_a_package_without_any_licence_text_stops_the_run(self):
        with self.assertRaisesRegex(NoticeError, r'bare 1.0.0 \(MIT\) holds no licence file'):
            attach_texts([self.package('bare')], {}, self.notices)

    def test_entries_must_match_shipped_packages_and_files(self):
        with self.assertRaisesRegex(NoticeError, 'do not ship: gone 2.0.0'):
            attach_texts([self.package('a', files={'LICENSE': MIT})], {'gone 2.0.0': {'files': []}}, self.notices)
        with self.assertRaisesRegex(NoticeError, 'notices/none.txt is missing'):
            attach_texts([self.package('b')], {'b 1.0.0': {'files': ['none.txt']}}, self.notices)
        with self.assertRaisesRegex(NoticeError, 'vendor/X is missing from the package'):
            attach_texts([self.package('c', files={'LICENSE': MIT})], {'c 1.0.0': {'extra': ['vendor/X']}}, self.notices)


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


if __name__ == '__main__':
    unittest.main()
