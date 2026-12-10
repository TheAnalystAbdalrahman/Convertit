import { assert, test } from 'vitest';
import type { FileDetail } from '../convert/inspection';
import type { Ending } from '../convert/job';
import type { Row } from '../convert/queue';
import { t } from '../testing/english';
import { say } from '../i18n/i18n';
import {
  checkDrafts as check,
  lengthMs,
  parseTime,
  partStatus,
  type PartRow,
  splitBlocker as blocker,
  splitStatus,
} from './model';

/** The parts, or the problem written in English. */
const checkDrafts = (...args: Parameters<typeof check>) => {
  const checked = check(...args);
  return Array.isArray(checked) ? checked : say(checked, t);
};
/** Why the file cannot be split, written in English. */
const splitBlocker = (...args: Parameters<typeof blocker>) => {
  const reason = blocker(...args);
  return reason === null ? null : say(reason, t);
};

const song = (durationSeconds: number | null, tracks = 1): FileDetail => ({
  summary: {
    container: 'mov',
    durationSeconds,
    hasVideo: false,
    subtitles: [],
    audio: Array.from({ length: tracks }, (_, index) => ({ index, codec: 'aac', channels: 2, language: null })),
  },
});

test('times are read as seconds, m:ss or h:mm:ss', () => {
  assert.equal(parseTime('90'), 90_000);
  assert.equal(parseTime('5.25'), 5_250);
  assert.equal(parseTime(' 1:05 '), 65_000);
  assert.equal(parseTime('1:05.5'), 65_500);
  assert.equal(parseTime('0:00'), 0);
  assert.equal(parseTime('1:02:03.007'), 3_723_007);
  assert.equal(parseTime('125:00'), 7_500_000);
  for (const text of ['', ' ', '1:60', '1:60:00', '-1', '1.2345', '1:', ':05', 'abc', '1::2', '1,5', '1:05:']) {
    assert.isNull(parseTime(text), text);
  }
});

test('a file is split by its length, rounded up', () => {
  assert.equal(lengthMs(song(2.0001)), 2_001);
  assert.isNull(lengthMs(song(null)));
  assert.isNull(lengthMs(song(0)));
  assert.isNull(lengthMs({ error: 'Unreadable.' }));
  assert.isNull(lengthMs(undefined));

  assert.equal(splitBlocker(undefined, false, 'a.mp4'), 'Wait until this file has been read.');
  assert.equal(splitBlocker({ error: 'Unreadable.' }, false, 'a.mp4'), 'Unreadable.');
  assert.include(splitBlocker({ image: { format: 'png', width: 1, height: 1 } }, false, 'a.mp4')!, 'This is an image.');
  assert.isNull(splitBlocker({ pdf: { pages: 2, repaired: false } }, false, 'a.mp4'));
  assert.include(splitBlocker(song(null), false, 'a.mp4')!, 'cannot tell how long');
  assert.isNull(splitBlocker(song(2, 0), false, 'a.mp4'));
  assert.include(splitBlocker(song(2, 0), true, 'a.mp4')!, 'no audio track to cut accurately');
  assert.isNull(splitBlocker(song(2), true, 'a.mp4'));
  // A fast cut keeps the file's type, which must be one Convertit writes.
  assert.include(splitBlocker(song(2), false, 'a.mkv')!, 'writes only MP4, M4A and WAV');
  assert.include(splitBlocker(song(2), false, 'a.WebM')!, 'Choose an accurate cut');
  assert.isNull(splitBlocker(song(2), true, 'a.mkv'));
  assert.isNull(splitBlocker(song(2), false, 'a.M4A'));
  // With no audio either, neither cut works, and the hint does not send the user back and forth.
  assert.include(splitBlocker(song(2, 0), false, 'a.mov')!, 'cannot be split');
  assert.include(splitBlocker(song(2, 0), true, 'a.mov')!, 'cannot be split');
  assert.isNull(splitBlocker({ pdf: { pages: 2, repaired: false } }, false, 'a.pdf'));
});

test('parts are checked as Rust checks them', () => {
  const draft = (start: string, end: string) => ({ start, end });
  assert.deepEqual(checkDrafts([draft('0:00', '1:05'), draft('1:05', '2:10.5')], 130_500), [
    { startMs: 0, endMs: 65_000 },
    { startMs: 65_000, endMs: 130_500 },
  ]);
  // Overlapping parts are allowed; a length not yet known is checked by Rust.
  assert.deepEqual(checkDrafts([draft('0', '10'), draft('5', '15')], null), [
    { startMs: 0, endMs: 10_000 },
    { startMs: 5_000, endMs: 15_000 },
  ]);
  assert.equal(checkDrafts([], 1_000), 'Add at least one part to cut.');
  assert.equal(checkDrafts(Array(21).fill(draft('0', '1')), null), 'Cut at most 20 parts at a time.');
  assert.equal(checkDrafts([draft('x', '1')], null), 'The part needs a start such as 1:05 or 1:05.5.');
  assert.equal(checkDrafts([draft('0', '1'), draft('1', '')], null), 'Part 2 needs an end such as 2:10 or 2:10.25.');
  assert.equal(checkDrafts([draft('2', '1')], null), 'The part must end after it starts.');
  assert.equal(checkDrafts([draft('1', '1.05')], null), 'The part is shorter than 0.1 seconds.');
  assert.isArray(checkDrafts([draft('1', '1.1')], null));
  assert.equal(
    checkDrafts([draft('0', '2:10.501')], 130_500),
    'The part goes past the end of the file, which is 2:10.5 long.',
  );
  assert.equal(checkDrafts([draft('0', '1'), draft('0:00', '0:01')], null), 'Part 2 is the same as part 1.');
});

