import { assert, test } from 'vitest';
import type { FileDetail } from './inspection';
import { advance, blocker, clock, endingText, type JobState, presetLabel, runningText } from './job';
import { batchStatus, type Row, rowStatus } from './queue';
import { ar } from '../i18n/ar';
import { createI18n, isolate, say } from '../i18n/i18n';
import { t } from '../testing/english';

/** Why `blocker` holds the file back, in English. */
const block = (...args: Parameters<typeof blocker>) => {
  const reason = blocker(...args);
  return reason === null ? null : say(reason, t);
};

/** An ended job's line, in English. */
const endText = (state: JobState) => (state.stage === 'ended' ? endingText(state.ending, t) : null);

const file = (audio: { index: number; codec: string | null }[]): FileDetail => ({
  summary: {
    container: 'mov',
    durationSeconds: 60,
    hasVideo: true,
    subtitles: [],
    audio: audio.map((track) => ({ ...track, channels: 2, language: null })),
  },
});

test('blockers explain why a file cannot be converted yet', () => {
  assert.strictEqual(block(undefined, 'mp3', null), 'Wait until this file has been read.');
  assert.strictEqual(block({ error: 'Not media.' }, 'mp3', null), 'Not media.');
  assert.strictEqual(block(file([]), 'mp3', null), 'This file has no audio track to convert.');
  assert.strictEqual(block(file([{ index: 1, codec: 'aac' }]), 'mp3', null), null);
  assert.strictEqual(block(file([{ index: 1, codec: 'aac' }]), 'm4aCopy', 1), null);
  assert.match(
    block(file([{ index: 1, codec: 'aac' }, { index: 2, codec: 'opus' }]), 'm4aCopy', 2) ?? '',
    /OPUS, not AAC.*Choose MP3/,
  );
  // An unknown track falls back to the first one.
  assert.strictEqual(block(file([{ index: 1, codec: 'aac' }]), 'm4aCopy', 9), null);
});

test('videos take the video presets, which name no track', () => {
  const balanced = { video: 'balanced' } as const;
  const capped = { video: 'smaller', maxSize: '720p' } as const;
  assert.strictEqual(block(file([{ index: 1, codec: 'aac' }]), balanced, null), null);
  assert.strictEqual(block(file([]), capped, null), null, 'a silent video converts');
  const song: FileDetail = {
    summary: { container: 'mp3', durationSeconds: 60, hasVideo: false, audio: [], subtitles: [] },
  };
  assert.strictEqual(block(song, balanced, null), 'This file has no video. Choose an audio format.');
  const picture: FileDetail = { image: { format: 'png', width: 4, height: 3 } };
  assert.strictEqual(block(picture, balanced, null), 'This is an image. Choose JPEG, PNG or WebP.');
  assert.strictEqual(presetLabel(balanced, t), 'MP4, balanced');
  assert.strictEqual(presetLabel(capped, t), 'MP4, smaller file, up to 720p');
});

test('events move a job from start to one ending', () => {
  let state: JobState = { stage: 'starting', name: 'a.mp4', fraction: null };
  assert.strictEqual(runningText(state, t), 'Reading a.mp4…');
  // A retried merge reports merging where a conversion reports its track.
  assert.deepEqual(advance(state, { kind: 'merging' }), { stage: 'converting', name: 'a.mp4', fraction: null });
  state = advance(state, { kind: 'started', track: 1 });
  state = advance(state, { kind: 'progress', outSeconds: 3, fraction: 0.425, done: false });
  assert.strictEqual(runningText(state, t), 'Converting a.mp4: 43%');
  state = advance(state, { kind: 'progress', outSeconds: null, fraction: null, done: false });
  assert.strictEqual(runningText(state, t), 'Converting a.mp4…');
  state = advance(state, { kind: 'validating' });
  assert.strictEqual(runningText(state, t), 'Checking the result for a.mp4…');
  state = advance(state, { kind: 'finished', name: 'a.mp3' });
  assert.deepEqual(state, {
    stage: 'ended',
    name: 'a.mp4',
    ok: true,
    saved: 'a.mp3',
    ending: { kind: 'finished', name: 'a.mp3' },
  });
  assert.strictEqual(endText(state), 'Saved a.mp3 next to the original.');
  // Nothing moves an ended job.
  assert.strictEqual(advance(state, { kind: 'validating' }), state);
});

