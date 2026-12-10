import { assert, test } from 'vitest';
import type { FileDetail, SubtitleTrack } from '../convert/inspection';
import { presetLabel } from '../convert/job';
import { ar } from '../i18n/ar';
import { createI18n, say } from '../i18n/i18n';
import { t } from '../testing/english';
import { burnBlocker, burnPreset, codePageName, saveBlocker, subtitleVideos, trackNote, trackText } from './model';

const base = { codecTag: null, language: null, title: null, default: false, forced: false };
const movText: SubtitleTrack = { ...base, index: 2, codec: 'mov_text', kind: 'text', format: 'srt', converted: true };
const wvtt: SubtitleTrack = { ...base, index: 3, codec: null, codecTag: 'wvtt', kind: 'unreadable' };
const unknown: SubtitleTrack = { ...base, index: 4, codec: 'eia_608', language: 'eng', kind: 'unreadable' };

const media = (hasVideo: boolean, subtitles: SubtitleTrack[]): FileDetail => ({
  summary: { container: 'mov', durationSeconds: 1, hasVideo, audio: [], subtitles },
});

test('every read video is offered, by its place, with its tracks', () => {
  const details = [media(true, [movText]), undefined, { error: 'Damaged.' }, media(false, [movText]), media(true, []), media(true, [wvtt])];
  assert.deepEqual(
    subtitleVideos(details).map((video) => [video.item, video.tracks.length]),
    [[0, 1], [4, 0], [5, 1]],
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
  assert.strictEqual(presetLabel({ extractSubtitles: 2 }, t), 'Save subtitles as text');
  const arabic = createI18n('ar', ar).t;
  assert.strictEqual(presetLabel({ extractSubtitles: 2 }, arabic), 'حفظ الترجمة كنص');
  const forced = { ...movText, forced: true, language: 'ara' };
  // The details, written partly in Latin letters, keep their own direction in the line.
  const [open, close] = [String.fromCharCode(0x2068), String.fromCharCode(0x2069)];
  assert.strictEqual(trackText(forced, 1, arabic), `1. ${open}ara · نص MP4 · إجباري${close}`);
});

test('a burn-in takes a track or a file, with the video settings', () => {
  assert.deepEqual(burnPreset('balanced', 'original', 3, 1256), { video: 'balanced', burn: { track: 3 } });
  assert.deepEqual(burnPreset('smaller', '480p', 'file', 1256), {
    video: 'smaller',
    maxSize: '480p',
    burn: { file: { codePage: 1256 } },
  });
  assert.strictEqual(say(burnBlocker('file', null)!, t), 'Choose a subtitle file to burn in.');
  assert.strictEqual(burnBlocker('file', { id: 1, name: 'a.srt', needsCodePage: false }), null);
  assert.strictEqual(say(burnBlocker(wvtt, null)!, t), 'Convertit cannot read this track, so it cannot be burned in.');
  assert.strictEqual(burnBlocker(movText, null), null);
  assert.strictEqual(say(saveBlocker('file')!, t), 'Only a track of the video can be saved as text.');
});

test('code pages are named by their language, and Windows’ own is marked', () => {
  assert.strictEqual(codePageName(1256, 1252, t), 'Windows-1256 (Arabic)');
  assert.strictEqual(codePageName(1252, 1252, t), "Windows-1252 (Western European), this computer's");
  assert.strictEqual(codePageName(932, 932, t), "Windows-932, this computer's");
  const arabic = createI18n('ar', ar).t;
  assert.include(codePageName(1256, 1256, arabic), 'ترميز هذا الحاسوب');
});

test('a burn-in is named in the history by its video settings', () => {
  assert.strictEqual(
    presetLabel({ video: 'smaller', maxSize: '720p', burn: { track: 2 } }, t),
    'MP4, smaller file, up to 720p, subtitles burned in',
  );
  assert.strictEqual(presetLabel({ video: 'balanced' }, t), 'MP4, balanced');
});
