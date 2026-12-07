import { assert, test } from 'vitest';
import type { FileDetail } from './inspection';
import { advance, blocker, clock, type JobState, presetLabel, runningText } from './job';
import { createI18n } from '../i18n/i18n';
import { t } from '../testing/english';

const file = (audio: { index: number; codec: string | null }[]): FileDetail => ({
  summary: {
    container: 'mov',
    durationSeconds: 60,
    hasVideo: true,
    audio: audio.map((track) => ({ ...track, channels: 2, language: null })),
  },
});

test('blockers explain why a file cannot be converted yet', () => {
  assert.strictEqual(blocker(undefined, 'mp3', null, t), 'Wait until this file has been read.');
  assert.strictEqual(blocker({ error: 'Not media.' }, 'mp3', null, t), 'Not media.');
  assert.strictEqual(blocker(file([]), 'mp3', null, t), 'This file has no audio track to convert.');
  assert.strictEqual(blocker(file([{ index: 1, codec: 'aac' }]), 'mp3', null, t), null);
  assert.strictEqual(blocker(file([{ index: 1, codec: 'aac' }]), 'm4aCopy', 1, t), null);
  assert.match(
    blocker(file([{ index: 1, codec: 'aac' }, { index: 2, codec: 'opus' }]), 'm4aCopy', 2, t) ?? '',
    /OPUS, not AAC.*Choose MP3/,
  );
  // An unknown track falls back to the first one.
  assert.strictEqual(blocker(file([{ index: 1, codec: 'aac' }]), 'm4aCopy', 9, t), null);
});

test('events move a job from start to one ending', () => {
  let state: JobState = { stage: 'starting', name: 'a.mp4', fraction: null };
  assert.strictEqual(runningText(state, t), 'Reading a.mp4…');
  // A retried merge reports merging where a conversion reports its track.
  assert.deepEqual(advance(state, { kind: 'merging' }, t), { stage: 'converting', name: 'a.mp4', fraction: null });
  state = advance(state, { kind: 'started', track: 1 }, t);
  state = advance(state, { kind: 'progress', outSeconds: 3, fraction: 0.425, done: false }, t);
  assert.strictEqual(runningText(state, t), 'Converting a.mp4: 43%');
  state = advance(state, { kind: 'progress', outSeconds: null, fraction: null, done: false }, t);
  assert.strictEqual(runningText(state, t), 'Converting a.mp4…');
  state = advance(state, { kind: 'validating' }, t);
  assert.strictEqual(runningText(state, t), 'Checking the result for a.mp4…');
  state = advance(state, { kind: 'finished', name: 'a.mp3' }, t);
  assert.deepEqual(state, {
    stage: 'ended',
    name: 'a.mp4',
    ok: true,
    saved: 'a.mp3',
    message: 'Saved a.mp3 next to the original.',
  });
  // Nothing moves an ended job.
  assert.strictEqual(advance(state, { kind: 'validating' }, t), state);
});

test('cancelled and failed endings say whether cleanup worked', () => {
  const running: JobState = { stage: 'converting', name: 'a.mp4', fraction: 0.5 };
  const cancelled = advance(running, { kind: 'cancelled', cleaned: true }, t);
  assert.strictEqual(cancelled.stage === 'ended' && cancelled.message, 'Conversion cancelled. No output was kept.');
  const leftover = advance(running, { kind: 'failed', message: 'Disk full.', cleaned: false }, t);
  assert.strictEqual(
    leftover.stage === 'ended' && leftover.message,
    'Disk full. A temporary file could not be removed.',
  );
});

test('an optimized PDF runs like a conversion, and one left as it is ends without a file', () => {
  const starting: JobState = { stage: 'starting', name: 'a.pdf', fraction: null };
  const running = advance(starting, { kind: 'optimizing' }, t);
  assert.deepEqual(running, { stage: 'converting', name: 'a.pdf', fraction: null });
  const noSaving = 'Optimizing would not make this PDF smaller (1 KB before, 2 KB after), so it was left as it is.';
  assert.deepEqual(advance(running, { kind: 'skipped', message: noSaving, cleaned: true }, t), {
    stage: 'ended',
    name: 'a.pdf',
    ok: true,
    saved: null,
    message: noSaving,
  });
  const leftover = advance(running, { kind: 'skipped', message: 'No saving.', cleaned: false }, t);
  assert.strictEqual(leftover.stage === 'ended' && leftover.message, 'No saving. A temporary file could not be removed.');
  const smaller = advance(running, { kind: 'finished', name: 'a optimized.pdf', sizes: { before: 2048, after: 1024 } }, t);
  assert.strictEqual(smaller.stage === 'ended' && smaller.saved, 'a optimized.pdf');
});

test('Keep original takes any audio, and its ending says when it converted', () => {
  const ac3 = file([{ index: 1, codec: 'ac3' }]);
  assert.strictEqual(blocker(ac3, 'original', 1, t), null);
  const running: JobState = { stage: 'validating', name: 'film.mp4', fraction: 1 };
  const note = 'AC-3 audio cannot be kept as it is in a file Convertit writes, so it was converted to MP3.';
  const ended = advance(running, { kind: 'finished', name: 'film.mp3', larger: false, note }, t);
  assert.strictEqual(ended.stage === 'ended' && ended.message, `Saved film.mp3 next to the original. ${note}`);
  const both = advance(running, { kind: 'finished', name: 'film.mp3', larger: true, note }, t);
  assert.strictEqual(
    both.stage === 'ended' && both.message,
    `Saved film.mp3 next to the original. It is larger than the original. ${note}`,
  );
});

