"""Tests for check_explorer_menu.py, with a registry held in a dict."""

import unittest

import check_explorer_menu as menu

INSTALL = r'C:\Users\ü 音\AppData\Local\Convertit'
EXE = INSTALL + r'\convertit.exe'


class FakeRegistry:
    """Values by (key, name), and keys that exist with or without values."""

    def __init__(self, values=None, keys=()):
        self.values = dict(values or {})
        self.keys = set(keys) | {key for key, _ in self.values}

    def exists(self, key):
        return key in self.keys

    def read(self, key, value):
        data = self.values.get((key, value))
        return data if isinstance(data, str) else None

    def raw(self, key, value):
        data = self.values.get((key, value))
        if data is None:
            return None
        return {int: 'dword', str: 'string', bytes: 'binary'}[type(data)], data


def installed(*types, exe=EXE):
    values = {}
    for ext in types:
        key = menu.VERB.format(ext=ext)
        values[(key, '')] = 'Convert with Convertit'
        values[(key, 'Icon')] = f'"{exe}",0'
        values[(key, 'MultiSelectModel')] = 'Player'
        values[(key + menu.COMMAND, '')] = f'"{exe}" "%1"'
    return values


class CheckExplorerMenuTest(unittest.TestCase):
    def test_the_hook_lists_the_types_it_adds(self):
        types = menu.listed_types(menu.HOOK.read_text(encoding='utf-8'))
        self.assertIn('mp4', types)
        self.assertIn('pdf', types)
        self.assertEqual(len(types), len(set(types)))

    def test_a_complete_entry_passes_whatever_the_case_of_its_path(self):
        registry = FakeRegistry(installed('mp4', 'pdf', exe=EXE.upper()))
        self.assertEqual(menu.check(['mp4', 'pdf'], registry, INSTALL + '\\'), [])

    def test_a_wrong_or_missing_part_is_named(self):
        registry = FakeRegistry(installed('mp4', 'pdf', 'wav', 'png'))
        registry.values[(menu.VERB.format(ext='pdf') + menu.COMMAND, '')] = r'"C:\other\convertit.exe" "%1"'
        del registry.values[(menu.VERB.format(ext='mp4'), 'MultiSelectModel')]
        registry.values[(menu.VERB.format(ext='wav') + menu.COMMAND, '')] = f'"{EXE}"'
        registry.values[(menu.VERB.format(ext='png'), 'Icon')] = EXE
        problems = menu.check(['mp4', 'pdf', 'wav', 'png'], registry, INSTALL)
        self.assertEqual([problem.split(':')[0] for problem in problems], ['.mp4', '.pdf', '.wav', '.png'])

    def test_after_uninstall_any_part_left_is_reported(self):
        self.assertEqual(menu.check(['mp4'], FakeRegistry(), None), [])
        values = installed('mp4', 'wav', 'png')
        key = menu.VERB.format
        left = [
            # Only the icon value, only an empty command key, and an empty verb key.
            FakeRegistry({(key(ext='mp4'), 'Icon'): values[(key(ext='mp4'), 'Icon')]}),
            FakeRegistry(keys={key(ext='mp4'), key(ext='mp4') + menu.COMMAND}),
            FakeRegistry(keys={key(ext='mp4')}),
        ]
        for registry in left:
            self.assertEqual(
                menu.check(['mp4', 'wav'], registry, None),
                ['.mp4: the menu entry was left behind'],
            )

    def test_planted_values_must_be_kept_as_they_were(self):
        kept = {(key, value): data for key, value, _, data in menu.KEEPERS}
        self.assertEqual(menu.check_kept(FakeRegistry(kept)), [])
        dword_key, _, _, number = menu.KEEPERS[0]
        changed = dict(kept)
        changed[(dword_key, '')] = str(number)
        del changed[menu.KEEPERS[2][:2]]
        problems = menu.check_kept(FakeRegistry(changed))
        self.assertEqual(
            problems,
            [f'{dword_key}: the default value was not kept', f'{menu.KEEPERS[2][0]}: Kept was not kept'],
        )

    def test_the_planted_values_are_ones_the_old_check_lost(self):
        # A default value that is not a string, or too long for NSIS, as well as a named one.
        self.assertEqual(
            [(value, kind) for _, value, kind, _ in menu.KEEPERS],
            [('', 'dword'), ('', 'string'), ('Kept', 'binary')],
        )
        self.assertGreater(len(menu.KEEPERS[1][3]), 8192)


if __name__ == '__main__':
    unittest.main()
