import { assert, test } from 'vitest';
import type { FileDetail } from './inspection';
import { advance, blocker, clock, type JobState, presetLabel, runningText } from './job';

const file = (audio: { index: number; codec: string | null }[]): FileDetail => ({
  summary: {
    container: 'mov',
    durationSeconds: 60,
    hasVideo: true,
    audio: audio.map((track) => ({ ...track, channels: 2, language: null })),
  },
});

test('blockers explain why a file cannot be converted yet', () => {
  assert.strictEqual(blocker(undefined, 'mp3', null), 'Wait until this file has been read.');
  assert.strictEqual(blocker({ error: 'Not media.' }, 'mp3', null), 'Not media.');
  assert.strictEqual(blocker(file([]), 'mp3', null), 'This file has no audio track to convert.');
  assert.strictEqual(blocker(file([{ index: 1, codec: 'aac' }]), 'mp3', null), null);
  assert.strictEqual(blocker(file([{ index: 1, codec: 'aac' }]), 'm4aCopy', 1), null);
  assert.match(
    blocker(file([{ index: 1, codec: 'aac' }, { index: 2, codec: 'opus' }]), 'm4aCopy', 2) ?? '',
    /OPUS, not AAC.*Choose MP3/,
  );
  // An unknown track falls back to the first one.
  assert.strictEqual(blocker(file([{ index: 1, codec: 'aac' }]), 'm4aCopy', 9), null);
});

test('events move a job from start to one ending', () => {
  let state: JobState = { stage: 'starting', name: 'a.mp4', fraction: null };
  assert.strictEqual(runningText(state), 'Reading a.mp4…');
  // A retried merge reports merging where a conversion reports its track.
  assert.deepEqual(advance(state, { kind: 'merging' }), { stage: 'converting', name: 'a.mp4', fraction: null });
  state = advance(state, { kind: 'started', track: 1 });
  state = advance(state, { kind: 'progress', outSeconds: 3, fraction: 0.425, done: false });
  assert.strictEqual(runningText(state), 'Converting a.mp4: 43%');
  state = advance(state, { kind: 'progress', outSeconds: null, fraction: null, done: false });
  assert.strictEqual(runningText(state), 'Converting a.mp4…');
  state = advance(state, { kind: 'validating' });
  assert.strictEqual(runningText(state), 'Checking the result for a.mp4…');
  state = advance(state, { kind: 'finished', name: 'a.mp3' });
  assert.deepEqual(state, {
    stage: 'ended',
    name: 'a.mp4',
    ok: true,
    saved: 'a.mp3',
    message: 'Saved a.mp3 next to the original.',
  });
  // Nothing moves an ended job.
  assert.strictEqual(advance(state, { kind: 'validating' }), state);
});

test('cancelled and failed endings say whether cleanup worked', () => {
  const running: JobState = { stage: 'converting', name: 'a.mp4', fraction: 0.5 };
  const cancelled = advance(running, { kind: 'cancelled', cleaned: true });
  assert.strictEqual(cancelled.stage === 'ended' && cancelled.message, 'Conversion cancelled. No output was kept.');
  const leftover = advance(running, { kind: 'failed', message: 'Disk full.', cleaned: false });
  assert.strictEqual(
    leftover.stage === 'ended' && leftover.message,
    'Disk full. A temporary file could not be removed.',
  );
});

test('an optimized PDF runs like a conversion, and one left as it is ends without a file', () => {
  const starting: JobState = { stage: 'starting', name: 'a.pdf', fraction: null };
  const running = advance(starting, { kind: 'optimizing' });
  assert.deepEqual(running, { stage: 'converting', name: 'a.pdf', fraction: null });
  const noSaving = 'Optimizing would not make this PDF smaller (1 KB before, 2 KB after), so it was left as it is.';
  assert.deepEqual(advance(running, { kind: 'skipped', message: noSaving, cleaned: true }), {
    stage: 'ended',
    name: 'a.pdf',
    ok: true,
    saved: null,
    message: noSaving,
  });
  const leftover = advance(running, { kind: 'skipped', message: 'No saving.', cleaned: false });
  assert.strictEqual(leftover.stage === 'ended' && leftover.message, 'No saving. A temporary file could not be removed.');
  const smaller = advance(running, { kind: 'finished', name: 'a optimized.pdf', sizes: { before: 2048, after: 1024 } });
  assert.strictEqual(smaller.stage === 'ended' && smaller.saved, 'a optimized.pdf');
});

test('Keep original takes any audio, and its ending says when it converted', () => {
  const ac3 = file([{ index: 1, codec: 'ac3' }]);
  assert.strictEqual(blocker(ac3, 'original', 1), null);
  const running: JobState = { stage: 'validating', name: 'film.mp4', fraction: 1 };
  const note = 'AC-3 audio cannot be kept as it is in a file Convertit writes, so it was converted to MP3.';
  const ended = advance(running, { kind: 'finished', name: 'film.mp3', larger: false, note });
  assert.strictEqual(ended.stage === 'ended' && ended.message, `Saved film.mp3 next to the original. ${note}`);
  const both = advance(running, { kind: 'finished', name: 'film.mp3', larger: true, note });
  assert.strictEqual(
    both.stage === 'ended' && both.message,
    `Saved film.mp3 next to the original. It is larger than the original. ${note}`,
  );
});

