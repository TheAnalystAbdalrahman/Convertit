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

/** What each command answers, unless a test says otherwise. */
const answers: Record<string, unknown> = {};

beforeEach(() => {
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  invoke.mockReset();
  for (const key of Object.keys(answers)) delete answers[key];
  answers.subtitle_code_pages = { system: 1252, choices: [1250, 1251, 1252, 1253, 1254, 1255, 1256, 1257, 1258] };
  invoke.mockImplementation((command: string) => Promise.resolve(answers[command]));
  sent = null;
});

/** The arguments of the last call of `command`. */
const callOf = (command: string) => invoke.mock.calls.filter(([name]) => name === command).at(-1)?.[1];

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

test('shows nothing without a chosen video', () => {
  render({ names: ['song.m4a', 'notes.pdf'], details: [song, { pdf: { pages: 2, repaired: false } }] });
  assert.equal(container.textContent, '');
});

test('lists each track with its language, format and marks, the first one chosen', () => {
  render();
  const labels = [...container.querySelectorAll('.subtitle-tracks label')].map((item) => item.textContent);
  assert.deepEqual(labels, [
    '1. ara · SRT · Default',
    '2. ASS · Forced · Signs',
    '3. PGS' + 'Pictures, not text: it can be burned in, but not saved as text.',
    'A subtitle file (SRT, ASS or SSA)',
  ]);
  assert.deepEqual(radios().map((item) => item.checked), [true, false, false, false]);
});

test('saves the chosen text track, and reports how it ended', async () => {
  const ended = vi.fn();
  render({ onEnded: ended });
  act(() => radios()[1].click());
  answers.start_subtitles = 11;
  await act(async () => button('Save as text')!.click());
  assert.deepInclude(callOf('start_subtitles'), { generation: 7, item: 0, preset: { extractSubtitles: 3 }, subtitleFile: null });
  assert.equal(status(), 'Reading film.mkv…');
  assert.ok(button('Cancel'));

  send({ kind: 'finished', name: 'film.ass' });
  assert.equal(status(), 'Saved film.ass next to the original.');
  assert.equal(ended.mock.calls.length, 1);
  await act(async () => button('Show in folder')!.click());
  assert.deepEqual(callOf('show_conversion_output'), { job: 11 });
});

test('a picture track cannot be saved, and says why', () => {
  render();
  act(() => radios()[2].click());
  assert.ok(button('Save as text')!.disabled);
  assert.include(container.textContent, 'This track is made of pictures, so it cannot be saved as text.');
});

test('a refused start shows Rust’s reason', async () => {
  render();
  invoke.mockImplementation((command: string) =>
    command === 'start_subtitles'
      ? Promise.reject('Subtitles are only available in the main window.')
      : Promise.resolve(answers[command]),
  );
  await act(async () => button('Save as text')!.click());
  assert.equal(status(), 'Subtitles are only available in the main window.');
  assert.ok(button('Save as text'));
});

test('cancel names the running job', async () => {
  render();
  answers.start_subtitles = 5;
  await act(async () => button('Save as text')!.click());
  answers.cancel_conversion = true;
  await act(async () => button('Cancel')!.click());
  assert.deepEqual(callOf('cancel_conversion'), { job: 5 });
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
  assert.equal(radios().length, 3);
  // The first track of the new video is chosen: a picture track, which can only be burned in.
  assert.ok(button('Save as text')!.disabled);
  assert.notOk(button('Burn in')!.disabled);
});

test('burns the chosen track in with the video settings chosen', async () => {
  render();
  act(() => radios()[2].click());
  const [quality, size] = [...container.querySelectorAll('select')];
  act(() => {
    quality.value = 'smaller';
    quality.dispatchEvent(new Event('change', { bubbles: true }));
    size.value = '720p';
    size.dispatchEvent(new Event('change', { bubbles: true }));
  });
  answers.start_subtitles = 4;
  await act(async () => button('Burn in')!.click());
  assert.deepInclude(callOf('start_subtitles'), {
    item: 0,
    preset: { video: 'smaller', maxSize: '720p', burn: { track: 4 } },
    subtitleFile: null,
  });
});

test('a video without tracks burns in a chosen subtitle file, in the encoding chosen', async () => {
  render({ details: [video([])] });
  assert.deepEqual(radios().map((item) => item.checked), [true]);
  assert.ok(button('Burn in')!.disabled);
  assert.include(container.textContent, 'Choose a subtitle file to burn in.');

  answers.choose_subtitle_file = { kind: 'chosen', id: 9, name: 'film.srt', needsCodePage: true };
  await act(async () => button('Choose file…')!.click());
  assert.include(container.querySelector('.subtitle-tracks')!.textContent, 'film.srt');
  const encoding = container.querySelector<HTMLSelectElement>('select[aria-describedby]')!;
  // Windows' own code page is chosen first, and marked.
  assert.equal(encoding.value, '1252');
  assert.include(encoding.selectedOptions[0].textContent, "this computer's");
  act(() => {
    encoding.value = '1256';
    encoding.dispatchEvent(new Event('change', { bubbles: true }));
  });
  assert.ok(button('Save as text')!.disabled);
  await act(async () => button('Burn in')!.click());
  assert.deepInclude(callOf('start_subtitles'), {
    preset: { video: 'balanced', burn: { file: { codePage: 1256 } } },
    subtitleFile: 9,
  });
});

test('a Unicode file needs no encoding, and a cancelled dialog changes nothing', async () => {
  render({ details: [video([])] });
  answers.choose_subtitle_file = { kind: 'cancelled' };
  await act(async () => button('Choose file…')!.click());
  assert.ok(button('Burn in')!.disabled);
  answers.choose_subtitle_file = { kind: 'chosen', id: 2, name: 'film.ass', needsCodePage: false };
  await act(async () => button('Choose file…')!.click());
  assert.isNull(container.querySelector('select[aria-describedby]'));
  await act(async () => button('Burn in')!.click());
  assert.deepInclude(callOf('start_subtitles'), {
    preset: { video: 'balanced', burn: { file: { codePage: 1252 } } },
    subtitleFile: 2,
  });
});

test('a refused file shows Rust’s reason', async () => {
  render({ details: [video([])] });
  invoke.mockImplementation((command: string) =>
    command === 'choose_subtitle_file'
      ? Promise.reject('This subtitle file is larger than 10 MB.')
      : Promise.resolve(answers[command]),
  );
  await act(async () => button('Choose file…')!.click());
  assert.equal(container.querySelector('[role="alert"]')!.textContent, 'This subtitle file is larger than 10 MB.');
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
