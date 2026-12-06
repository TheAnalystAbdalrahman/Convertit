// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, assert, beforeEach, test, vi } from 'vitest';
import type { FileDetail } from './inspection';
import type { ConvertEvent } from './job';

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

const { ConvertPanel } = await import('./ConvertPanel');

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  invoke.mockReset();
  sent = null;
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

const twoTracks: FileDetail = {
  summary: {
    container: 'mov',
    durationSeconds: 10,
    hasVideo: true,
    audio: [
      { index: 1, codec: 'aac', channels: 2, language: 'eng' },
      { index: 2, codec: 'opus', channels: 6, language: null },
    ],
  },
};

const button = (label: string) =>
  [...container.querySelectorAll('button')].find((item) => item.textContent === label);
const status = () => container.querySelector('.job-status')?.textContent;

function render(details: (FileDetail | undefined)[] = [twoTracks]) {
  act(() =>
    root.render(<ConvertPanel desktop generation={7} names={['clip.mp4']} details={details} />),
  );
}

test('the chosen preset and track are checked before Convert is enabled', () => {
  render();
  const select = container.querySelector<HTMLSelectElement>('select')!;
  assert.include(select.textContent, 'Track 2: OPUS 5.1');
  act(() => {
    select.value = '2';
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
  const m4a = container.querySelector<HTMLInputElement>('input[value="m4aCopy"]')!;
  act(() => m4a.click());
  assert.ok(button('Convert')?.disabled);
  assert.include(container.textContent, 'not AAC');
  const mp3 = container.querySelector<HTMLInputElement>('input[value="mp3"]')!;
  act(() => mp3.click());
  assert.notOk(button('Convert')?.disabled);
});

test('a running job shows progress, can be cancelled and reports its ending', async () => {
  // Rust answers Start as soon as it has claimed the job; the job then reports on the channel.
  invoke.mockResolvedValue(7);
  render();
  await act(async () => button('Convert')!.click());
  assert.deepEqual(invoke.mock.calls[0][1], {
    index: 0,
    generation: 7,
    preset: 'mp3',
    track: 1,
    channel: invoke.mock.calls[0][1].channel,
  });
  act(() => sent!({ kind: 'started', track: 1 }));
  act(() => sent!({ kind: 'progress', outSeconds: 5, fraction: 0.5, done: false }));
  assert.strictEqual(status(), 'Converting clip.mp4: 50%');
  assert.strictEqual(container.querySelector('progress')?.getAttribute('value'), '0.5');

  await act(async () => button('Cancel')!.click());
  assert.strictEqual(invoke.mock.calls[1][0], 'cancel_conversion');
  assert.deepEqual(invoke.mock.calls[1][1], { job: 7 });
  assert.strictEqual(status(), 'Cancelling…');
  act(() => sent!({ kind: 'cancelled', cleaned: true }));
  assert.strictEqual(status(), 'Conversion cancelled. No output was kept.');
  assert.strictEqual(button('Show in folder'), undefined);
  assert.ok(button('Convert'));
});

test('a finished job offers Show in folder', async () => {
  invoke.mockResolvedValue(undefined);
  render();
  await act(async () => button('Convert')!.click());
  act(() => sent!({ kind: 'finished', name: 'clip.mp3' }));
  assert.strictEqual(status(), 'Saved clip.mp3 next to the original.');
  await act(async () => button('Show in folder')!.click());
  assert.strictEqual(invoke.mock.calls.at(-1)?.[0], 'show_conversion_output');
});

test('a start that Rust refuses ends with its message', async () => {
  invoke.mockRejectedValue('A conversion is already running.');
  render();
  await act(async () => button('Convert')!.click());
  assert.strictEqual(status(), 'A conversion is already running.');
});

test('files that are still being read cannot be converted', () => {
  render([undefined]);
  assert.ok(button('Convert')?.disabled);
  assert.include(container.textContent, 'Wait until this file has been read.');
});

const oneTrack: FileDetail = {
  summary: {
    container: 'mov',
    durationSeconds: null,
    hasVideo: true,
    audio: [{ index: 1, codec: 'aac', channels: 2, language: null }],
  },
};

function choose(select: HTMLSelectElement, value: string) {
  act(() => {
    select.value = value;
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
}

test('the chosen file is sent, and a new selection starts again at its first file and track', async () => {
  invoke.mockResolvedValue(undefined);
  const names = ['a.mp4', 'b.mp4'];
  act(() =>
    root.render(<ConvertPanel desktop selection={1} generation={1} names={names} details={[oneTrack, twoTracks]} />),
  );
  const [file] = container.querySelectorAll('select');
  choose(file, '1');
  choose(container.querySelectorAll('select')[1], '2');
  await act(async () => button('Convert')!.click());
  assert.include(invoke.mock.calls[0][1], { index: 1, generation: 1, track: 2 });
  act(() => sent!({ kind: 'failed', message: 'The folder is read-only.', cleaned: true }));

  const next = ['c.mp4', 'd.mp4'];
  act(() =>
    root.render(<ConvertPanel desktop selection={2} generation={2} names={next} details={[twoTracks, twoTracks]} />),
  );
  assert.strictEqual(container.querySelectorAll('select')[0].value, '0');
  assert.strictEqual(container.querySelectorAll('select')[1].value, '1');
});

test('a Cancel clicked before Rust answers Start is sent once it has', async () => {
  let answer: () => void = () => {};
  invoke.mockImplementation((command: string) =>
    command === 'start_conversion'
      ? new Promise<number>((resolve) => (answer = () => resolve(1)))
      : Promise.resolve(true),
  );
  render();
  act(() => button('Convert')!.click());
  act(() => button('Cancel')!.click());
  assert.strictEqual(status(), 'Cancelling…');
  assert.deepEqual(
    invoke.mock.calls.map((call) => call[0]),
    ['start_conversion'],
  );
  await act(async () => answer());
  assert.deepEqual(
    invoke.mock.calls.map((call) => call[0]),
    ['start_conversion', 'cancel_conversion'],
  );
});

test('an unknown length shows an indeterminate bar, and a failure says why', async () => {
  invoke.mockResolvedValue(undefined);
  render([oneTrack]);
  await act(async () => button('Convert')!.click());
  act(() => sent!({ kind: 'started', track: 1 }));
  assert.isFalse(container.querySelector('progress')!.hasAttribute('value'));
  assert.strictEqual(status(), 'Converting clip.mp4…');
  act(() => sent!({ kind: 'failed', message: 'The folder is read-only.', cleaned: true }));
  assert.strictEqual(status(), 'The folder is read-only.');
  assert.strictEqual(button('Show in folder'), undefined);
});

test('files without audio, or that cannot be read at all, say why Convert is off', () => {
  const silent: FileDetail = { summary: { ...oneTrack.summary, audio: [] } };
  render([silent]);
  assert.ok(button('Convert')?.disabled);
  assert.include(container.textContent, 'no audio track');
  act(() =>
    root.render(
      <ConvertPanel desktop names={['x.mp4']} details={[]} unreadable="FFprobe is missing." />,
    ),
  );
  assert.ok(button('Convert')?.disabled);
  assert.include(container.textContent, 'FFprobe is missing.');
});

test('a new pick of files with the same names still starts at the first file and track', () => {
  const names = ['clip.mp4', 'clip.mp4'];
  act(() =>
    root.render(<ConvertPanel desktop selection={1} generation={1} names={names} details={[twoTracks, twoTracks]} />),
  );
  choose(container.querySelectorAll('select')[0], '1');
  choose(container.querySelectorAll('select')[1], '2');
  act(() =>
    root.render(<ConvertPanel desktop selection={2} generation={2} names={names} details={[twoTracks, twoTracks]} />),
  );
  assert.strictEqual(container.querySelectorAll('select')[0].value, '0');
  assert.strictEqual(container.querySelectorAll('select')[1].value, '1');
});

test('an older Start answering late does not let a newer Cancel go out too early', async () => {
  const answers: (() => void)[] = [];
  invoke.mockImplementation((command: string) =>
    command === 'start_conversion'
      ? new Promise<number>((resolve) => answers.push(() => resolve(answers.length)))
      : Promise.resolve(true),
  );
  render();
  // Run A ends on the channel before its Start answers.
  await act(async () => button('Convert')!.click());
  act(() => sent!({ kind: 'failed', message: 'The folder is read-only.', cleaned: true }));
  // Run B starts; then A's Start answers.
  await act(async () => button('Convert')!.click());
  await act(async () => answers[0]());
  act(() => button('Cancel')!.click());
  assert.deepEqual(
    invoke.mock.calls.map((call) => call[0]),
    ['start_conversion', 'start_conversion'],
  );
  await act(async () => answers[1]());
  assert.deepEqual(
    invoke.mock.calls.map((call) => call[0]),
    ['start_conversion', 'start_conversion', 'cancel_conversion'],
  );
});

test('Convert waits until it knows which native selection the details describe', async () => {
  invoke.mockResolvedValue(undefined);
  act(() => root.render(<ConvertPanel desktop names={['clip.mp4']} details={[twoTracks]} />));
  assert.ok(button('Convert')?.disabled);
  act(() =>
    root.render(<ConvertPanel desktop generation={3} names={['clip.mp4']} details={[twoTracks]} />),
  );
  await act(async () => button('Convert')!.click());
  assert.include(invoke.mock.calls[0][1], { generation: 3 });
});

test('a Cancel names its own job, so a late one cannot stop the next', async () => {
  let job = 0;
  invoke.mockImplementation(async (command: string) =>
    command === 'start_conversion' ? ++job : false,
  );
  render();
  await act(async () => button('Convert')!.click());
  await act(async () => button('Cancel')!.click());
  // Job 1 ends before its Cancel arrives; job 2 starts.
  act(() => sent!({ kind: 'finished', name: 'clip.mp3' }));
  await act(async () => button('Convert')!.click());
  const cancels = invoke.mock.calls.filter((call) => call[0] === 'cancel_conversion');
  assert.deepEqual(
    cancels.map((call) => call[1]),
    [{ job: 1 }],
  );
  await act(async () => button('Cancel')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['cancel_conversion', { job: 2 }]);
});
