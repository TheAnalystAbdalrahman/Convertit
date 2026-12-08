// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, assert, beforeEach, test, vi } from 'vitest';
import { I18nProvider, type Locale } from '../i18n/i18n';
import { axeProblems } from '../testing/axe';
import type { ConvertEvent } from '../convert/job';
import type { ArchivePick } from './model';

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

const { UnzipPanel } = await import('./UnzipPanel');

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
    act(() => root.unmount());
    container.remove();
  }
});

const CHOSEN: ArchivePick = { kind: 'chosen', name: 'photos.zip', version: 3 };
const LINKS = '1 link was left out: links in archives are never created.';
const ESCAPE = '"../evil.txt" points outside the folder it unpacks to, so this archive was not unpacked.';

const button = (label: string) => [...container.querySelectorAll('button')].find((item) => item.textContent === label);
const status = () => container.querySelector('.job-status')?.textContent;
const send = (event: ConvertEvent) => act(() => sent!(event));
const render = (desktop = true) => act(() => root.render(<UnzipPanel desktop={desktop} />));

/** Answers each command as Rust would; `start_unzip` claims job 21. */
function rust(answers: Record<string, unknown> = {}) {
  invoke.mockImplementation(async (command: string) => {
    if (command in answers) {
      const answer = answers[command];
      if (answer instanceof Error) throw answer.message;
      return answer;
    }
    return { choose_archive: CHOSEN, start_unzip: 21 }[command];
  });
}

test('nothing can be unpacked until an archive is chosen', async () => {
  rust();
  render();
  assert.include(container.textContent, 'Choose an archive to unpack.');
  assert.isTrue(button('Unpack')!.disabled);
  await act(async () => button('Choose an archive…')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['choose_archive']);
  assert.include(container.textContent, 'Archive: photos.zip');
  assert.isFalse(button('Unpack')!.disabled);

  // A dialog closed without a choice keeps the archive.
  rust({ choose_archive: { kind: 'cancelled' } });
  await act(async () => button('Choose an archive…')!.click());
  assert.include(container.textContent, 'Archive: photos.zip');

  render(false);
  assert.isTrue(button('Choose an archive…')!.disabled);
  assert.isTrue(button('Unpack')!.disabled);
});

test('unpacking shows its progress and its result, and can be shown in its folder', async () => {
  rust();
  render();
  await act(async () => button('Choose an archive…')!.click());
  await act(async () => button('Unpack')!.click());
  const call = invoke.mock.calls.find((item) => item[0] === 'start_unzip')!;
  assert.deepEqual({ ...call[1], channel: undefined }, { version: 3, channel: undefined });
  assert.equal(status(), 'Unpacking…');
  assert.isTrue(button('Choose an archive…')!.disabled);
  assert.isNotNull(container.querySelector('progress'));

  send({ kind: 'progress', outSeconds: null, fraction: 0.25, done: false });
  assert.equal(status(), 'Unpacking: 25%');
  send({ kind: 'finished', name: 'photos (2)', note: LINKS });
  assert.equal(status(), `Unpacked photos.zip into photos (2). ${LINKS}`);
  assert.isNull(container.querySelector('progress'));

  await act(async () => button('Show in folder')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['show_conversion_output', { job: 21 }]);

  // A new choice clears the outcome.
  await act(async () => button('Choose an archive…')!.click());
  assert.isUndefined(button('Show in folder'));
  assert.equal(status(), '');
});

test('unpacking can be cancelled once Rust has claimed it', async () => {
  rust({ cancel_conversion: true });
  render();
  await act(async () => button('Choose an archive…')!.click());
  await act(async () => button('Unpack')!.click());
  await act(async () => button('Cancel')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['cancel_conversion', { job: 21 }]);
  assert.equal(status(), 'Cancelling…');
  send({ kind: 'cancelled', cleaned: true });
  assert.equal(status(), 'Unpacking cancelled. Nothing was kept.');
  assert.isUndefined(button('Show in folder'));
  assert.isFalse(button('Unpack')!.disabled);
});

test('what Rust refuses is said', async () => {
  rust();
  render();
  await act(async () => button('Choose an archive…')!.click());
  await act(async () => button('Unpack')!.click());
  send({ kind: 'failed', message: ESCAPE, cleaned: true });
  assert.equal(status(), ESCAPE);

  rust({ start_unzip: new Error('The chosen archive changed. Unpack it again.') });
  await act(async () => button('Unpack')!.click());
  assert.equal(status(), 'The chosen archive changed. Unpack it again.');

  const refused = 'This archive cannot be unpacked (1 item skipped: 1 linked item).';
  rust({ choose_archive: new Error(refused) });
  await act(async () => button('Choose an archive…')!.click());
  assert.equal(container.querySelector('[role="alert"]')?.textContent, refused);
});

test('what Convertit says itself follows a change of language', async () => {
  const page = (locale: Locale) => (
    <I18nProvider locale={locale}>
      <UnzipPanel desktop />
    </I18nProvider>
  );
  const alert = () => container.querySelector('[role="alert"]')?.textContent;
  invoke.mockImplementation(async (command: string) => {
    if (command === 'start_unzip') throw new Error('no answer');
    return { choose_archive: CHOSEN }[command];
  });
  act(() => root.render(page('en')));
  await act(async () => button('Choose an archive…')!.click());
  await act(async () => button('Unpack')!.click());
  assert.equal(alert(), 'Unpacking could not start.');
  assert.equal(status(), '');
  assert.isFalse(button('Unpack')!.disabled);

  act(() => root.render(page('ar')));
  assert.equal(alert(), 'تعذّر بدء الفك.');
  // The name, written left to right, is isolated from the Arabic around it.
  assert.include(container.textContent, 'الأرشيف: \u2068photos.zip\u2069');
});
