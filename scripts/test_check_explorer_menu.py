"""Tests for check_explorer_menu.py, with a registry held in a dict."""

import unittest
from pathlib import Path

import check_explorer_menu as menu

INSTALL = Path('C:/Users/ü 音/AppData/Local/Convertit')
EXE = INSTALL / 'convertit.exe'


def installed(*types):
    values = {}
    for ext in types:
        key = menu.VERB.format(ext=ext)
        values[(key, '')] = 'Convert with Convertit'
        values[(key, 'Icon')] = f'"{EXE}",0'
        values[(key, 'MultiSelectModel')] = 'Player'
        values[(key + menu.COMMAND, '')] = f'"{EXE}" "%1"'
    return values


class CheckExplorerMenuTest(unittest.TestCase):
    def test_the_hook_lists_the_types_it_adds(self):
        types = menu.listed_types(menu.HOOK.read_text(encoding='utf-8'))
        self.assertIn('mp4', types)
        self.assertIn('pdf', types)
        self.assertEqual(len(types), len(set(types)))

    def test_a_complete_entry_passes_and_a_wrong_or_missing_one_is_named(self):
        values = installed('mp4', 'pdf')
        self.assertEqual(menu.check(['mp4', 'pdf'], lambda k, v: values.get((k, v)), INSTALL), [])
        values[(menu.VERB.format(ext='pdf') + menu.COMMAND, '')] = r'"C:\other.exe" "%1"'
        del values[(menu.VERB.format(ext='mp4'), 'MultiSelectModel')]
        problems = menu.check(['mp4', 'pdf'], lambda k, v: values.get((k, v)), INSTALL)
        self.assertEqual(len(problems), 2)
        self.assertTrue(problems[0].startswith('.mp4: '))
        self.assertTrue(problems[1].startswith('.pdf: '))

    def test_after_uninstall_any_part_left_is_reported(self):
        self.assertEqual(menu.check(['mp4'], lambda k, v: None, None), [])
        values = installed('mp4')
        left = {k: v for k, v in values.items() if k[0].endswith(menu.COMMAND)}
        self.assertEqual(
            menu.check(['mp4', 'wav'], lambda k, v: left.get((k, v)), None),
            ['.mp4: the menu entry was left behind'],
        )


if __name__ == '__main__':
    unittest.main()
