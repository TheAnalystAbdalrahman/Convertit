// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, assert, beforeEach, test, vi } from 'vitest';
import { I18nProvider, type Locale } from '../i18n/i18n';
import { axeProblems } from '../testing/axe';
import type { BatchEvent } from '../convert/queue';
import type { Found, MetadataUpdate } from './model';

type Handler = (message: unknown) => void;
const invoke = vi.fn();
vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => invoke(...args),
  Channel: class {
    handler: Handler;
    constructor(handler: Handler) {
      this.handler = handler;
    }
  },
}));

const { MetadataPanel } = await import('./MetadataPanel');

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  invoke.mockReset();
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

const PHONE: Found = { location: true, camera: 'Canon EOS R5', taken: '2024:05:01 12:30:00', personal: true };
const CAMERA: Found = { location: false, camera: 'Canon EOS R5', taken: null, personal: true };
const NONE: Found = { location: false, camera: null, taken: null, personal: false };

/** Answers Rust's commands; `inspect` fails reading the metadata when it is a string. */
function respond(job = 9, inspect: string | null = null) {
  invoke.mockImplementation(async (command: string) => {
    if (command === 'conversion_limits') return { default: 2, max: 4 };
    if (command === 'start_batch') return job;
    if (command === 'inspect_image_metadata' && inspect !== null) throw inspect;
    return true;
  });
}

/** The channel of the last call of `command`. */
function channelOf(command: string): Handler {
  const call = invoke.mock.calls.filter((item) => item[0] === command).at(-1)!;
  return (call[1] as { channel: { handler: Handler } }).channel.handler;
}

function render(names: string[], generation = 4, selection = 1) {
  act(() => root.render(<MetadataPanel desktop selection={selection} generation={generation} names={names} />));
}

/** Rust reading `found`, by index, for the last inspection. */
function read(found: (Found | string)[]) {
  const send = channelOf('inspect_image_metadata');
  act(() =>
    found.forEach((item, index) => {
      const update: MetadataUpdate =
        typeof item === 'string'
          ? { kind: 'file', index, found: null, error: item }
          : { kind: 'file', index, found: item, error: null };
      send(update);
    }),
  );
}

const button = (label: string) =>
  [...container.querySelectorAll('button')].find(
    (item) => item.textContent === label || item.getAttribute('aria-label') === label,
  );
const radio = (label: string) =>
  [...container.querySelectorAll('label')].find((item) => item.textContent?.startsWith(label))!.querySelector('input')!;
const rows = () => [...container.querySelectorAll('.virtual-list li')].map((row) => row.textContent);
const hints = () => [...container.querySelectorAll('.row .hint')].map((item) => item.textContent);
const status = () => container.querySelector('.job-status')?.textContent;
const sendBatch = (event: BatchEvent) => act(() => channelOf('start_batch')(event));

async function settle() {
  await act(async () => {});
}

test('shows what each photo holds, then removes the location from those that have one', async () => {
  respond();
  render(['a.jpg', 'b.png', 'c.webp', 'd.jpg']);
  await settle();
  assert.deepEqual(invoke.mock.calls.find((item) => item[0] === 'inspect_image_metadata')![1].generation, 4);
  assert.deepEqual(rows(), ['a.jpgReading…', 'b.pngReading…', 'c.webpReading…', 'd.jpgReading…']);
  assert.isTrue(button('Remove location')!.disabled);
  read([PHONE, CAMERA, NONE, 'This file is not a JPEG, PNG or WebP that can be read.']);
  assert.deepEqual(rows(), [
    'a.jpgLocation · Canon EOS R5 · Taken 2024-05-01 12:30 · Will be removed',
    'b.pngCanon EOS R5 · Nothing to remove: it holds no location.',
    'c.webpNothing personal · Nothing to remove: it holds no location.',
    'd.jpgThis file is not a JPEG, PNG or WebP that can be read.',
  ]);
  assert.deepEqual(hints(), ['1 of 4 files have something to remove. The rest are skipped, with the reason shown.']);

  await act(async () => button('Remove location')!.click());
  const call = invoke.mock.calls.find((item) => item[0] === 'start_batch')!;
  assert.deepEqual(
    { ...call[1], channel: undefined },
    { generation: 4, items: [{ index: 0, track: null }], preset: { metadata: 'location' }, atOnce: 2, channel: undefined },
  );
  assert.equal(status(), 'Removing metadata from 1 file: 0 done.');
  assert.isTrue(radio('All personal data').matches(':disabled'));
  sendBatch({ kind: 'item', item: 0, event: { kind: 'started', track: 0 } });
  assert.equal(rows()[0], 'a.jpgRemoving…Cancel');
  sendBatch({ kind: 'item', item: 0, event: { kind: 'finished', name: 'a no location.jpg' } });
  sendBatch({ kind: 'done', succeeded: 1, failed: 0, cancelled: 0 });
  assert.equal(status(), 'Done: 1 cleaned, 3 skipped.');
  assert.equal(rows()[0], 'a.jpgSaved a no location.jpg next to the original.Show in folder');
  await act(async () => button('Show a.jpg in folder')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['show_batch_output', { job: 9, item: 0 }]);
  // Choosing the other mode afterwards shows what it would remove, not the finished run.
  act(() => radio('All personal data').click());
  assert.equal(rows()[1], 'b.pngCanon EOS R5 · Will be removed');
  assert.deepEqual(hints(), ['2 of 4 files have something to remove. The rest are skipped, with the reason shown.']);
  assert.equal(status(), '');
});

