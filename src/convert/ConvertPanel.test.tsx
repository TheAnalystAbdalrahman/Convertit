// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, assert, beforeEach, test, vi } from 'vitest';
import { axeProblems } from '../testing/axe';
import type { FileDetail } from './inspection';
import type { ConvertEvent } from './job';
import type { BatchEvent } from './queue';

const invoke = vi.fn();
let sent: ((event: BatchEvent) => void) | null = null;
vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => invoke(...args),
  Channel: class {
    constructor(handler: (event: BatchEvent) => void) {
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
  invoke.mockResolvedValue(undefined);
  sent = null;
});

afterEach(async () => {
  try {
    // Whatever state a test ends in, axe-core finds nothing wrong with it.
    assert.deepEqual(await axeProblems(container), []);
  } finally {
    // Even after a failed check, so no React root is left for the next test.
    act(() => root.unmount());
    container.remove();
  }
});

const twoTracks: FileDetail = {
  summary: {
    container: 'mov',
    durationSeconds: 10,
    hasVideo: true,
    subtitles: [],
    audio: [
      { index: 1, codec: 'aac', channels: 2, language: 'eng' },
      { index: 2, codec: 'opus', channels: 6, language: null },
    ],
  },
};

const oneTrack: FileDetail = {
  summary: {
    container: 'mov',
    durationSeconds: null,
    hasVideo: true,
    subtitles: [],
    audio: [{ index: 1, codec: 'aac', channels: 2, language: null }],
  },
};

const silent: FileDetail = { summary: { ...oneTrack.summary, audio: [] } };

const button = (label: string) =>
  [...container.querySelectorAll('button')].find((item) => item.textContent === label);
const status = () => container.querySelector('.job-status')?.textContent;
const commands = () => invoke.mock.calls.map((call) => call[0]).filter((name) => name !== 'conversion_limits');
const callOf = (name: string) => invoke.mock.calls.find((call) => call[0] === name);

/** Answers each command with `answers[command]`, or `undefined`. */
function answer(answers: Record<string, (args: Record<string, unknown>) => unknown>) {
  invoke.mockImplementation(async (command: string, args: Record<string, unknown>) => answers[command]?.(args));
}

/** An event of item `item` of the running batch. */
const item = (event: ConvertEvent, at = 0) => act(() => sent!({ kind: 'item', item: at, event }));
const done = () => act(() => sent!({ kind: 'done', succeeded: 0, failed: 0, cancelled: 0 }));

function render(details: (FileDetail | undefined)[] = [twoTracks]) {
  act(() => root.render(<ConvertPanel desktop generation={7} names={['clip.mp4']} details={details} />));
}

