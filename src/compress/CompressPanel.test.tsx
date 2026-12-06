// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, assert, beforeEach, test, vi } from 'vitest';
import { axeProblems } from '../testing/axe';
import type { FileDetail } from '../convert/inspection';
import type { BatchEvent } from '../convert/queue';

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

const { CompressPanel } = await import('./CompressPanel');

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

afterEach(async () => {
  try {
    // Whatever state a test ends in, axe-core finds nothing wrong with it.
    assert.deepEqual(await axeProblems(container), []);
  } finally {
    act(() => root.unmount());
    container.remove();
  }
});

const pdf = (pages: number): FileDetail => ({ pdf: { pages, repaired: false } });
const photo: FileDetail = { image: { format: 'png', width: 2, height: 2 } };

function respond(job: number | Promise<number>) {
  invoke.mockImplementation(async (command: string) => {
    if (command === 'conversion_limits') return { default: 2, max: 4 };
    if (command === 'start_batch') return job;
    return true;
  });
}

function render(names: string[], details: (FileDetail | undefined)[], selection = 1) {
  act(() =>
    root.render(<CompressPanel desktop selection={selection} generation={4} names={names} details={details} />),
  );
}

const button = (label: string) =>
  [...container.querySelectorAll('button')].find(
    (item) => item.textContent === label || item.getAttribute('aria-label') === label,
  );
const rows = () => [...container.querySelectorAll('.virtual-list li')].map((row) => row.textContent);
const hints = () => [...container.querySelectorAll('.row .hint')].map((item) => item.textContent);
const status = () => container.querySelector('.job-status')?.textContent;
const fileName = () => container.querySelector('.split-file .file-name')?.textContent;
const send = (event: BatchEvent) => act(() => sent!(event));

async function settle() {
  await act(async () => {});
}

test('compresses the chosen PDFs and says what each one saved', async () => {
  respond(9);
  const ended = vi.fn();
  act(() =>
    root.render(
      <CompressPanel
        desktop
        selection={1}
        generation={4}
        names={['a.pdf', 'photo.png', 'b.pdf', 'c.pdf']}
        details={[pdf(3), photo, pdf(1), pdf(2)]}
        onEnded={ended}
      />,
    ),
  );
  await settle();
  assert.deepEqual(hints(), ['3 of 4 files will be compressed. The rest are skipped, with the reason shown.']);
  assert.deepEqual(rows(), [
    'a.pdfWill be compressed',
    'photo.pngSkipped: Only PDFs can be compressed so far.',
    'b.pdfWill be compressed',
    'c.pdfWill be compressed',
  ]);

  await act(async () => button('Compress')!.click());
  const call = invoke.mock.calls.find((item) => item[0] === 'start_batch')!;
  assert.deepEqual(
    { ...call[1], channel: undefined },
    {
      generation: 4,
      items: [
        { index: 0, track: null },
        { index: 2, track: null },
        { index: 3, track: null },
      ],
      preset: 'pdfOptimize',
      atOnce: 2,
      channel: undefined,
    },
  );
  assert.equal(status(), 'Compressing 3 files: 0 done.');
  send({ kind: 'item', item: 0, event: { kind: 'optimizing' } });
  send({
    kind: 'item',
    item: 0,
    event: { kind: 'finished', name: 'a optimized.pdf', sizes: { before: 2_000_000, after: 1_500_000 } },
  });
  send({
    kind: 'item',
    item: 1,
    event: {
      kind: 'skipped',
      message: 'Optimizing would not make this PDF smaller (12 KB before, 13 KB after), so it was left as it is.',
      cleaned: true,
    },
  });
  send({ kind: 'item', item: 2, event: { kind: 'optimizing' } });
  assert.equal(status(), 'Compressing 3 files: 2 done.');
  assert.include(rows()[3], 'Compressing…');
  send({ kind: 'item', item: 2, event: { kind: 'failed', message: 'This PDF needs a password.', cleaned: true } });
  send({ kind: 'done', succeeded: 1, failed: 1, cancelled: 0, skipped: 1 });
  assert.deepEqual(rows(), [
    'a.pdfSaved a optimized.pdf: 1.9 MB to 1.4 MB, 25% smaller.Show in folder',
    'photo.pngSkipped: Only PDFs can be compressed so far.',
    'b.pdfOptimizing would not make this PDF smaller (12 KB before, 13 KB after), so it was left as it is.',
    'c.pdfThis PDF needs a password.',
  ]);
  assert.equal(status(), 'Done: 1 smaller, 1 left as it was, 1 failed, 1 skipped. 488 KB saved in all.');
  assert.equal(ended.mock.calls.length, 1);

  await act(async () => button('Show a.pdf in folder')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['show_batch_output', { job: 9, item: 0 }]);
});

