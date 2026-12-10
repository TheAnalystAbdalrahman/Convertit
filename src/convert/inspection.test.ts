import { assert, test } from 'vitest';
import {
  channelLabel,
  describe,
  describeDetail,
  describeImage,
  describePdf,
  detailOf,
  formatDuration,
  inspectionSummary,
} from './inspection';
import { createI18n, say } from '../i18n/i18n';
import { ar } from '../i18n/ar';
import { t } from '../testing/english';

test('durations read as m:ss or h:mm:ss', () => {
  assert.strictEqual(formatDuration(1, t), '0:01');
  assert.strictEqual(formatDuration(61.6, t), '1:02');
  assert.strictEqual(formatDuration(3723, t), '1:02:03');
  assert.strictEqual(formatDuration(null, t), 'unknown length');
  assert.strictEqual(formatDuration(Number.NaN, t), 'unknown length');
});

test('channel counts get familiar names', () => {
  assert.strictEqual(channelLabel(1, t), 'mono');
  assert.strictEqual(channelLabel(2, t), 'stereo');
  assert.strictEqual(channelLabel(6, t), '5.1');
  assert.strictEqual(channelLabel(3, t), '3 channels');
  assert.strictEqual(channelLabel(null, t), null);
});

test('summaries list every audio track in order', () => {
  assert.strictEqual(
    describe({
      container: 'mov',
      durationSeconds: 1,
      hasVideo: true,
      subtitles: [],
      audio: [
        { index: 1, codec: 'aac', channels: 2, language: null },
        { index: 3, codec: 'aac', channels: 2, language: null },
      ],
    }, t),
    'MOV · 0:01 · video · 2 audio tracks: 1. AAC stereo, 2. AAC stereo',
  );
  assert.strictEqual(
    describe({
      container: 'mov',
      durationSeconds: 1,
      hasVideo: false,
      subtitles: [],
      audio: [{ index: 0, codec: 'aac', channels: 1, language: 'eng' }],
    }, t),
    'MOV · 0:01 · 1 audio track: AAC mono eng',
  );
  assert.strictEqual(
    describe({ container: 'mov', durationSeconds: null, hasVideo: true, audio: [], subtitles: [] }, t),
    'MOV · unknown length · video · no audio',
  );
});

test('summaries count subtitle tracks, in English and Arabic', () => {
  const track = { codec: 'subrip', codecTag: null, language: null, title: null, default: false, forced: false };
  const film = (count: number) => ({
    container: 'matroska',
    durationSeconds: 61,
    hasVideo: true,
    audio: [],
    subtitles: Array.from({ length: count }, (_, index) => ({
      ...track,
      index,
      kind: 'text' as const,
      format: 'srt' as const,
      converted: false,
    })),
  });
  assert.strictEqual(describe(film(1), t), 'MATROSKA · 1:01 · video · no audio · 1 subtitle track');
  assert.strictEqual(describe(film(3), t), 'MATROSKA · 1:01 · video · no audio · 3 subtitle tracks');
  assert.strictEqual(describe(film(0), t), 'MATROSKA · 1:01 · video · no audio');
  const arabic = createI18n('ar', ar).t;
  const counted = (count: number) => describe(film(count), arabic).split(' · ').at(-1);
  assert.strictEqual(counted(1), 'مسار ترجمة واحد');
  assert.strictEqual(counted(2), 'مسارا ترجمة');
  // Counts are written in the language's own digits, as the page shows them.
  const digits = new Intl.NumberFormat('ar');
  assert.strictEqual(counted(3), `${digits.format(3)} مسارات ترجمة`);
  assert.strictEqual(counted(11), `${digits.format(11)} مسار ترجمة`);
});

test('images read as their type and shown size, and updates become details', () => {
  const image = { format: 'webp', width: 1200, height: 800 } as const;
  assert.strictEqual(describeImage(image, t), 'WebP · 1200 × 800');
  assert.deepEqual(detailOf({ summary: null, image, error: null }), { image });
  assert.deepEqual(detailOf({ summary: null, image: null, error: 'Damaged.' }), { error: 'Damaged.' });
  const silent = detailOf({ summary: null, error: null });
  assert.deepEqual(silent, { error: { key: 'inspect.unreadable' } });
  assert.strictEqual(describeDetail(silent, t), 'This file could not be read.');
  assert.strictEqual(describeDetail({ image }, t), 'WebP · 1200 × 800');
  assert.strictEqual(describeDetail({ error: 'Damaged.' }, t), 'Damaged.');
  // HEIC and AVIF are read, though not written.
  assert.strictEqual(describeImage({ format: 'heic', width: 3024, height: 4032 }, t), 'HEIC · 3024 × 4032');
  assert.strictEqual(describeImage({ format: 'avif', width: 64, height: 48 }, t), 'AVIF · 64 × 48');
});

test('PDFs read as their page count, noting a repair', () => {
  const pdf = { pages: 20_000, repaired: false };
  assert.deepEqual(detailOf({ summary: null, image: null, pdf, error: null }), { pdf });
  assert.strictEqual(describeDetail({ pdf }, t), 'PDF · 20,000 pages');
  assert.strictEqual(describePdf({ pages: 1, repaired: false }, t), 'PDF · 1 page');
  assert.strictEqual(describePdf({ pages: 2, repaired: true }, t), 'PDF · 2 pages · damaged, but readable');
});

test('the summary after reading says how many files failed, and never calls none ready', () => {
  const summary = (count: number, failed: number) => say(inspectionSummary(count, failed), t);
  assert.strictEqual(summary(3, 0), 'Read 3 files.');
  assert.strictEqual(summary(1, 0), 'Read 1 file.');
  assert.strictEqual(summary(3, 1), 'Read 3 files. 1 could not be read; the others are ready.');
  assert.strictEqual(summary(1000, 1000), 'None of the 1,000 files could be read.');
  assert.strictEqual(summary(1, 1), 'The file could not be read.');
  // The summary is kept as a message, so it reads in the language shown now.
  const { t: arabic } = createI18n('ar', { inspect: { oneUnreadable: 'تعذّرت قراءة الملف.' } });
  assert.strictEqual(say(inspectionSummary(1, 1), arabic), 'تعذّرت قراءة الملف.');
});