test('the smaller presets take any audio, and a larger result says so', () => {
  const opus = file([{ index: 1, codec: 'opus' }]);
  assert.strictEqual(blocker(opus, 'mp3Small', 1, t), null);
  assert.strictEqual(blocker(opus, 'm4aSmall', 1, t), null);
  assert.strictEqual(blocker(opus, 'wav', 1, t), null);
  assert.strictEqual(blocker(opus, 'flac', 1, t), null);
  assert.match(blocker(opus, 'm4aCopy', 1, t) ?? '', /not AAC/);
  const running: JobState = { stage: 'validating', name: 'a.m4a', fraction: 1 };
  const ended = advance(running, { kind: 'finished', name: 'a.mp3', larger: true }, t);
  assert.strictEqual(
    ended.stage === 'ended' && ended.message,
    'Saved a.mp3 next to the original. It is larger than the original.',
  );
});

test('images take image formats, and media files take audio formats', () => {
  const picture: FileDetail = { image: { format: 'png', width: 4, height: 3 } };
  const webp = { format: 'webp', quality: 'small' } as const;
  assert.strictEqual(blocker(picture, webp, null, t), null);
  assert.strictEqual(blocker(picture, 'mp3', null, t), 'This is an image. Choose JPEG, PNG or WebP.');
  assert.strictEqual(
    blocker(file([{ index: 1, codec: 'aac' }]), webp, 1, t),
    'This is not an image. Choose an audio format.',
  );
  assert.strictEqual(blocker(undefined, webp, null, t), 'Wait until this file has been read.');
  assert.strictEqual(blocker({ error: 'Damaged.' }, webp, null, t), 'Damaged.');
  const pdf: FileDetail = { pdf: { pages: 3, repaired: false } };
  for (const preset of [webp, 'mp3'] as const) {
    assert.strictEqual(blocker(pdf, preset, null, t), 'This is a PDF. Convert works with audio, video and image files.');
  }
  assert.strictEqual(presetLabel('m4aSmall', t), 'M4A, 128 kbit/s');
  assert.strictEqual(presetLabel('wav', t), 'WAV');
  assert.strictEqual(presetLabel('original', t), 'Keep original');
  assert.strictEqual(presetLabel('m4aCopy', t), 'M4A, original quality');
  assert.strictEqual(presetLabel('flac', t), 'FLAC');
  assert.strictEqual(presetLabel(webp, t), 'WebP, small size');
  assert.strictEqual(presetLabel('merge', t), 'Merge');
  assert.strictEqual(presetLabel('pdfOptimize', t), 'Optimize PDF');
  const part = { startMs: 2_500, endMs: 4_500 };
  assert.strictEqual(presetLabel({ part, cut: 'fast' }, t), 'Split 0:02.5 to 0:04.5, fast');
  assert.strictEqual(
    presetLabel({ part: { startMs: 0, endMs: 3_723_007 }, cut: { accurate: 'mp3Small' } }, t),
    'Split 0:00 to 1:02:03.007, accurate, MP3, smaller',
  );
  assert.strictEqual(presetLabel({ format: 'jpeg', quality: 'high' }, t), 'JPEG, high quality');
  assert.strictEqual(presetLabel({ pdfPages: { first: 1, last: 3 } }, t), 'Pages 1-3');
  assert.strictEqual(presetLabel({ pdfPages: { first: 5, last: 5 } }, t), 'Page 5');
  assert.strictEqual(presetLabel({ pdfPages: { first: 8, last: null } }, t), 'Pages 8 to the end');
  assert.strictEqual(presetLabel({ pdfEdit: { rotate: 270 } }, t), 'Rotate pages 270°');
  assert.strictEqual(presetLabel({ pdfEdit: 'delete' }, t), 'Delete pages');
  assert.strictEqual(presetLabel({ pdfEdit: 'extract' }, t), 'Extract pages');
});

test('times read as Rust writes them', () => {
  assert.strictEqual(clock(5_000), '0:05');
  assert.strictEqual(clock(65_250), '1:05.25');
  assert.strictEqual(clock(3_723_007), '1:02:03.007');
});

test('a retried cut reports cutting and keeps going past where it started', () => {
  let state: JobState = { stage: 'starting', name: 'talk.mp4', fraction: null };
  state = advance(state, { kind: 'cutting' }, t);
  assert.deepEqual(state, { stage: 'converting', name: 'talk.mp4', fraction: null });
  state = advance(state, { kind: 'validating' }, t);
  assert.deepEqual(advance(state, { kind: 'cutAt', startMs: 2_000, endMs: 4_550 }, t), state);
  state = advance(state, { kind: 'finished', name: 'talk 0m02.5s-0m04.5s.mp4' }, t);
  assert.strictEqual(state.stage, 'ended');
});

test("the model's text comes from the chosen language, and falls back to English", () => {
  const { t: other } = createI18n('ar', {
    preset: { merge: 'دمج', page: 'الصفحة {first}' },
    queue: { kept: { zero: 'لا شيء', one: 'ملف واحد', two: 'ملفان', few: '{count} ملفات', many: '{count} ملفًا', other: '{count} ملف' } },
  });
  assert.strictEqual(presetLabel('merge', other), 'دمج');
  assert.strictEqual(presetLabel({ pdfPages: { first: 3, last: 3 } }, other), `الصفحة ${new Intl.NumberFormat('ar').format(3)}`);
  assert.strictEqual(presetLabel('pdfOptimize', other), 'Optimize PDF');
  assert.strictEqual(other('queue.kept', { count: 2 }), 'ملفان');
});