test('cancelled and failed endings say whether cleanup worked', () => {
  const running: JobState = { stage: 'converting', name: 'a.mp4', fraction: 0.5 };
  const cancelled = advance(running, { kind: 'cancelled', cleaned: true });
  assert.strictEqual(endText(cancelled), 'Conversion cancelled. No output was kept.');
  const leftover = advance(running, { kind: 'failed', message: 'Disk full.', cleaned: false });
  assert.strictEqual(
    endText(leftover),
    'Disk full. A temporary file could not be removed.',
  );
});

test('an optimized PDF runs like a conversion, and one left as it is ends without a file', () => {
  const starting: JobState = { stage: 'starting', name: 'a.pdf', fraction: null };
  const running = advance(starting, { kind: 'optimizing' });
  assert.deepEqual(running, { stage: 'converting', name: 'a.pdf', fraction: null });
  const noSaving = 'Optimizing would not make this PDF smaller (1 KB before, 2 KB after), so it was left as it is.';
  const kept = advance(running, { kind: 'skipped', message: noSaving, cleaned: true });
  assert.deepEqual(kept, {
    stage: 'ended',
    name: 'a.pdf',
    ok: true,
    saved: null,
    ending: { kind: 'skipped', message: noSaving, cleaned: true },
  });
  assert.strictEqual(endText(kept), noSaving);
  const leftover = advance(running, { kind: 'skipped', message: 'No saving.', cleaned: false });
  assert.strictEqual(endText(leftover), 'No saving. A temporary file could not be removed.');
  const smaller = advance(running, { kind: 'finished', name: 'a optimized.pdf', sizes: { before: 2048, after: 1024 } });
  assert.strictEqual(smaller.stage === 'ended' && smaller.saved, 'a optimized.pdf');
});

test('Keep original takes any audio, and its ending says when it converted', () => {
  const ac3 = file([{ index: 1, codec: 'ac3' }]);
  assert.strictEqual(block(ac3, 'original', 1), null);
  const running: JobState = { stage: 'validating', name: 'film.mp4', fraction: 1 };
  const note = 'AC-3 audio cannot be kept as it is in a file Convertit writes, so it was converted to MP3.';
  const ended = advance(running, { kind: 'finished', name: 'film.mp3', larger: false, note });
  assert.strictEqual(endText(ended), `Saved film.mp3 next to the original. ${note}`);
  const both = advance(running, { kind: 'finished', name: 'film.mp3', larger: true, note });
  assert.strictEqual(
    endText(both),
    `Saved film.mp3 next to the original. It is larger than the original. ${note}`,
  );
});

test('the smaller presets take any audio, and a larger result says so', () => {
  const opus = file([{ index: 1, codec: 'opus' }]);
  assert.strictEqual(block(opus, 'mp3Small', 1), null);
  assert.strictEqual(block(opus, 'm4aSmall', 1), null);
  assert.strictEqual(block(opus, 'wav', 1), null);
  assert.strictEqual(block(opus, 'flac', 1), null);
  assert.match(block(opus, 'm4aCopy', 1) ?? '', /not AAC/);
  const running: JobState = { stage: 'validating', name: 'a.m4a', fraction: 1 };
  const ended = advance(running, { kind: 'finished', name: 'a.mp3', larger: true });
  assert.strictEqual(
    endText(ended),
    'Saved a.mp3 next to the original. It is larger than the original.',
  );
});

