"""Tests for smoke_portable's watch and registry search. Run from the repository root:
    python -m unittest discover -s scripts -p "test_smoke_portable.py"

It makes a key of its own under HKEY_CURRENT_USER\\Software and removes it again.
"""

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from smoke_portable import registry_mentions, watch


class WatchTests(unittest.TestCase):
    """A small Python program stands in for Convertit."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.marker = Path(folder.name) / 'data' / 'webview' / 'EBWebView'

    def start(self, code: str) -> subprocess.Popen:
        app = subprocess.Popen([sys.executable, '-I', '-c', code, str(self.marker)])
        self.addCleanup(app.wait)
        self.addCleanup(app.kill)
        return app

    def test_a_copy_that_opens_and_keeps_running_passes(self):
        app = self.start('import os, sys, time; os.makedirs(sys.argv[1]); time.sleep(60)')
        self.assertEqual(watch(app, self.marker, wait=30, settle=1), [])
        self.assertIsNone(app.poll(), 'it is left running')

    def test_ending_after_the_window_opened_is_found(self):
        app = self.start('import os, sys, time; os.makedirs(sys.argv[1]); time.sleep(0.5); sys.exit(3)')
        self.assertEqual(watch(app, self.marker, wait=30, settle=10),
                         ['convertit.exe ended by itself, with exit code 3'])

    def test_ending_before_the_window_opened_is_found(self):
        app = self.start('import sys; sys.exit(4)')
        self.assertEqual(watch(app, self.marker, wait=30, settle=1),
                         ['convertit.exe ended by itself, with exit code 4'])

    def test_no_webview_folder_in_time_is_found(self):
        app = self.start('import time; time.sleep(60)')
        problems = watch(app, self.marker, wait=1, settle=1)
        self.assertEqual(len(problems), 1)
        self.assertRegex(problems[0], r'WebView2 made no folder in .* within 1 s')


@unittest.skipUnless(sys.platform == 'win32', 'the registry is Windows only')
class RegistryTests(unittest.TestCase):
    def test_keys_names_and_text_values_that_name_convertit_are_found(self):
        import winreg

        base = f'Software\\convertit-smoke-test-{os.getpid()}'
        self.addCleanup(winreg.DeleteKey, winreg.HKEY_CURRENT_USER, base)
        with winreg.CreateKey(winreg.HKEY_CURRENT_USER, base) as key:
            winreg.SetValueEx(key, 'Folder', 0, winreg.REG_SZ, r'E:\Tools\Convertit\data')
            winreg.SetValueEx(key, 'ConvertitCount', 0, winreg.REG_DWORD, 1)
            winreg.SetValueEx(key, 'Other', 0, winreg.REG_SZ, 'nothing to see')
        found = {entry for entry in registry_mentions() if entry.startswith(base)}
        self.assertEqual(found, {
            base,
            f'{base}\\Folder = E:\\Tools\\Convertit\\data',
            f'{base}\\ConvertitCount = 1',
        })


if __name__ == '__main__':
    unittest.main()
