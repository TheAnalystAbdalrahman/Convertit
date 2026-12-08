import { assert, test } from 'vitest';
import { createI18n, say } from '../i18n/i18n';
import { en } from '../i18n/en';
import {
  chosenByRule,
  chosenPlaces,
  freeable,
  type GroupView,
  keptCopy,
  mayChoose,
  skippedNotes,
} from './model';

/** Copies as [name, modified, full path length]; the length is the name's unless given. */
const group = (files: [string, number | null, number?][], size = 10): GroupView => ({
  size,
  sha256: files.map(([name]) => name).join(),
  files: files.map(([name, modified, pathLength]) => ({ name, modified, pathLength: pathLength ?? name.length })),
});

const none = () => false;

test('each rule keeps one copy: the newest, the oldest or the shortest full path', () => {
  const copies = group([
    ['Photos/2019/beach.jpg', 2000, 40],
    ['Backup/beach.jpg', 3000, 60],
    ['Photos/beach (copy).jpg', 1000, 50],
  ]);
  assert.strictEqual(keptCopy(copies, 'newest', none), 1);
  assert.strictEqual(keptCopy(copies, 'oldest', none), 2);
  // The shortest name is not the shortest path: names leave out the folders above the chosen one.
  assert.strictEqual(keptCopy(copies, 'shortest', none), 0);
});

test('a copy with no date is kept only when no copy has one, and ties keep the first', () => {
  const copies = group([
    ['a', null],
    ['b', 5],
    ['c', 5],
  ]);
  assert.strictEqual(keptCopy(copies, 'newest', none), 1);
  assert.strictEqual(keptCopy(copies, 'oldest', none), 1);
  assert.strictEqual(keptCopy(group([['a', null], ['b', null]]), 'newest', none), 0);
  assert.strictEqual(keptCopy(group([['a', 1, 9], ['b', 1, 9]]), 'shortest', none), 0);
});

test('copies already moved are neither kept nor chosen again', () => {
  const groups = [group([['a', 3], ['b', 2], ['c', 1]]), group([['d', 1], ['e', 2]])];
  const gone = new Set(['0:0']);
  assert.strictEqual(keptCopy(groups[0], 'newest', (file) => file === 0), 1);
  assert.deepEqual([...chosenByRule(groups, 'newest', gone)].sort(), ['0:2', '1:0']);
});

test('the last copy of a file left in place may not be ticked', () => {
  const groups = [group([['a', 1], ['b', 2], ['c', 3]])];
  const chosen = new Set(['0:0']);
  const gone = new Set(['0:1']);
  assert.isTrue(mayChoose(groups, { group: 0, file: 0 }, chosen, gone), 'a ticked copy may be unticked');
  assert.isFalse(mayChoose(groups, { group: 0, file: 2 }, chosen, gone), 'the only copy left unticked');
  assert.isFalse(mayChoose(groups, { group: 0, file: 1 }, chosen, gone), 'a copy already moved');
  assert.isTrue(mayChoose(groups, { group: 0, file: 2 }, new Set(), gone));
});

test('ticked copies go to Rust in the order of the results', () => {
  const groups = [group([['a', 1], ['b', 2]]), group([['c', 1], ['d', 2], ['e', 3]])];
  assert.deepEqual(chosenPlaces(groups, new Set(['1:2', '0:1', '1:0'])), [
    { group: 0, file: 1 },
    { group: 1, file: 0 },
    { group: 1, file: 2 },
  ]);
});

test('the space that can be freed counts every copy but one', () => {
  assert.strictEqual(freeable([group([['a', 1], ['b', 1], ['c', 1]], 100), group([['d', 1], ['e', 1]], 7)]), 207);
});

test('what a scan left out is told, OneDrive first, with the limit when it was reached', () => {
  const { t } = createI18n('en', en);
  const notes = skippedNotes({
    links: 1,
    system: 0,
    onlineOnly: 2,
    empty: 3,
    hardLinks: 0,
    changed: 0,
    unreadable: 1,
    tooMany: true,
  }).map((note) => say(note, t));
  assert.deepEqual(notes, [
    '2 OneDrive items that are only online were skipped, not downloaded.',
    '1 link was not followed.',
    '3 empty files were not compared.',
    '1 item could not be read.',
    'The scan stopped after 200,000 files and folders, so some were not compared.',
  ]);
});