test('the smaller presets take any audio, and a larger result says so', () => {
  const opus = file([{ index: 1, codec: 'opus' }]);
  assert.strictEqual(blocker(opus, 'mp3Small', 1), null);
  assert.strictEqual(blocker(opus, 'm4aSmall', 1), null);
  assert.strictEqual(blocker(opus, 'wav', 1), null);
  assert.strictEqual(blocker(opus, 'flac', 1), null);
  assert.match(blocker(opus, 'm4aCopy', 1) ?? '', /not AAC/);
  const running: JobState = { stage: 'validating', name: 'a.m4a', fraction: 1 };
  const ended = advance(running, { kind: 'finished', name: 'a.mp3', larger: true });
  assert.strictEqual(
    ended.stage === 'ended' && ended.message,
    'Saved a.mp3 next to the original. It is larger than the original.',
  );
});

test('images take image formats, and media files take audio formats', () => {
  const picture: FileDetail = { image: { format: 'png', width: 4, height: 3 } };
  const webp = { format: 'webp', quality: 'small' } as const;
  assert.strictEqual(blocker(picture, webp, null), null);
  assert.strictEqual(blocker(picture, 'mp3', null), 'This is an image. Choose JPEG, PNG or WebP.');
  assert.strictEqual(
    blocker(file([{ index: 1, codec: 'aac' }]), webp, 1),
    'This is not an image. Choose an audio format.',
  );
  assert.strictEqual(blocker(undefined, webp, null), 'Wait until this file has been read.');
  assert.strictEqual(blocker({ error: 'Damaged.' }, webp, null), 'Damaged.');
  const pdf: FileDetail = { pdf: { pages: 3, repaired: false } };
  for (const preset of [webp, 'mp3'] as const) {
    assert.strictEqual(blocker(pdf, preset, null), 'This is a PDF. Convert works with audio, video and image files.');
  }
  assert.strictEqual(presetLabel('m4aSmall'), 'M4A, 128 kbit/s');
  assert.strictEqual(presetLabel('wav'), 'WAV');
  assert.strictEqual(presetLabel('original'), 'Keep original');
  assert.strictEqual(presetLabel('m4aCopy'), 'M4A, original quality');
  assert.strictEqual(presetLabel('flac'), 'FLAC');
  assert.strictEqual(presetLabel(webp), 'WebP, small size');
  assert.strictEqual(presetLabel('merge'), 'Merge');
  assert.strictEqual(presetLabel('pdfOptimize'), 'Optimize PDF');
  const part = { startMs: 2_500, endMs: 4_500 };
  assert.strictEqual(presetLabel({ part, cut: 'fast' }), 'Split 0:02.5 to 0:04.5, fast');
  assert.strictEqual(
    presetLabel({ part: { startMs: 0, endMs: 3_723_007 }, cut: { accurate: 'mp3Small' } }),
    'Split 0:00 to 1:02:03.007, accurate, MP3, smaller',
  );
  assert.strictEqual(presetLabel({ format: 'jpeg', quality: 'high' }), 'JPEG, high quality');
  assert.strictEqual(presetLabel({ pdfPages: { first: 1, last: 3 } }), 'Pages 1-3');
  assert.strictEqual(presetLabel({ pdfPages: { first: 5, last: 5 } }), 'Page 5');
  assert.strictEqual(presetLabel({ pdfPages: { first: 8, last: null } }), 'Pages 8 to the end');
  assert.strictEqual(presetLabel({ pdfEdit: { rotate: 270 } }), 'Rotate pages 270°');
  assert.strictEqual(presetLabel({ pdfEdit: 'delete' }), 'Delete pages');
  assert.strictEqual(presetLabel({ pdfEdit: 'extract' }), 'Extract pages');
});

test('times read as Rust writes them', () => {
  assert.strictEqual(clock(5_000), '0:05');
  assert.strictEqual(clock(65_250), '1:05.25');
  assert.strictEqual(clock(3_723_007), '1:02:03.007');
});

test('a retried cut reports cutting and keeps going past where it started', () => {
  let state: JobState = { stage: 'starting', name: 'talk.mp4', fraction: null };
  state = advance(state, { kind: 'cutting' });
  assert.deepEqual(state, { stage: 'converting', name: 'talk.mp4', fraction: null });
  state = advance(state, { kind: 'validating' });
  assert.deepEqual(advance(state, { kind: 'cutAt', startMs: 2_000, endMs: 4_550 }), state);
  state = advance(state, { kind: 'finished', name: 'talk 0m02.5s-0m04.5s.mp4' });
  assert.strictEqual(state.stage, 'ended');
});
