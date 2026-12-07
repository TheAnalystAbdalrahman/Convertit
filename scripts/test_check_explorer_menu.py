"""Tests for check_explorer_menu.py, with a registry held in a dict."""

import unittest

import check_explorer_menu as menu

# Always there in the registry.
CLASSES = r'Software\Classes'
INSTALL = r'C:\Users\ü 音\AppData\Local\Convertit'
EXE = INSTALL + r'\convertit.exe'


class FakeRegistry:
    """Values by (key, name), and keys that exist with or without values."""

    def __init__(self, values=None, keys=()):
        self.values = dict(values or {})
        self.keys = set()
        # A key's parents exist too, as in the registry.
        for key in set(keys) | {key for key, _ in self.values}:
            self._make(key)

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

    # Writing, as WindowsRegistry does. `fail_at` makes the write with that index, counting key
    # creations and values from 0, raise `failure` instead; `writes` counts them.
    fail_at = None
    failure = OSError
    writes = 0

    def _write(self):
        if self.fail_at == self.writes:
            raise self.failure('the write failed')
        self.writes += 1

    def _make(self, key):
        # As CreateKey, it makes every missing key above it too.
        parts = key.split('\\')
        self.keys.update('\\'.join(parts[: n + 1]) for n in range(len(parts)))

    def create_key(self, key):
        self._write()
        self._make(key)

    def set(self, key, value, kind, data):
        self._write()
        self._make(key)
        self.values[(key, value)] = data

    def delete_value(self, key, value):
        self.values.pop((key, value), None)

    def is_empty(self, key):
        return not any(k == key for k, _ in self.values) and not any(k.startswith(key + '\\') for k in self.keys)

    def delete_key(self, key):
        assert self.is_empty(key), key
        self.keys.discard(key)

    def snapshot(self):
        return set(self.keys), dict(self.values)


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

    def test_planting_and_removing_leaves_the_registry_as_it_was(self):
        # Another app's value in a key the planting shares, and an unrelated key.
        registry = FakeRegistry({(r'Software\Classes\SystemFileAssociations\.png', 'Other'): 'theirs'}, keys={CLASSES})
        before = registry.snapshot()
        self.assertEqual(menu.plant(registry), [])
        self.assertEqual(menu.check_kept(registry), [])
        self.assertTrue(registry.exists(menu.RECORD))
        self.assertEqual(menu.unplant(registry), [])
        self.assertEqual(registry.snapshot(), before)
        # A second removal finds nothing recorded and touches nothing.
        self.assertEqual(menu.unplant(registry), [])
        self.assertEqual(registry.snapshot(), before)

    def test_planting_refuses_over_any_value_or_an_earlier_planting_and_writes_nothing(self):
        key, value, _, _ = menu.KEEPERS[2]
        registry = FakeRegistry({(key, value): b'theirs'})
        before = registry.snapshot()
        self.assertEqual(menu.plant(registry), [f'{key}: Kept is there already'])
        self.assertEqual(registry.snapshot(), before)
        registry = FakeRegistry(keys={menu.RECORD})
        before = registry.snapshot()
        self.assertEqual(len(menu.plant(registry)), 1)
        self.assertEqual(registry.snapshot(), before)

    def test_removing_leaves_a_value_changed_after_planting_and_the_key_that_holds_it(self):
        registry = FakeRegistry()
        menu.plant(registry)
        dword_key = menu.KEEPERS[0][0]
        registry.values[(dword_key, '')] = 8
        self.assertEqual(
            menu.unplant(registry),
            [f'{dword_key}: the default value changed after it was planted, so it was left'],
        )
        self.assertEqual(registry.values, {(dword_key, ''): 8})
        self.assertTrue(registry.exists(dword_key))
        self.assertFalse(registry.exists(menu.RECORD))

    def test_without_a_record_nothing_is_removed_even_values_that_look_planted(self):
        kept = {(key, value): data for key, value, _, data in menu.KEEPERS}
        registry = FakeRegistry(kept)
        before = registry.snapshot()
        self.assertEqual(menu.unplant(registry), [])
        self.assertEqual(registry.snapshot(), before)

    def test_a_planting_that_fails_at_any_write_removes_what_it_wrote(self):
        counted = FakeRegistry(keys={CLASSES})
        menu.plant(counted)
        # The record key, its first save, and for each key and value a save and the write.
        self.assertGreater(counted.writes, 2 + 2 * len(menu.KEEPERS))
        for index in range(counted.writes):
            registry = FakeRegistry(keys={CLASSES})
            before = registry.snapshot()
            registry.fail_at = index
            with self.assertRaises(OSError):
                menu.plant(registry)
            registry.fail_at = None
            self.assertEqual(registry.snapshot(), before, index)

    def test_a_planting_that_stops_at_any_write_is_removed_by_a_later_unplant(self):
        class Stopped(BaseException):
            """As a process that is killed: plant() gets no chance to remove anything."""

        counted = FakeRegistry(keys={CLASSES})
        menu.plant(counted)
        for index in range(counted.writes):
            registry = FakeRegistry(keys={CLASSES})
            before = registry.snapshot()
            registry.fail_at, registry.failure = index, Stopped
            with self.assertRaises(Stopped):
                menu.plant(registry)
            registry.fail_at = None
            self.assertEqual(menu.unplant(registry), [])
            self.assertEqual(registry.snapshot(), before, index)

    def test_planting_runs_only_on_a_github_hosted_runner(self):
        self.assertTrue(menu.disposable({'GITHUB_ACTIONS': 'true', 'RUNNER_ENVIRONMENT': 'github-hosted'}))
        for env in ({}, {'GITHUB_ACTIONS': 'true', 'RUNNER_ENVIRONMENT': 'self-hosted'}, {'GITHUB_ACTIONS': 'true'}):
            self.assertFalse(menu.disposable(env))
            # Refused before the registry is opened, so this runs anywhere.
            self.assertEqual(menu.main(['--plant'], env=env), 1)


if __name__ == '__main__':
    unittest.main()