test('one PDF reads as a single job', async () => {
  respond(2);
  render(['signed.pdf'], [pdf(1)]);
  await settle();
  assert.equal(fileName(), 'signed.pdf');
  await act(async () => button('Compress')!.click());
  assert.equal(status(), 'Compressing signed.pdf…');
  assert.equal(button('Cancel')?.disabled, false);
  const message = 'This PDF is digitally signed. Optimizing it would invalidate the signature, so it was left as it is.';
  send({ kind: 'item', item: 0, event: { kind: 'skipped', message, cleaned: true } });
  send({ kind: 'done', succeeded: 0, failed: 0, cancelled: 0, skipped: 1 });
  assert.equal(status(), message);
  assert.isUndefined(button('Show in folder'));
});

test('files chosen while a batch runs replace its results once it ends', async () => {
  respond(3);
  render(['a.pdf'], [pdf(2)]);
  await settle();
  await act(async () => button('Compress')!.click());
  render(['b.pdf'], [pdf(5)], 2);
  // The running batch keeps going and stays shown.
  assert.equal(status(), 'Compressing a.pdf…');
  assert.equal(fileName(), 'a.pdf');
  const sizes = { before: 2_000_000, after: 1_500_000 };
  send({ kind: 'item', item: 0, event: { kind: 'finished', name: 'a optimized.pdf', sizes } });
  send({ kind: 'done', succeeded: 1, failed: 0, cancelled: 0, skipped: 0 });
  // Once it ends, the page shows the new choice, ready to compress.
  assert.equal(status(), '');
  assert.equal(fileName(), 'b.pdf');
  assert.isUndefined(button('Show in folder'));
  assert.equal(button('Compress')?.disabled, false);
  await act(async () => button('Compress')!.click());
  assert.equal(status(), 'Compressing b.pdf…');
});

test('nothing to compress keeps Compress off and says why', async () => {
  respond(1);
  render(['photo.png'], [photo]);
  await settle();
  assert.isTrue(button('Compress')!.disabled);
  assert.deepEqual(hints(), ['Only PDFs can be compressed so far.']);
  render(['photo.png', 'song.mp3'], [photo, { error: 'This file could not be read.' }], 2);
  assert.isTrue(button('Compress')!.disabled);
  assert.deepEqual(hints(), ['None of these files can be compressed.']);
});

test('a refused start says why and leaves nothing running', async () => {
  invoke.mockImplementation(async (command: string) => {
    if (command === 'conversion_limits') return { default: 1, max: 1 };
    if (command === 'start_batch') throw 'Only PDFs can be optimized.';
    return true;
  });
  render(['a.pdf'], [pdf(2)]);
  await settle();
  await act(async () => button('Compress')!.click());
  assert.equal(container.querySelector('[role="alert"]')?.textContent, 'Only PDFs can be optimized.');
  assert.equal(button('Compress')?.disabled, false);
});

test('cancel all waits for the batch to start, then stops it', async () => {
  let answer: (job: number) => void = () => {};
  respond(new Promise<number>((resolve) => (answer = resolve)));
  render(['a.pdf', 'b.pdf'], [pdf(2), pdf(3)]);
  await settle();
  await act(async () => button('Compress')!.click());
  act(() => button('Cancel all')!.click());
  assert.equal(button('Cancelling…')?.disabled, true);
  await act(async () => answer(5));
  assert.deepEqual(invoke.mock.calls.at(-1), ['cancel_conversion', { job: 5 }]);
  send({ kind: 'item', item: 0, event: { kind: 'cancelled', cleaned: true } });
  send({ kind: 'item', item: 1, event: { kind: 'cancelled', cleaned: true } });
  send({ kind: 'done', succeeded: 0, failed: 0, cancelled: 2, skipped: 0 });
  assert.equal(status(), 'Done: 0 smaller, 2 cancelled.');
});