test('images take image formats, and media files take audio formats', () => {
  const picture: FileDetail = { image: { format: 'png', width: 4, height: 3 } };
  const webp = { format: 'webp', quality: 'small' } as const;
  assert.strictEqual(block(picture, webp, null), null);
  assert.strictEqual(block(picture, 'mp3', null), 'This is an image. Choose JPEG, PNG or WebP.');
  assert.strictEqual(
    block(file([{ index: 1, codec: 'aac' }]), webp, 1),
    'This is not an image. Choose an audio or video format.',
  );
  assert.strictEqual(block(undefined, webp, null), 'Wait until this file has been read.');
  assert.strictEqual(block({ error: 'Damaged.' }, webp, null), 'Damaged.');
  const pdf: FileDetail = { pdf: { pages: 3, repaired: false } };
  for (const preset of [webp, 'mp3'] as const) {
    assert.strictEqual(block(pdf, preset, null), 'This is a PDF. Convert works with audio, video and image files.');
  }
  assert.strictEqual(presetLabel('m4aSmall', t), 'M4A, 128 kbit/s');
  assert.strictEqual(presetLabel('wav', t), 'WAV');
  assert.strictEqual(presetLabel('original', t), 'Keep original');
  assert.strictEqual(presetLabel('m4aCopy', t), 'M4A, original quality');
  assert.strictEqual(presetLabel('flac', t), 'FLAC');
  assert.strictEqual(presetLabel(webp, t), 'WebP, small size');
  assert.strictEqual(presetLabel('merge', t), 'Merge');
  assert.strictEqual(presetLabel({ photosPdf: 1_000_000 }, t), 'Photos to PDF, up to 1 MB');
  assert.strictEqual(presetLabel({ photosPdf: 500_000 }, t), 'Photos to PDF, up to 500 KB');
  const arabic = presetLabel({ photosPdf: 2_500_000 }, createI18n('ar', ar).t);
  assert.strictEqual(arabic.replace(/[\u2066-\u2069]/g, ''), 'صور إلى PDF، بحد أقصى 2.5 MB');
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
  assert.strictEqual(presetLabel({ pdfPages: { first: 1000, last: 1005 } }, t), 'Pages 1000-1005');
  assert.strictEqual(presetLabel({ pdfEdit: { rotate: 270 } }, t), 'Rotate pages 270°');
  assert.strictEqual(presetLabel({ pdfEdit: 'delete' }, t), 'Delete pages');
  assert.strictEqual(presetLabel({ pdfEdit: 'extract' }, t), 'Extract pages');
  assert.strictEqual(presetLabel({ metadata: 'location' }, t), 'Remove location');
  assert.strictEqual(presetLabel({ metadata: 'all' }, t), 'Remove personal data');
  assert.strictEqual(
    presetLabel({ pdfProtect: { print: true, copy: false, edit: false } }, t),
    'Protect with a password',
  );
  assert.strictEqual(presetLabel('pdfUnlock', t), 'Remove the password');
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

test("the model's text comes from the chosen language, and falls back to English", () => {
  const { t: other } = createI18n('ar', {
    preset: { merge: 'دمج', page: 'الصفحة {first}' },
    queue: { kept: { zero: 'لا شيء', one: 'ملف واحد', two: 'ملفان', few: '{count} ملفات', many: '{count} ملفًا', other: '{count} ملف' } },
  });
  assert.strictEqual(presetLabel('merge', other), 'دمج');
  // Page numbers in a range are written as typed, as the range fields show them.
  assert.strictEqual(presetLabel({ pdfPages: { first: 3, last: 3 } }, other), 'الصفحة 3');
  assert.strictEqual(presetLabel('pdfOptimize', other), 'Optimize PDF');
  // Two files left as they were take the Arabic dual, through the queue's own summary.
  const keptRow: Row = {
    name: 'a.pdf',
    item: 0,
    state: advance({ stage: 'validating', name: 'a.pdf', fraction: 1 }, { kind: 'skipped', message: 'No saving.', cleaned: true }),
    outcome: 'kept',
  };
  const { t: arabic } = createI18n('ar', {
    queue: { converted: { other: '{count} محوّل' }, kept: { two: 'ملفان', other: '{count} ملف' }, separator: '، ' },
  });
  const zero = new Intl.NumberFormat('ar').format(0);
  assert.strictEqual(batchStatus([keptRow, { ...keptRow, item: 1 }], true, arabic), `Done: ${zero} محوّل، ملفان.`);
});

test('state keeps no text, so it reads in whichever language shows it', () => {
  const { t: arabic } = createI18n('ar', {
    job: { cancelled: 'أُلغي التحويل.', notRead: 'انتظر قراءة هذا الملف.' },
    queue: { skipped: 'تُخطّي: {reason}' },
  });
  const running: JobState = { stage: 'converting', name: 'a.mp4', fraction: 0.5 };
  const cancelled: Row = { name: 'a.mp4', item: 0, state: advance(running, { kind: 'cancelled', cleaned: true }), outcome: 'cancelled' };
  assert.strictEqual(rowStatus(cancelled, t), 'Conversion cancelled. No output was kept.');
  assert.strictEqual(rowStatus(cancelled, arabic), 'أُلغي التحويل.');
  const reason = blocker(undefined, 'mp3', null);
  assert.ok(reason !== null);
  const skipped: Row = { name: 'b.mp4', item: null, state: { stage: 'skipped', reason }, outcome: null };
  assert.strictEqual(rowStatus(skipped, t), 'Skipped: Wait until this file has been read.');
  assert.strictEqual(rowStatus(skipped, arabic), 'تُخطّي: انتظر قراءة هذا الملف.');
  // Rust's own words stay as they are, kept in their own direction inside the Arabic.
  const damaged: Row = { ...skipped, state: { stage: 'skipped', reason: 'Damaged.' } };
  assert.strictEqual(rowStatus(damaged, arabic), `تُخطّي: ${isolate('Damaged.')}`);
});
