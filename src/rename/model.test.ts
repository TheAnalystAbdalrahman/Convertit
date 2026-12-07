import { assert, test } from 'vitest';
import { say } from '../i18n/i18n';
import { t } from '../testing/english';
import {
  applyHint as hint,
  clampWhole,
  defaultRule,
  moveActive,
  type Preview,
  type PreviewRow,
  scrollToShow,
  summaryText as summary,
  visibleWindow,
} from './model';

const summaryText = (rows: readonly PreviewRow[]) => summary(rows, t);
const applyHint = (preview: Preview | null) => say(hint(preview), t);

const row = (status: PreviewRow['status']): PreviewRow => ({
  original: 'a.txt',
  proposed: 'b.txt',
  status,
  reason: null,
});

test('default rules match the Rust input shape', () => {
  assert.deepEqual(defaultRule('replace'), {
    kind: 'replace',
    find: '',
    replace: '',
    caseSensitive: false,
  });
  assert.deepEqual(defaultRule('number'), {
    kind: 'number',
    start: 1,
    step: 1,
    padWidth: 3,
    atEnd: false,
    separator: ' ',
  });
});

test('number fields stay whole and in range', () => {
  assert.strictEqual(clampWhole(3.7, 0, 9), 3);
  assert.strictEqual(clampWhole(-2, 0, 9), 0);
  assert.strictEqual(clampWhole(42, 0, 9), 9);
  assert.strictEqual(clampWhole(Number.NaN, 1, 9), 1);
});

test('summaries count staged rows as ready and pluralize', () => {
  assert.strictEqual(
    summaryText([row('ready'), row('staged'), row('conflict'), row('invalid'), row('invalid')]),
    '5 files: 2 ready, 1 conflict, 2 invalid names',
  );
  assert.strictEqual(summaryText([row('unchanged')]), '1 file: 1 unchanged');
  assert.strictEqual(summaryText([]), '0 files');
});

test('the visible window covers the viewport plus overscan and never exceeds the list', () => {
  assert.deepEqual(visibleWindow(0, 320, 32, 500, 4), { start: 0, end: 15 });
  assert.deepEqual(visibleWindow(3200, 320, 32, 500, 4), { start: 96, end: 115 });
  assert.deepEqual(visibleWindow(1e9, 320, 32, 500, 4), { start: 500, end: 500 });
  assert.deepEqual(visibleWindow(0, 320, 32, 3, 4), { start: 0, end: 3 });
  assert.deepEqual(visibleWindow(0, 320, 32, 0), { start: 0, end: 0 });
});

test('keyboard navigation moves within the list', () => {
  assert.strictEqual(moveActive('ArrowDown', 0, 500, 10), 1);
  assert.strictEqual(moveActive('ArrowUp', 0, 500, 10), 0);
  assert.strictEqual(moveActive('PageDown', 495, 500, 10), 499);
  assert.strictEqual(moveActive('PageUp', 5, 500, 10), 0);
  assert.strictEqual(moveActive('Home', 250, 500, 10), 0);
  assert.strictEqual(moveActive('End', 0, 500, 10), 499);
  assert.strictEqual(moveActive('ArrowDown', 700, 500, 10), 499);
  assert.strictEqual(moveActive('a', 0, 500, 10), null);
  assert.strictEqual(moveActive('ArrowDown', 0, 0, 10), null);
});

test('scrolling brings the active row fully into view', () => {
  assert.strictEqual(scrollToShow(5, 0, 320, 32), null);
  assert.strictEqual(scrollToShow(10, 0, 320, 32), 32);
  assert.strictEqual(scrollToShow(2, 200, 320, 32), 64);
});

test('the apply hint explains the real reason renaming is blocked', () => {
  const preview = (rows: PreviewRow[], unlistedFolders = 0) => ({
    rows,
    canApply: false,
    unlistedFolders,
    version: 1,
  });
  assert.strictEqual(applyHint(preview([row('unchanged')])), 'No name changes yet. Add or edit a rule.');
  assert.strictEqual(
    applyHint(preview([row('ready'), row('invalid')])),
    'Fix every conflict and invalid name first.',
  );
  assert.strictEqual(
    applyHint(preview([row('ready')], 1)),
    'Renaming is blocked until every folder can be checked.',
  );
  assert.match(applyHint(null), /undo the last rename/);
  assert.match(applyHint({ rows: [row('ready')], canApply: true, unlistedFolders: 0, version: 1 }), /Only names change/);
});
