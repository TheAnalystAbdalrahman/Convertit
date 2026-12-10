// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, assert, beforeEach, test, vi } from 'vitest';
import { axeProblems } from '../testing/axe';
import type { FileDetail, SubtitleTrack } from '../convert/inspection';
import type { ConvertEvent } from '../convert/job';

const invoke = vi.fn();
let sent: ((event: ConvertEvent) => void) | null = null;
vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => invoke(...args),
  Channel: class {
    constructor(handler: (event: ConvertEvent) => void) {
      sent = handler;
    }
  },
}));

const { SubtitlesPanel } = await import('./SubtitlesPanel');

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  invoke.mockReset();
  invoke.mockResolvedValue(undefined);
  sent = null;
});

afterEach(async () => {
  try {
    assert.deepEqual(await axeProblems(container), []);
  } finally {
    act(() => root.unmount());
    container.remove();
  }
});

const base = { codecTag: null, language: null, title: null, default: false, forced: false };
const srt: SubtitleTrack = { ...base, index: 2, codec: 'subrip', language: 'ara', default: true, kind: 'text', format: 'srt', converted: false };
const signs: SubtitleTrack = { ...base, index: 3, codec: 'ass', title: 'Signs', forced: true, kind: 'text', format: 'ass', converted: false };
const pgs: SubtitleTrack = { ...base, index: 4, codec: 'hdmv_pgs_subtitle', kind: 'picture' };

const video = (subtitles: SubtitleTrack[]): FileDetail => ({
  summary: { container: 'matroska,webm', durationSeconds: 3, hasVideo: true, audio: [], subtitles },
});
const song: FileDetail = {
  summary: { container: 'mov', durationSeconds: 3, hasVideo: false, audio: [], subtitles: [] },
};

const button = (label: string) => [...container.querySelectorAll('button')].find((item) => item.textContent === label);
const radios = () => [...container.querySelectorAll<HTMLInputElement>('input[type="radio"]')];
const status = () => container.querySelector('.job-status')?.textContent;
const send = (event: ConvertEvent) => act(() => sent!(event));

function render(props: { names?: string[]; details?: (FileDetail | undefined)[]; selection?: number; onEnded?: () => void } = {}) {
  act(() =>
    root.render(
      <SubtitlesPanel
        desktop
        selection={props.selection ?? 1}
        generation={7}
        names={props.names ?? ['film.mkv']}
        details={props.details ?? [video([srt, signs, pgs])]}
        onEnded={props.onEnded}
      />,
    ),
  );
}

test('shows nothing without a chosen video that has subtitle tracks', () => {
  render({ names: ['song.m4a', 'clip.mp4'], details: [song, video([])] });
  assert.equal(container.textContent, '');
});

test('lists each track with its language, format and marks, the first one chosen', () => {
  render();
  const labels = [...container.querySelectorAll('.subtitle-tracks label')].map((item) => item.textContent);
  assert.deepEqual(labels, [
    '1. ara · SRT · Default',
    '2. ASS · Forced · Signs',
    '3. PGS' + 'Pictures, not text, so it cannot be saved as text.',
  ]);
  assert.deepEqual(radios().map((item) => item.checked), [true, false, false]);
});

test('saves the chosen text track, and reports how it ended', async () => {
  const ended = vi.fn();
  render({ onEnded: ended });
  act(() => radios()[1].click());
  invoke.mockResolvedValueOnce(11);
  await act(async () => button('Save as text')!.click());
  const [command, args] = invoke.mock.calls[0];
  assert.equal(command, 'start_subtitles');
  assert.deepInclude(args, { generation: 7, item: 0, preset: { extractSubtitles: 3 }, subtitleFile: null });
  assert.equal(status(), 'Reading film.mkv…');
  assert.ok(button('Cancel'));

  send({ kind: 'finished', name: 'film.ass' });
  assert.equal(status(), 'Saved film.ass next to the original.');
  assert.equal(ended.mock.calls.length, 1);
  invoke.mockClear();
  await act(async () => button('Show in folder')!.click());
  assert.deepEqual(invoke.mock.calls[0], ['show_conversion_output', { job: 11 }]);
});

test('a picture track cannot be saved, and says why', () => {
  render();
  act(() => radios()[2].click());
  assert.ok(button('Save as text')!.disabled);
  assert.include(container.textContent, 'This track is made of pictures, so it cannot be saved as text.');
});

test('a refused start shows Rust’s reason', async () => {
  render();
  invoke.mockRejectedValueOnce('Subtitles are only available in the main window.');
  await act(async () => button('Save as text')!.click());
  assert.equal(status(), 'Subtitles are only available in the main window.');
  assert.ok(button('Save as text'));
});

test('cancel names the running job', async () => {
  render();
  invoke.mockResolvedValueOnce(5);
  await act(async () => button('Save as text')!.click());
  invoke.mockResolvedValueOnce(true);
  await act(async () => button('Cancel')!.click());
  assert.deepEqual(invoke.mock.calls[1], ['cancel_conversion', { job: 5 }]);
  send({ kind: 'cancelled', cleaned: true });
  assert.equal(status(), 'Conversion cancelled. No output was kept.');
});

test('with several videos, the tracks are those of the video chosen', () => {
  render({ names: ['a.mkv', 'song.m4a', 'b.mkv'], details: [video([srt]), song, video([pgs, signs])] });
  const select = container.querySelector('select')!;
  assert.deepEqual([...select.options].map((option) => option.textContent), ['a.mkv', 'b.mkv']);
  act(() => {
    select.value = '2';
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
  assert.equal(radios().length, 2);
  // The first track of the new video is chosen: a picture track, which cannot be saved.
  assert.ok(button('Save as text')!.disabled);
});

test('a job keeps its ending and Show in folder when other files are chosen while it runs', async () => {
  render();
  invoke.mockResolvedValueOnce(8);
  await act(async () => button('Save as text')!.click());
  // Other files are chosen; their details are not read yet.
  render({ selection: 2, names: ['notes.txt'], details: [undefined] });
  assert.ok(button('Cancel'));
  send({ kind: 'finished', name: 'film.ar.srt' });
  assert.equal(status(), 'Saved film.ar.srt next to the original.');
  assert.isUndefined(button('Save as text'));
  invoke.mockClear();
  await act(async () => button('Show in folder')!.click());
  assert.deepEqual(invoke.mock.calls[0], ['show_conversion_output', { job: 8 }]);
  // The next selection without a video hides it.
  render({ selection: 3, names: ['notes.txt'], details: [undefined] });
  assert.equal(container.textContent, '');
});