const row = (state: Row['state'], outcome: Row['outcome'] = null): Row => ({
  name: 'talk.mp4',
  item: 0,
  state,
  outcome,
});
const part = { startMs: 2_500, endMs: 4_500 };

test('each part says how its cut is going, and where a fast cut really runs', () => {
  const status = (state: Row['state'], outcome: Row['outcome'] = null, cutAt: PartRow['cutAt'] = null) =>
    partStatus({ part, label: { key: 'split.range', params: { start: '0:02.5', end: '0:04.5' } }, row: row(state, outcome), cutAt }, t);
  assert.equal(status({ stage: 'waiting' }), 'Waiting');
  assert.equal(status({ stage: 'starting', name: 'talk.mp4', fraction: null }), 'Reading…');
  assert.equal(status({ stage: 'converting', name: 'talk.mp4', fraction: null }), 'Cutting…');
  assert.equal(status({ stage: 'converting', name: 'talk.mp4', fraction: 0.424 }), 'Cutting: 42%');
  assert.equal(status({ stage: 'validating', name: 'talk.mp4', fraction: 1 }), 'Checking the part…');

  const saved = {
    stage: 'ended',
    name: 'talk.mp4',
    ok: true,
    saved: 'talk 0m02.5s-0m04.5s.mp4',
    ending: { kind: 'finished', name: 'talk 0m02.5s-0m04.5s.mp4' },
  } as const;
  assert.equal(status(saved, 'converted'), 'Saved talk 0m02.5s-0m04.5s.mp4.');
  assert.equal(status(saved, 'converted', part), 'Saved talk 0m02.5s-0m04.5s.mp4.');
  assert.equal(
    status(saved, 'converted', { startMs: 2_000, endMs: 4_550 }),
    'Saved talk 0m02.5s-0m04.5s.mp4. It runs from 0:02 to 0:04.55.',
  );
  const ended = (ending: Ending) => ({ stage: 'ended', name: 'talk.mp4', ok: false, saved: null, ending }) as const;
  assert.equal(status(ended({ kind: 'cancelled', cleaned: true }), 'cancelled'), 'Cancelled. No output was kept.');
  assert.equal(
    status(ended({ kind: 'cancelled', cleaned: false }), 'cancelled'),
    'Cancelled, but a temporary file could not be removed.',
  );
  assert.equal(
    status(ended({ kind: 'failed', message: 'The part did not come out as expected.', cleaned: true }), 'failed'),
    'The part did not come out as expected.',
  );
});

test("a PDF's pages say how their copy is going", () => {
  const pages = (state: Row['state'], outcome: Row['outcome'] = null) =>
    partStatus({ part: null, label: { key: 'preset.pages', params: { first: '2', last: '3' } }, row: row(state, outcome), cutAt: null }, t);
  assert.equal(pages({ stage: 'converting', name: 'a.pdf', fraction: null }), 'Copying the pages…');
  assert.equal(pages({ stage: 'validating', name: 'a.pdf', fraction: 1 }), 'Checking the new PDF…');
  const saved = {
    stage: 'ended',
    name: 'a.pdf',
    ok: true,
    saved: 'a pages 2-3.pdf',
    ending: { kind: 'finished', name: 'a pages 2-3.pdf' },
  } as const;
  assert.equal(pages(saved, 'converted'), 'Saved a pages 2-3.pdf.');
  const rows = [{ part: null, label: { key: 'preset.page', params: { first: '1' } } as const, cutAt: null, row: row({ stage: 'waiting' }) }];
  assert.equal(splitStatus(rows, false, t), 'Copying 1 part: 0 done.');
});

test('the parts being cut read as one batch', () => {
  const rows = (...outcomes: Row['outcome'][]) =>
    outcomes.map((outcome) => ({ part, label: { key: 'preset.page', params: { first: '1' } } as const, cutAt: null, row: row({ stage: 'waiting' }, outcome) }));
  assert.equal(splitStatus(rows(null), false, t), 'Cutting 1 part: 0 done.');
  assert.equal(splitStatus(rows('converted', null, 'failed'), false, t), 'Cutting 3 parts: 2 done.');
  assert.equal(splitStatus(rows('converted', 'converted'), true, t), 'Done: 2 saved.');
  assert.equal(splitStatus(rows('converted', 'failed', 'cancelled'), true, t), 'Done: 1 saved, 1 failed, 1 cancelled.');
});