function choose(select: HTMLSelectElement, value: string) {
  act(() => {
    select.value = value;
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
}

test('the chosen preset and track are checked before Convert is enabled', () => {
  render();
  const select = container.querySelector<HTMLSelectElement>('select')!;
  assert.include(select.textContent, 'Track 2: OPUS 5.1');
  choose(select, '2');
  const webp = container.querySelector<HTMLInputElement>('input[value="webp"]')!;
  act(() => webp.click());
  assert.ok(button('Convert')?.disabled);
  assert.include(container.textContent, 'This is not an image.');
  // "Keep original" takes any track: what cannot be copied is converted, and said so.
  assert.notOk(container.querySelector('input[value="m4aCopy"]'));
  const original = container.querySelector<HTMLInputElement>('input[value="original"]')!;
  act(() => original.click());
  assert.notOk(button('Convert')?.disabled);
});

test('one file runs as a batch of one, shows progress, can be cancelled and reports its ending', async () => {
  answer({ start_batch: () => 7, cancel_conversion: () => true });
  render();
  await act(async () => button('Convert')!.click());
  const [, args] = callOf('start_batch')!;
  assert.deepEqual(args, {
    generation: 7,
    items: [{ index: 0, track: 1 }],
    preset: 'mp3',
    atOnce: 1,
    channel: args.channel,
  });
  item({ kind: 'started', track: 1 });
  item({ kind: 'progress', outSeconds: 5, fraction: 0.5, done: false });
  assert.strictEqual(status(), 'Converting clip.mp4: 50%');
  assert.strictEqual(container.querySelector('progress')?.getAttribute('value'), '0.5');
  assert.strictEqual(container.querySelector('.virtual-list'), null, 'one file has no queue');

  await act(async () => button('Cancel')!.click());
  assert.deepEqual(callOf('cancel_conversion')![1], { job: 7 });
  assert.strictEqual(status(), 'Cancelling…');
  item({ kind: 'cancelled', cleaned: true });
  done();
  assert.strictEqual(status(), 'Conversion cancelled. No output was kept.');
  assert.strictEqual(button('Show in folder'), undefined);
  assert.ok(button('Convert'));
});

test('a finished file offers Show in folder, and the ending is reported', async () => {
  answer({ start_batch: () => 3 });
  const ended = vi.fn();
  act(() =>
    root.render(<ConvertPanel desktop generation={7} names={['clip.mp4']} details={[twoTracks]} onEnded={ended} />),
  );
  await act(async () => button('Convert')!.click());
  item({ kind: 'finished', name: 'clip.mp3' });
  done();
  assert.strictEqual(status(), 'Saved clip.mp3 next to the original.');
  assert.strictEqual(ended.mock.calls.length, 1);
  await act(async () => button('Show in folder')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['show_batch_output', { job: 3, item: 0 }]);
});

test('a start that Rust refuses says why', async () => {
  invoke.mockRejectedValue('A conversion is already running.');
  render();
  await act(async () => button('Convert')!.click());
  assert.strictEqual(container.querySelector('[role="alert"]')?.textContent, 'A conversion is already running.');
  assert.ok(button('Convert'));
});

test('files that are still being read cannot be converted', () => {
  render([undefined]);
  assert.ok(button('Convert')?.disabled);
  assert.include(container.textContent, 'Wait until this file has been read.');
});

test('each file keeps its own track, and a new selection starts again at its first file and track', async () => {
  answer({ start_batch: () => 1 });
  const names = ['a.mp4', 'b.mp4'];
  act(() =>
    root.render(<ConvertPanel desktop selection={1} generation={1} names={names} details={[oneTrack, twoTracks]} />),
  );
  const [file] = container.querySelectorAll('select');
  choose(file, '1');
  choose(container.querySelectorAll('select')[1], '2');
  await act(async () => button('Convert')!.click());
  assert.deepEqual(callOf('start_batch')![1].items, [
    { index: 0, track: 1 },
    { index: 1, track: 2 },
  ]);
  item({ kind: 'failed', message: 'The folder is read-only.', cleaned: true }, 0);
  item({ kind: 'failed', message: 'The folder is read-only.', cleaned: true }, 1);
  done();

  const next = ['c.mp4', 'd.mp4'];
  act(() =>
    root.render(<ConvertPanel desktop selection={2} generation={2} names={next} details={[twoTracks, twoTracks]} />),
  );
  assert.strictEqual(container.querySelectorAll('select')[0].value, '0');
  assert.strictEqual(container.querySelectorAll('select')[1].value, '1');
});

test('a Cancel clicked before Rust answers Start is sent once it has', async () => {
  let reply: () => void = () => {};
  invoke.mockImplementation((command: string) =>
    command === 'start_batch' ? new Promise<number>((resolve) => (reply = () => resolve(1))) : Promise.resolve(true),
  );
  render();
  act(() => button('Convert')!.click());
  act(() => button('Cancel')!.click());
  assert.strictEqual(status(), 'Cancelling…');
  assert.deepEqual(commands(), ['start_batch']);
  await act(async () => reply());
  assert.deepEqual(commands(), ['start_batch', 'cancel_conversion']);
});

test('an unknown length shows an indeterminate bar, and a failure says why', async () => {
  answer({ start_batch: () => 1 });
  render([oneTrack]);
  await act(async () => button('Convert')!.click());
  item({ kind: 'started', track: 1 });
  assert.isFalse(container.querySelector('progress')!.hasAttribute('value'));
  assert.strictEqual(status(), 'Converting clip.mp4…');
  item({ kind: 'failed', message: 'The folder is read-only.', cleaned: true });
  done();
  assert.strictEqual(status(), 'The folder is read-only.');
  assert.strictEqual(button('Show in folder'), undefined);
});

test('files without audio, or that cannot be read at all, say why Convert is off', () => {
  render([silent]);
  assert.ok(button('Convert')?.disabled);
  assert.include(container.textContent, 'no audio track');
  act(() => root.render(<ConvertPanel desktop names={['x.mp4']} details={[]} unreadable="FFprobe is missing." />));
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
  const replies: (() => void)[] = [];
  invoke.mockImplementation((command: string) =>
    command === 'start_batch'
      ? new Promise<number>((resolve) => replies.push(() => resolve(replies.length)))
      : Promise.resolve(true),
  );
  render();
  // Run A ends on the channel before its Start answers.
  await act(async () => button('Convert')!.click());
  item({ kind: 'failed', message: 'The folder is read-only.', cleaned: true });
  done();
  // Run B starts; then A's Start answers.
  await act(async () => button('Convert')!.click());
  await act(async () => replies[0]());
  act(() => button('Cancel')!.click());
  assert.deepEqual(commands(), ['start_batch', 'start_batch']);
  await act(async () => replies[1]());
  assert.deepEqual(commands(), ['start_batch', 'start_batch', 'cancel_conversion']);
});

test('Convert waits until it knows which native selection the details describe', async () => {
  answer({ start_batch: () => 1 });
  act(() => root.render(<ConvertPanel desktop names={['clip.mp4']} details={[twoTracks]} />));
  assert.ok(button('Convert')?.disabled);
  act(() => root.render(<ConvertPanel desktop generation={3} names={['clip.mp4']} details={[twoTracks]} />));
  await act(async () => button('Convert')!.click());
  assert.include(callOf('start_batch')![1], { generation: 3 });
});

test('a Cancel names its own batch, so a late one cannot stop the next', async () => {
  let job = 0;
  invoke.mockImplementation(async (command: string) => (command === 'start_batch' ? ++job : false));
  render();
  await act(async () => button('Convert')!.click());
  await act(async () => button('Cancel')!.click());
  // Batch 1 ends before its Cancel arrives; batch 2 starts.
  item({ kind: 'finished', name: 'clip.mp3' });
  done();
  await act(async () => button('Convert')!.click());
  const cancels = invoke.mock.calls.filter((call) => call[0] === 'cancel_conversion');
  assert.deepEqual(
    cancels.map((call) => call[1]),
    [{ job: 1 }],
  );
  await act(async () => button('Cancel')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['cancel_conversion', { job: 2 }]);
});

test('a batch skips what it cannot convert, runs the rest a few at a time and sums up', async () => {
  answer({ conversion_limits: () => ({ default: 2, max: 4 }), start_batch: () => 9, cancel_batch_item: () => true });
  const names = ['a.mp4', 'quiet.mp4', 'b.mp4', 'c.mp4'];
  await act(async () =>
    root.render(<ConvertPanel desktop generation={5} names={names} details={[oneTrack, silent, oneTrack, oneTrack]} />),
  );
  assert.include(container.textContent, '3 of 4 files will be converted');
  const atOnce = [...container.querySelectorAll('select')].at(-1)!;
  assert.strictEqual(atOnce.value, '2');
  assert.include(atOnce.textContent, '2 (recommended)');
  choose(atOnce, '3');
  await act(async () => button('Convert')!.click());
  const [, args] = callOf('start_batch')!;
  assert.deepEqual(args.items, [
    { index: 0, track: 1 },
    { index: 2, track: 1 },
    { index: 3, track: 1 },
  ]);
  assert.strictEqual(args.atOnce, 3);

  const rows = () => [...container.querySelectorAll('.virtual-list li')].map((row) => row.textContent);
  assert.deepEqual(rows(), [
    'a.mp4WaitingCancel',
    'quiet.mp4Skipped: This file has no audio track to convert.',
    'b.mp4WaitingCancel',
    'c.mp4WaitingCancel',
  ]);
  item({ kind: 'progress', outSeconds: 1, fraction: 0.25, done: false }, 0);
  item({ kind: 'finished', name: 'a.mp3' }, 0);
  item({ kind: 'failed', message: 'The folder is read-only.', cleaned: true }, 2);
  assert.strictEqual(status(), 'Converting 3 files: 2 done.');
  await act(async () => container.querySelector<HTMLButtonElement>('[aria-label="Cancel b.mp4"]')!.click());
  assert.deepEqual(callOf('cancel_batch_item')![1], { job: 9, item: 1 });
  assert.include(rows()[2], 'Cancelling…');
  item({ kind: 'cancelled', cleaned: true }, 1);
  done();
  assert.strictEqual(status(), 'Done: 1 converted, 1 failed, 1 cancelled, 1 skipped.');
  await act(async () => container.querySelector<HTMLButtonElement>('[aria-label="Show a.mp4 in folder"]')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['show_batch_output', { job: 9, item: 0 }]);
});

test('a thousand files render only the rows in view', async () => {
  answer({ start_batch: () => 1 });
  const names = Array.from({ length: 1000 }, (_, i) => `clip ${i}.mp4`);
  act(() =>
    root.render(<ConvertPanel desktop generation={1} names={names} details={names.map(() => oneTrack)} />),
  );
  await act(async () => button('Convert')!.click());
  const list = container.querySelector<HTMLDivElement>('.virtual-list')!;
  const shown = () => [...list.querySelectorAll('li')];
  assert.isAtMost(shown().length, 20);
  assert.strictEqual(shown()[0].getAttribute('aria-setsize'), '1000');
  act(() => {
    list.scrollTop = 999 * 64;
    list.dispatchEvent(new Event('scroll'));
  });
  assert.isAtMost(shown().length, 20);
  assert.strictEqual(shown().at(-1)?.getAttribute('aria-posinset'), '1000');
  item({ kind: 'finished', name: 'clip 999.mp3' }, 999);
  assert.include(shown().at(-1)?.textContent, 'Saved clip 999.mp3');
});

test('before converting, files that will be skipped are listed with the reason', () => {
  const opus: FileDetail = {
    summary: { ...oneTrack.summary, audio: [{ index: 1, codec: 'opus', channels: 2, language: null }] },
  };
  const names = ['talk.mp4', 'song.mp4'];
  act(() => root.render(<ConvertPanel desktop generation={1} names={names} details={[opus, opus]} />));
  // Every file can become MP3: nothing to explain.
  assert.strictEqual(container.querySelector('.virtual-list'), null);
  act(() => container.querySelector<HTMLInputElement>('input[value="webp"]')!.click());
  assert.ok(button('Convert')?.disabled);
  const list = container.querySelector('.virtual-list')!;
  assert.strictEqual(list.getAttribute('aria-label'), 'Files to convert');
  const details = [...list.querySelectorAll('.file-detail')];
  assert.strictEqual(details.length, 2);
  assert.include(details[0].textContent, 'This is not an image.');
  assert.strictEqual(details[0].getAttribute('title'), details[0].textContent);
  assert.strictEqual(list.querySelectorAll('button').length, 0, 'nothing to cancel or show yet');
});

test('a finished batch stays until the choices change', async () => {
  answer({ start_batch: () => 1 });
  const names = ['a.mp4', 'quiet.mp4'];
  act(() => root.render(<ConvertPanel desktop generation={1} names={names} details={[oneTrack, silent]} />));
  assert.include(container.querySelector('.virtual-list li')?.textContent, 'Will be converted');
  await act(async () => button('Convert')!.click());
  item({ kind: 'finished', name: 'a.mp3' });
  done();
  assert.include(container.querySelector('.virtual-list li')?.textContent, 'Saved a.mp3');
  act(() => container.querySelector<HTMLInputElement>('input[value="original"]')!.click());
  assert.include(container.querySelector('.virtual-list li')?.textContent, 'Will be converted');
  assert.strictEqual(status(), '');
});

test('images convert with an image format and quality, and other files are skipped', async () => {
  answer({ start_batch: () => 4 });
  const picture: FileDetail = { image: { format: 'png', width: 40, height: 30 } };
  const names = ['clip.mp4', 'photo.png', 'logo.png'];
  act(() =>
    root.render(<ConvertPanel desktop generation={3} names={names} details={[twoTracks, picture, picture]} />),
  );
  // An audio format skips the images.
  assert.include(container.textContent, '1 of 3 files will be converted');
  assert.ok(container.querySelector('input[value="webp"]'));
  assert.notOk([...container.querySelectorAll('label span')].some((item) => item.textContent === 'Quality'));
  act(() => container.querySelector<HTMLInputElement>('input[value="webp"]')!.click());
  assert.include(container.textContent, '2 of 3 files will be converted');
  // Tracks are for audio only; quality is for images only.
  const labels = () => [...container.querySelectorAll('label > span')].map((item) => item.textContent);
  assert.notInclude(labels(), 'Audio track for');
  assert.notInclude(labels(), 'Audio track');
  assert.include(labels(), 'Quality');
  const quality = [...container.querySelectorAll('select')].find((select) =>
    select.textContent?.includes('Small size'),
  )!;
  assert.strictEqual(quality.value, 'balanced');
  choose(quality, 'small');
  const rows = () => [...container.querySelectorAll('.virtual-list li')].map((row) => row.textContent);
  assert.deepEqual(rows(), [
    'clip.mp4Skipped: This is not an image. Choose an audio or video format.',
    'photo.pngWill be converted',
    'logo.pngWill be converted',
  ]);
  await act(async () => button('Convert')!.click());
  const [, args] = callOf('start_batch')!;
  assert.deepEqual(args.preset, { format: 'webp', quality: 'small' });
  assert.deepEqual(args.items, [
    { index: 1, track: null },
    { index: 2, track: null },
  ]);
  item({ kind: 'finished', name: 'photo.webp', larger: true }, 0);
  assert.include(rows()[1], 'Saved photo.webp next to the original. It is larger than the original.');
});

test('videos convert to MP4 with an optional largest picture, keeping every audio track', async () => {
  answer({ start_batch: () => 5 });
  const song: FileDetail = { summary: { ...oneTrack.summary, hasVideo: false } };
  act(() =>
    root.render(<ConvertPanel desktop generation={3} names={['clip.mp4', 'song.mp3']} details={[twoTracks, song]} />),
  );
  const labels = () => [...container.querySelectorAll('label > span')].map((item) => item.textContent);
  assert.notInclude(labels(), 'Largest picture');
  act(() => container.querySelector<HTMLInputElement>('input[value="video-smaller"]')!.click());
  // Tracks are for audio only; the largest picture is for video only.
  assert.notInclude(labels(), 'Audio track for');
  assert.include(labels(), 'Largest picture');
  const size = [...container.querySelectorAll('select')].find((select) => select.textContent?.includes('720p'))!;
  assert.strictEqual(size.value, 'original');
  choose(size, '720p');
  assert.include(container.textContent, '1 of 2 files will be converted');
  await act(async () => button('Convert')!.click());
  const [, args] = callOf('start_batch')!;
  assert.deepEqual(args.preset, { video: 'smaller', maxSize: '720p' });
  assert.deepEqual(args.items, [{ index: 0, track: null }]);
  item({ kind: 'finished', name: 'clip (1).mp4', note: 'Not carried over: 1 subtitle track (SUBRIP).' });
  const rows = () => [...container.querySelectorAll('.virtual-list li')].map((row) => row.textContent);
  assert.include(rows()[0], 'Saved clip (1).mp4 next to the original. Not carried over: 1 subtitle track (SUBRIP).');
});

test('PNG qualities say they stay lossless', () => {
  const picture: FileDetail = { image: { format: 'jpeg', width: 4, height: 4 } };
  act(() => root.render(<ConvertPanel desktop generation={1} names={['a.jpg']} details={[picture]} />));
  act(() => container.querySelector<HTMLInputElement>('input[value="png"]')!.click());
  const quality = container.querySelector<HTMLSelectElement>('select')!;
  assert.include(quality.textContent, 'Small size: Lossless, compressed harder');
  assert.notOk(button('Convert')?.disabled);
});
