import { assert, test } from 'vitest';
import { channelLabel, describe, formatDuration } from './inspection';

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