test('a running batch says why a file is skipped in the language shown', async () => {
  respond();
  const page = (locale: Locale) => (
    <I18nProvider locale={locale}>
      <MetadataPanel desktop selection={1} generation={4} names={['a.jpg', 'b.png']} />
    </I18nProvider>
  );
  act(() => root.render(page('en')));
  await settle();
  read([PHONE, CAMERA]);
  await act(async () => button('Remove location')!.click());
  assert.include(rows()[1], 'Nothing to remove: it holds no location.');
  act(() => root.render(page('ar')));
  assert.include(rows()[1], 'لا شيء لإزالته: لا يحتوي على موقع.');
  assert.notInclude(rows()[1], 'Nothing to remove');
});

test('all personal data takes every file holding any, and says when one had nothing', async () => {
  respond();
  render(['a.jpg', 'b.png', 'c.webp']);
  await settle();
  read([PHONE, CAMERA, NONE]);
  act(() => radio('All personal data').click());
  assert.deepEqual(hints(), ['2 of 3 files have something to remove. The rest are skipped, with the reason shown.']);
  assert.equal(rows()[2], 'c.webpNothing personal · Nothing to remove: it holds no personal data.');
  await act(async () => button('Remove personal data')!.click());
  const call = invoke.mock.calls.find((item) => item[0] === 'start_batch')!;
  assert.deepEqual(call[1].preset, { metadata: 'all' });
  assert.deepEqual(call[1].items, [
    { index: 0, track: null },
    { index: 1, track: null },
  ]);
  sendBatch({ kind: 'item', item: 0, event: { kind: 'finished', name: 'a no personal data.jpg' } });
  sendBatch({ kind: 'item', item: 1, event: { kind: 'skipped', message: 'Nothing to remove: it holds no personal data.', cleaned: true } });
  sendBatch({ kind: 'done', succeeded: 1, failed: 0, cancelled: 0, skipped: 1 });
  assert.equal(status(), 'Done: 1 cleaned, 1 had nothing to remove, 1 skipped.');
});

test('one photo shows what it holds beside its name, and one with nothing cannot start', async () => {
  respond();
  render(['photo.jpg']);
  await settle();
  read([CAMERA]);
  const shown = () => container.querySelector('.split-file')?.textContent;
  assert.equal(shown(), 'photo.jpgCanon EOS R5 · Nothing to remove: it holds no location.');
  assert.isTrue(button('Remove location')!.disabled);
  act(() => radio('All personal data').click());
  assert.equal(shown(), 'photo.jpgCanon EOS R5 · Will be removed');
  assert.isFalse(button('Remove personal data')!.disabled);
  await act(async () => button('Remove personal data')!.click());
  assert.equal(status(), 'Removing metadata from photo.jpg…');
  sendBatch({ kind: 'item', item: 0, event: { kind: 'failed', message: 'The file has no folder.', cleaned: true } });
  sendBatch({ kind: 'done', succeeded: 0, failed: 1, cancelled: 0 });
  assert.equal(status(), 'The file has no folder.');
});

test('a reading that fails, and results for an earlier selection, are shown as they should be', async () => {
  respond(9, 'The chosen files changed.');
  render(['a.jpg', 'b.jpg']);
  await settle();
  assert.deepEqual(rows(), ['a.jpgThe chosen files changed.', 'b.jpgThe chosen files changed.']);
  assert.deepEqual(hints(), ['None of these files has anything to remove.']);

  respond();
  render(['a.jpg', 'b.jpg'], 5, 2);
  await settle();
  const earlier = channelOf('inspect_image_metadata');
  render(['c.jpg', 'd.jpg'], 6, 3);
  await settle();
  // The reading for selection 5 answers late: its results are not shown for selection 6.
  act(() => earlier({ kind: 'file', index: 0, found: PHONE, error: null }));
  assert.deepEqual(rows(), ['c.jpgReading…', 'd.jpgReading…']);
  read([PHONE, PHONE]);
  assert.deepEqual(hints(), ['All 2 files have something to remove.']);
});

test('cancelling stops the batch', async () => {
  respond();
  render(['a.jpg', 'b.jpg']);
  await settle();
  read([PHONE, PHONE]);
  await act(async () => button('Remove location')!.click());
  await act(async () => button('Cancel b.jpg')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['cancel_batch_item', { job: 9, item: 1 }]);
  assert.equal(rows()[1], 'b.jpgCancelling…Cancel');
  await act(async () => button('Cancel all')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['cancel_conversion', { job: 9 }]);
  assert.equal(status(), 'Cancelling…');
  sendBatch({ kind: 'item', item: 0, event: { kind: 'cancelled', cleaned: true } });
  sendBatch({ kind: 'item', item: 1, event: { kind: 'cancelled', cleaned: true } });
  sendBatch({ kind: 'done', succeeded: 0, failed: 0, cancelled: 2 });
  assert.equal(status(), 'Done: 0 cleaned, 2 cancelled.');
});
