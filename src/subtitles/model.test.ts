import { assert, test } from 'vitest';
import type { FileDetail, SubtitleTrack } from '../convert/inspection';
import { presetLabel } from '../convert/job';
import { ar } from '../i18n/ar';
import { createI18n, say } from '../i18n/i18n';
import { t } from '../testing/english';
import { saveBlocker, subtitleVideos, trackNote, trackText } from './model';

const base = { codecTag: null, language: null, title: null, default: false, forced: false };
const movText: SubtitleTrack = { ...base, index: 2, codec: 'mov_text', kind: 'text', format: 'srt', converted: true };
const wvtt: SubtitleTrack = { ...base, index: 3, codec: null, codecTag: 'wvtt', kind: 'unreadable' };
const unknown: SubtitleTrack = { ...base, index: 4, codec: 'eia_608', language: 'eng', kind: 'unreadable' };

const media = (hasVideo: boolean, subtitles: SubtitleTrack[]): FileDetail => ({
  summary: { container: 'mov', durationSeconds: 1, hasVideo, audio: [], subtitles },
});

test('only read videos with subtitle tracks are offered, by their place', () => {
  const details = [media(true, [movText]), undefined, { error: 'Damaged.' }, media(false, [movText]), media(true, []), media(true, [wvtt])];
  assert.deepEqual(
    subtitleVideos(details).map((video) => [video.item, video.tracks.length]),
    [[0, 1], [5, 1]],
  );
});

test('tracks read by their format, and say what cannot be done with them', () => {
  assert.strictEqual(trackText(movText, 1, t), '1. MP4 text');
  assert.strictEqual(trackText(wvtt, 2, t), '2. wvtt');
  assert.strictEqual(trackText(unknown, 3, t), '3. eng · EIA_608');
  assert.strictEqual(say(trackNote(movText)!, t), 'Saved as SRT, without its styling.');
  assert.strictEqual(say(trackNote(wvtt)!, t), 'Convertit cannot read this format.');
  assert.strictEqual(say(saveBlocker(wvtt)!, t), 'Convertit cannot read this track.');
  assert.strictEqual(say(saveBlocker(undefined)!, t), 'Choose a subtitle track.');
  assert.strictEqual(saveBlocker(movText), null);
});

test('a saved track is named in the history, in English and Arabic', () => {
  assert.strictEqual(presetLabel({ extractSubtitles: 2 }, t), 'Subtitles saved as text');
  const arabic = createI18n('ar', ar).t;
  assert.strictEqual(presetLabel({ extractSubtitles: 2 }, arabic), 'حفظ الترجمة كنص');
  const forced = { ...movText, forced: true, language: 'ara' };
  // The details, written partly in Latin letters, keep their own direction in the line.
  const [open, close] = [String.fromCharCode(0x2068), String.fromCharCode(0x2069)];
  assert.strictEqual(trackText(forced, 1, arabic), `1. ${open}ara · نص MP4 · إجباري${close}`);
});
