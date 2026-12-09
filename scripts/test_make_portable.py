"""Tests for make_portable. Run from the repository root:
    python -m unittest discover -s scripts -p "test_make_portable.py"
"""

import json
import shutil
import tempfile
import unittest
import zipfile
from pathlib import Path

from make_portable import MARKER_TEXT, SRC_TAURI, make


class MakeTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        root = Path(folder.name)
        self.out = root / 'out'
        # A repository with the real installer configuration and small stand-in files.
        self.src = root / 'repo' / 'src-tauri'
        self.src.mkdir(parents=True)
        shutil.copyfile(SRC_TAURI / 'tauri.installer.conf.json', self.src / 'tauri.installer.conf.json')
        (self.src / 'tauri.conf.json').write_text(json.dumps({'version': '1.2.3'}), encoding='utf-8')
        self.files = {
            'target/release/convertit.exe': b'MZ app',
            'engines/engine/ffmpeg.exe': b'MZ ffmpeg',
            'engines/engine/ffprobe.exe': b'MZ ffprobe',
            'engines/pdf-engine/qpdf.exe': b'MZ qpdf',
            'engines/pdf-engine/qpdf30.dll': b'MZ dll',
            'engines/heif-engine/convertit-heif.exe': b'MZ heif',
            'generated/THIRD-PARTY-NOTICES.txt': b'notices',
            '../LICENSE': b'licence',
        }
        for name, data in self.files.items():
            path = self.src / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)

    def test_the_zip_is_laid_out_as_the_installer_lays_out_an_installation(self):
        path = make(self.out, self.src)
        self.assertEqual(path.name, 'Convertit-1.2.3-portable.zip')
        with zipfile.ZipFile(path) as archive:
            contents = {name: archive.read(name) for name in archive.namelist()}
        self.assertEqual(contents, {
            'Convertit/convertit.exe': b'MZ app',
            'Convertit/engine/ffmpeg.exe': b'MZ ffmpeg',
            'Convertit/engine/ffprobe.exe': b'MZ ffprobe',
            'Convertit/pdf-engine/qpdf.exe': b'MZ qpdf',
            'Convertit/pdf-engine/qpdf30.dll': b'MZ dll',
            'Convertit/heif-engine/convertit-heif.exe': b'MZ heif',
            'Convertit/LICENSE.txt': b'licence',
            'Convertit/THIRD-PARTY-NOTICES.txt': b'notices',
            'Convertit/portable.txt': MARKER_TEXT.encode('ascii'),
        })

    def test_a_missing_file_or_empty_engine_folder_stops_it(self):
        (self.src / 'generated' / 'THIRD-PARTY-NOTICES.txt').unlink()
        with self.assertRaisesRegex(FileNotFoundError, 'THIRD-PARTY-NOTICES.txt'):
            make(self.out, self.src)
        shutil.rmtree(self.src / 'engines' / 'engine')
        with self.assertRaisesRegex(FileNotFoundError, 'holds no files'):
            make(self.out, self.src)
        self.assertFalse(self.out.exists())


if __name__ == '__main__':
    unittest.main()
