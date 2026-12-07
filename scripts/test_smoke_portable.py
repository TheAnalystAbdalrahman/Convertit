"""Tests for smoke_portable's registry search. Run from the repository root:
    python -m unittest discover -s scripts -p "test_smoke_portable.py"

It makes a key of its own under HKEY_CURRENT_USER\\Software and removes it again.
"""

import os
import sys
import unittest

from smoke_portable import registry_mentions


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
