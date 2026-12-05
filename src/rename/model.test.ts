import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  clampWhole,
  defaultRule,
  moveActive,
  type PreviewRow,
  scrollToShow,
  summaryText,
  visibleWindow,
} from './model.ts';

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
  assert.equal(clampWhole(3.7, 0, 9), 3);
  assert.equal(clampWhole(-2, 0, 9), 0);
  assert.equal(clampWhole(42, 0, 9), 9);
  assert.equal(clampWhole(Number.NaN, 1, 9), 1);
});

test('summaries count staged rows as ready and pluralize', () => {
  assert.equal(
    summaryText([row('ready'), row('staged'), row('conflict'), row('invalid'), row('invalid')]),
    '5 files: 2 ready, 1 conflict, 2 invalid names',
  );
  assert.equal(summaryText([row('unchanged')]), '1 file: 1 unchanged');
  assert.equal(summaryText([]), '0 files');
});

test('the visible window covers the viewport plus overscan and never exceeds the list', () => {
  assert.deepEqual(visibleWindow(0, 320, 32, 500, 4), { start: 0, end: 15 });
  assert.deepEqual(visibleWindow(3200, 320, 32, 500, 4), { start: 96, end: 115 });
  assert.deepEqual(visibleWindow(1e9, 320, 32, 500, 4), { start: 500, end: 500 });
  assert.deepEqual(visibleWindow(0, 320, 32, 3, 4), { start: 0, end: 3 });
  assert.deepEqual(visibleWindow(0, 320, 32, 0), { start: 0, end: 0 });
});

test('keyboard navigation moves within the list', () => {
  assert.equal(moveActive('ArrowDown', 0, 500, 10), 1);
  assert.equal(moveActive('ArrowUp', 0, 500, 10), 0);
  assert.equal(moveActive('PageDown', 495, 500, 10), 499);
  assert.equal(moveActive('PageUp', 5, 500, 10), 0);
  assert.equal(moveActive('Home', 250, 500, 10), 0);
  assert.equal(moveActive('End', 0, 500, 10), 499);
  assert.equal(moveActive('ArrowDown', 700, 500, 10), 499);
  assert.equal(moveActive('a', 0, 500, 10), null);
  assert.equal(moveActive('ArrowDown', 0, 0, 10), null);
});

test('scrolling brings the active row fully into view', () => {
  assert.equal(scrollToShow(5, 0, 320, 32), null);
  assert.equal(scrollToShow(10, 0, 320, 32), 32);
  assert.equal(scrollToShow(2, 200, 320, 32), 64);
});
