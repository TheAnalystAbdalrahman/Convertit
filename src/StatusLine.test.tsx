// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, assert, beforeEach, test, vi } from 'vitest';
import { SPOKEN_INTERVAL_MS, StatusLine } from './StatusLine';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.useFakeTimers();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.useRealTimers();
});

const show = (text: string, urgent = false, ok?: boolean) =>
  act(() => root.render(<StatusLine className="job-status" text={text} urgent={urgent} ok={ok} />));
const shown = () => container.querySelector('.job-status')!;
const spoken = () => container.querySelector('[role="status"]')!.textContent;
const wait = (ms: number) => act(() => vi.advanceTimersByTime(ms));

test('every change is shown, while only the live region is read out', () => {
  show('Converting clip.mp4: 1%', false, true);
  assert.equal(shown().textContent, 'Converting clip.mp4: 1%');
  assert.equal(shown().getAttribute('aria-hidden'), 'true');
  assert.equal(shown().getAttribute('data-ok'), 'true');
  assert.equal(container.querySelectorAll('[role="status"]').length, 1);
  assert.equal(spoken(), 'Converting clip.mp4: 1%');
});

test('progress is read out at most once per interval, always the latest', () => {
  show('Read 1 of 1,000 files…');
  assert.equal(spoken(), 'Read 1 of 1,000 files…');
  for (let read = 2; read <= 300; read += 1) {
    show(`Read ${read} of 1,000 files…`);
    wait(10);
  }
  // Three seconds of files, none read out yet.
  assert.equal(shown().textContent, 'Read 300 of 1,000 files…');
  assert.equal(spoken(), 'Read 1 of 1,000 files…');
  // The latest is read out an interval after the first.
  wait(SPOKEN_INTERVAL_MS - 2990 - 1);
  assert.equal(spoken(), 'Read 1 of 1,000 files…');
  wait(1);
  assert.equal(spoken(), 'Read 300 of 1,000 files…');
  // Once spoken, the next change waits for a whole interval again.
  show('Read 301 of 1,000 files…');
  wait(SPOKEN_INTERVAL_MS - 1);
  assert.equal(spoken(), 'Read 300 of 1,000 files…');
  wait(1);
  assert.equal(spoken(), 'Read 301 of 1,000 files…');
});

test('an urgent text is read out at once and drops pending progress', () => {
  show('Merging: 10%');
  show('Merging: 11%');
  show('Cancelling…', true);
  assert.equal(spoken(), 'Cancelling…');
  show('Merge cancelled. No merged file was kept.', true);
  assert.equal(spoken(), 'Merge cancelled. No merged file was kept.');
  wait(SPOKEN_INTERVAL_MS * 2);
  assert.equal(spoken(), 'Merge cancelled. No merged file was kept.');
});

test('progress after a quiet spell is read out at once', () => {
  show('Done: 3 converted.', true);
  wait(SPOKEN_INTERVAL_MS);
  show('Converting clip.mp4: 4%');
  assert.equal(spoken(), 'Converting clip.mp4: 4%');
});

const region = () => container.querySelector('[role="status"]')!;

test('the live region is in place, empty, before its first text', () => {
  show('');
  assert.equal(spoken(), '');
  assert.isTrue((shown() as HTMLElement).hidden);
  const before = region();
  const changes: MutationRecord[] = [];
  const observer = new MutationObserver((records) => changes.push(...records));
  observer.observe(container, { childList: true, subtree: true, characterData: true });
  show('Reading 3 files…');
  observer.takeRecords().forEach((record) => changes.push(record));
  observer.disconnect();
  assert.strictEqual(region(), before);
  assert.equal(spoken(), 'Reading 3 files…');
  assert.isFalse((shown() as HTMLElement).hidden);
  assert.isTrue(changes.some((record) => before.contains(record.target) && record.addedNodes.length > 0));
});

test('a text first shown at mount is still put in after the region', () => {
  const changes: MutationRecord[] = [];
  const observer = new MutationObserver((records) => changes.push(...records));
  observer.observe(container, { childList: true, subtree: true });
  show('Reading 3 files…');
  changes.push(...observer.takeRecords());
  observer.disconnect();
  assert.equal(spoken(), 'Reading 3 files…');
  // One change adds the empty region; a later one adds its text.
  assert.isTrue(changes.some((record) => record.target === region() && record.addedNodes.length > 0));
});

test('the same ending twice in a row is read out again', () => {
  show('clip.mp4: the drive is full.', true);
  const first = region().firstElementChild;
  // Retry starts, and fails the same way before its start is read out.
  show('Reading clip.mp4…');
  show('clip.mp4: the drive is full.', true);
  assert.equal(spoken(), 'clip.mp4: the drive is full.');
  assert.notStrictEqual(region().firstElementChild, first);
  wait(SPOKEN_INTERVAL_MS * 2);
  assert.equal(spoken(), 'clip.mp4: the drive is full.');
});

test('a text already read out is not read again when only its urgency changes', () => {
  show('Done: 3 converted.');
  const first = region().firstElementChild;
  show('Done: 3 converted.', true);
  assert.strictEqual(region().firstElementChild, first);
});

test('an ending first shown as progress is read out at once when it becomes urgent', () => {
  show('clip.mp4: the drive is full.', true);
  const first = region().firstElementChild;
  // A retry: the file fails before the batch ends, so its message is still progress.
  show('Reading clip.mp4…');
  show('clip.mp4: the drive is full.');
  assert.strictEqual(region().firstElementChild, first);
  // The batch ends: the same text, now urgent, is read out without waiting.
  show('clip.mp4: the drive is full.', true);
  assert.notStrictEqual(region().firstElementChild, first);
  assert.equal(spoken(), 'clip.mp4: the drive is full.');
  const second = region().firstElementChild;
  wait(SPOKEN_INTERVAL_MS * 2);
  assert.strictEqual(region().firstElementChild, second);
});
