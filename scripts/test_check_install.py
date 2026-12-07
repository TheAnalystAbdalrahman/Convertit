"""Tests for check_install. Run from the repository root:
    python -m unittest discover -s scripts -p "test_check_install.py"

The test that runs qpdf needs the pinned engine: set CONVERTIT_PDF_ENGINE_DIR to its folder.
"""

import hashlib
import json
import os
import re
import shutil
import tempfile
import unittest
from pathlib import Path

from check_install import PDF_LOCK, ROOT, check, sample_pdf

ENGINE = os.environ.get('CONVERTIT_PDF_ENGINE_DIR')


class SamplePdfTests(unittest.TestCase):
    def test_xref_offsets_point_at_their_objects(self):
        data = sample_pdf(3)
        xref = int(re.search(rb'startxref\n(\d+)\n', data).group(1))
        self.assertTrue(data[xref:].startswith(b'xref\n0 6\n'))
        offsets = [int(offset) for offset in re.findall(rb'(\d{10}) 00000 n', data)]
        self.assertEqual(len(offsets), 5)
        for number, offset in enumerate(offsets, start=1):
            self.assertTrue(data[offset:].startswith(f'{number} 0 obj\n'.encode()))
        self.assertIn(b'/Count 3', data)


class CheckTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.install = Path(folder.name) / 'install'
        (self.install / 'pdf-engine').mkdir(parents=True)
        self.notices = Path(folder.name) / 'NOTICES.txt'
        self.notices.write_text('notices\n', encoding='utf-8')
        for name in ('convertit.exe', 'uninstall.exe'):
            (self.install / name).write_bytes(b'MZ')
        shutil.copyfile(ROOT / 'LICENSE', self.install / 'LICENSE.txt')
        (self.install / 'THIRD-PARTY-NOTICES.txt').write_bytes(b'notices\r\n')
        self.files = {'qpdf.exe': b'exe', 'qpdf30.dll': b'dll'}
        for name, data in self.files.items():
            (self.install / 'pdf-engine' / name).write_bytes(data)
        self.lock = {'version': '1.0', 'files': [
            {'name': name, 'bytes': len(data), 'sha256': hashlib.sha256(data).hexdigest()}
            for name, data in self.files.items()
        ]}

    def test_reports_missing_changed_and_extra_files_without_running_qpdf(self):
        (self.install / 'uninstall.exe').unlink()
        (self.install / 'LICENSE.txt').write_text('other', encoding='utf-8')
        (self.install / 'pdf-engine' / 'qpdf30.dll').write_bytes(b'DLL')
        (self.install / 'pdf-engine' / 'extra.dll').write_bytes(b'x')
        self.lock['files'].append({'name': 'gone.dll', 'bytes': 1, 'sha256': '0' * 64})
        self.assertEqual(check(self.install, self.notices, self.lock), [
            'uninstall.exe is missing',
            'LICENSE.txt differs from LICENSE',
            'pdf-engine/gone.dll is missing',
            'pdf-engine/extra.dll is not in the lock',
            'pdf-engine/qpdf30.dll does not match the lock',
        ])

    def test_notices_are_compared_ignoring_line_endings_only(self):
        (self.install / 'THIRD-PARTY-NOTICES.txt').write_bytes(b'notices changed\r\n')
        problems = check(self.install, self.notices, self.lock)
        self.assertEqual(problems, [f'THIRD-PARTY-NOTICES.txt differs from {self.notices}'])

    @unittest.skipUnless(ENGINE, 'set CONVERTIT_PDF_ENGINE_DIR to run the pinned qpdf')
    def test_the_pinned_qpdf_runs_from_the_installation(self):
        lock = json.loads(PDF_LOCK.read_text(encoding='utf-8'))
        shutil.rmtree(self.install / 'pdf-engine')
        shutil.copytree(ENGINE, self.install / 'pdf-engine')
        self.assertEqual(check(self.install, self.notices, lock), [])


if __name__ == '__main__':
    unittest.main()
