"""Tests for check_install. Run from the repository root:
    python -m unittest discover -s scripts -p "test_check_install.py"

The test that runs the engines needs the pinned ones: set CONVERTIT_PDF_ENGINE_DIR,
CONVERTIT_ENGINE_DIR and CONVERTIT_HEIF_ENGINE_DIR to their folders.
"""

import hashlib
import json
import os
import re
import shutil
import tempfile
import unittest
from pathlib import Path

from check_install import HEIF_LOCK, MEDIA_LOCK, PDF_LOCK, ROOT, check, sample_pdf

PDF_ENGINE = os.environ.get('CONVERTIT_PDF_ENGINE_DIR')
MEDIA_ENGINE = os.environ.get('CONVERTIT_ENGINE_DIR')
HEIF_ENGINE = os.environ.get('CONVERTIT_HEIF_ENGINE_DIR')


def fake_lock(folder: Path, files: dict) -> dict:
    folder.mkdir(parents=True)
    for name, data in files.items():
        (folder / name).write_bytes(data)
    return {'version': '1.0', 'files': [
        {'name': name, 'bytes': len(data), 'sha256': hashlib.sha256(data).hexdigest()}
        for name, data in files.items()
    ]}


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
        self.install.mkdir()
        self.notices = Path(folder.name) / 'NOTICES.txt'
        self.notices.write_text('notices\n', encoding='utf-8')
        for name in ('convertit.exe', 'uninstall.exe'):
            (self.install / name).write_bytes(b'MZ')
        shutil.copyfile(ROOT / 'LICENSE', self.install / 'LICENSE.txt')
        (self.install / 'THIRD-PARTY-NOTICES.txt').write_bytes(b'notices\r\n')
        self.pdf_lock = fake_lock(self.install / 'pdf-engine', {'qpdf.exe': b'exe', 'qpdf30.dll': b'dll'})
        self.media_lock = fake_lock(self.install / 'engine', {'ffmpeg.exe': b'ff', 'ffprobe.exe': b'fp'})
        self.heif_lock = fake_lock(self.install / 'heif-engine', {'convertit-heif.exe': b'hf'})

    def test_reports_missing_changed_and_extra_files_without_running_an_engine(self):
        (self.install / 'uninstall.exe').unlink()
        (self.install / 'LICENSE.txt').write_text('other', encoding='utf-8')
        (self.install / 'pdf-engine' / 'qpdf30.dll').write_bytes(b'DLL')
        (self.install / 'pdf-engine' / 'extra.dll').write_bytes(b'x')
        self.pdf_lock['files'].append({'name': 'gone.dll', 'bytes': 1, 'sha256': '0' * 64})
        (self.install / 'engine' / 'ffprobe.exe').unlink()
        (self.install / 'engine' / 'ffmpeg.exe').write_bytes(b'FF')
        (self.install / 'heif-engine' / 'convertit-heif.exe').write_bytes(b'HF')
        self.assertEqual(check(self.install, self.notices, self.pdf_lock, self.media_lock, self.heif_lock), [
            'uninstall.exe is missing',
            'LICENSE.txt differs from LICENSE',
            'pdf-engine/gone.dll is missing',
            'pdf-engine/extra.dll is not in the lock',
            'pdf-engine/qpdf30.dll does not match the lock',
            'engine/ffprobe.exe is missing',
            'engine/ffmpeg.exe does not match the lock',
            'heif-engine/convertit-heif.exe does not match the lock',
        ])

    def test_a_missing_engine_folder_is_reported_file_by_file(self):
        shutil.rmtree(self.install / 'engine')
        self.assertEqual(check(self.install, self.notices, self.pdf_lock, self.media_lock, self.heif_lock), [
            'engine/ffmpeg.exe is missing',
            'engine/ffprobe.exe is missing',
        ])

    def test_notices_are_compared_ignoring_line_endings_only(self):
        (self.install / 'THIRD-PARTY-NOTICES.txt').write_bytes(b'notices changed\r\n')
        problems = check(self.install, self.notices, self.pdf_lock, self.media_lock, self.heif_lock)
        self.assertEqual(problems, [f'THIRD-PARTY-NOTICES.txt differs from {self.notices}'])

    def test_a_portable_copy_has_its_marker_and_nothing_extra(self):
        (self.install / 'uninstall.exe').unlink()
        # A problem of its own, so that the check stops before running the fake engines.
        (self.install / 'LICENSE.txt').write_text('other', encoding='utf-8')
        found = lambda: check(self.install, self.notices, self.pdf_lock, self.media_lock, self.heif_lock, portable=True)
        self.assertEqual(found(), ['portable.txt is missing', 'LICENSE.txt differs from LICENSE'])
        (self.install / 'portable.txt').write_bytes(b'portable')
        self.assertEqual(found(), ['LICENSE.txt differs from LICENSE'])
        (self.install / 'data').mkdir()
        (self.install / 'uninstall.exe').write_bytes(b'MZ')
        self.assertEqual(found(), [
            'data is not part of the portable copy',
            'uninstall.exe is not part of the portable copy',
            'LICENSE.txt differs from LICENSE',
        ])

    @unittest.skipUnless(
        PDF_ENGINE and MEDIA_ENGINE and HEIF_ENGINE,
        'set CONVERTIT_PDF_ENGINE_DIR, CONVERTIT_ENGINE_DIR and CONVERTIT_HEIF_ENGINE_DIR to run the pinned engines',
    )
    def test_the_pinned_engines_run_from_the_installation(self):
        for folder, engine in (('pdf-engine', PDF_ENGINE), ('engine', MEDIA_ENGINE), ('heif-engine', HEIF_ENGINE)):
            shutil.rmtree(self.install / folder)
            shutil.copytree(engine, self.install / folder)
        pdf_lock = json.loads(PDF_LOCK.read_text(encoding='utf-8'))
        media_lock = json.loads(MEDIA_LOCK.read_text(encoding='utf-8'))
        heif_lock = json.loads(HEIF_LOCK.read_text(encoding='utf-8'))
        self.assertEqual(check(self.install, self.notices, pdf_lock, media_lock, heif_lock), [])


if __name__ == '__main__':
    unittest.main()
