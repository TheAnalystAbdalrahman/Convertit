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

test('durations read as m:ss or h:mm:ss', () => {
  assert.strictEqual(formatDuration(1), '0:01');
  assert.strictEqual(formatDuration(61.6), '1:02');
  assert.strictEqual(formatDuration(3723), '1:02:03');
  assert.strictEqual(formatDuration(null), 'unknown length');
  assert.strictEqual(formatDuration(Number.NaN), 'unknown length');
});

test('channel counts get familiar names', () => {
  assert.strictEqual(channelLabel(1), 'mono');
  assert.strictEqual(channelLabel(2), 'stereo');
  assert.strictEqual(channelLabel(6), '5.1');
  assert.strictEqual(channelLabel(3), '3 channels');
  assert.strictEqual(channelLabel(null), null);
});

test('summaries list every audio track in order', () => {
  assert.strictEqual(
    describe({
      container: 'mov',
      durationSeconds: 1,
      hasVideo: true,
      audio: [
        { index: 1, codec: 'aac', channels: 2, language: null },
        { index: 3, codec: 'aac', channels: 2, language: null },
      ],
    }),
    'MOV · 0:01 · video · 2 audio tracks: 1. AAC stereo, 2. AAC stereo',
  );
  assert.strictEqual(
    describe({
      container: 'mov',
      durationSeconds: 1,
      hasVideo: false,
      audio: [{ index: 0, codec: 'aac', channels: 1, language: 'eng' }],
    }),
    'MOV · 0:01 · 1 audio track: AAC mono eng',
  );
  assert.strictEqual(
    describe({ container: 'mov', durationSeconds: null, hasVideo: true, audio: [] }),
    'MOV · unknown length · video · no audio',
  );
});

test('images read as their type and shown size, and updates become details', () => {
  const image = { format: 'webp', width: 1200, height: 800 } as const;
  assert.strictEqual(describeImage(image), 'WebP · 1200 × 800');
  assert.deepEqual(detailOf({ summary: null, image, error: null }), { image });
  assert.deepEqual(detailOf({ summary: null, image: null, error: 'Damaged.' }), { error: 'Damaged.' });
  assert.deepEqual(detailOf({ summary: null, error: null }), { error: 'This file could not be read.' });
  assert.strictEqual(describeDetail({ image }), 'WebP · 1200 × 800');
  assert.strictEqual(describeDetail({ error: 'Damaged.' }), 'Damaged.');
});

test('PDFs read as their page count, noting a repair', () => {
  const pdf = { pages: 20_000, repaired: false };
  assert.deepEqual(detailOf({ summary: null, image: null, pdf, error: null }), { pdf });
  assert.strictEqual(describeDetail({ pdf }), 'PDF · 20,000 pages');
  assert.strictEqual(describePdf({ pages: 1, repaired: false }), 'PDF · 1 page');
  assert.strictEqual(describePdf({ pages: 2, repaired: true }), 'PDF · 2 pages · damaged, but readable');
});

test('the summary after reading says how many files failed, and never calls none ready', () => {
  assert.strictEqual(inspectionSummary(3, 0), 'Read 3 files.');
  assert.strictEqual(inspectionSummary(1, 0), 'Read 1 file.');
  assert.strictEqual(inspectionSummary(3, 1), 'Read 3 files. 1 could not be read; the others are ready.');
  assert.strictEqual(inspectionSummary(1000, 1000), 'None of the 1000 files could be read.');
  assert.strictEqual(inspectionSummary(1, 1), 'The file could not be read.');
});
