// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, assert, beforeEach, test, vi } from 'vitest';
import { I18nProvider, type Locale } from '../i18n/i18n';
import { axeProblems } from '../testing/axe';
import type { ConvertEvent } from '../convert/job';
import type { ZipPick } from './model';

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

const { ZipPanel } = await import('./ZipPanel');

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

const CHOSEN: ZipPick = {
  kind: 'chosen',
  items: [
    { name: 'photos', folder: true },
    { name: 'notes.txt', folder: false },
  ],
  skipped: '1 item skipped: 1 linked item',
  version: 4,
};

const button = (label: string) => [...container.querySelectorAll('button')].find((item) => item.textContent === label);
const status = () => container.querySelector('.job-status')?.textContent;
const listed = () =>
  [...container.querySelectorAll('.files li')].map((item) =>
    [...item.querySelectorAll('span')].map((span) => span.textContent).join(' '),
  );
const send = (event: ConvertEvent) => act(() => sent!(event));
const render = (desktop = true) => act(() => root.render(<ZipPanel desktop={desktop} />));

/** Answers each command as Rust would; `start_zip` claims job 12. */
function rust(answers: Record<string, unknown> = {}) {
  invoke.mockImplementation(async (command: string) => {
    if (command in answers) {
      const answer = answers[command];
      if (answer instanceof Error) throw answer.message;
      return answer;
    }
    return { choose_zip_items: CHOSEN, clear_zip_items: 5, start_zip: 12 }[command];
  });
}

test('nothing can be zipped until something is chosen', () => {
  render();
  assert.include(container.textContent, 'Add files or folders to zip.');
  assert.isTrue(button('Zip')!.disabled);
  assert.isTrue(button('Clear the list')!.disabled);
  assert.isFalse(button('Add files…')!.disabled);

  render(false);
  assert.isTrue(button('Add files…')!.disabled);
  assert.isTrue(button('Add folders…')!.disabled);
});

test('files and folders are added, listed and cleared', async () => {
  rust();
  render();
  await act(async () => button('Add folders…')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['choose_zip_items', { folders: true, add: true }]);
  assert.deepEqual(listed(), ['photos Folder', 'notes.txt File']);
  assert.equal(container.querySelector('.files')?.getAttribute('aria-label'), '2 items to zip');
  assert.include(container.textContent, '1 item skipped: 1 linked item');
  assert.isFalse(button('Zip')!.disabled);

  await act(async () => button('Add files…')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['choose_zip_items', { folders: false, add: true }]);

  // A dialog closed without a choice changes nothing.
  rust({ choose_zip_items: { kind: 'cancelled' } });
  await act(async () => button('Add files…')!.click());
  assert.deepEqual(listed(), ['photos Folder', 'notes.txt File']);

  await act(async () => button('Clear the list')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['clear_zip_items']);
  assert.deepEqual(listed(), []);
  assert.isTrue(button('Zip')!.disabled);
});

test('a zip shows its progress and its result, and can be shown in its folder', async () => {
  rust();
  render();
  await act(async () => button('Add folders…')!.click());
  await act(async () => button('Zip')!.click());
  const call = invoke.mock.calls.find((item) => item[0] === 'start_zip')!;
  assert.deepEqual({ ...call[1], channel: undefined }, { version: 4, channel: undefined });
  assert.equal(status(), 'Zipping…');
  assert.isTrue(button('Add files…')!.disabled);
  assert.isTrue(button('Clear the list')!.disabled);
  assert.isNotNull(container.querySelector('progress'));

  send({ kind: 'progress', outSeconds: null, fraction: 0.5, done: false });
  assert.equal(status(), 'Zipping: 50%');
  send({ kind: 'validating' });
  assert.equal(status(), 'Checking the zip…');
  send({ kind: 'finished', name: 'photos.zip', note: '1 link was left out: links are never followed.' });
  assert.equal(status(), 'Saved photos.zip next to photos. 1 link was left out: links are never followed.');
  assert.isNull(container.querySelector('progress'));

  await act(async () => button('Show in folder')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['show_conversion_output', { job: 12 }]);

  // A new choice clears the outcome.
  rust({ choose_zip_items: { ...CHOSEN, version: 5 } });
  await act(async () => button('Add files…')!.click());
  assert.isUndefined(button('Show in folder'));
  assert.equal(status(), '');
});

test('a pick that keeps nothing leaves a finished zip as it was', async () => {
  rust();
  render();
  await act(async () => button('Add folders…')!.click());
  await act(async () => button('Zip')!.click());
  send({ kind: 'finished', name: 'photos.zip' });
  assert.equal(status(), 'Saved photos.zip next to photos.');

  // Rust keeps the choice and its version when nothing picked could be added.
  rust({ choose_zip_items: { ...CHOSEN, skipped: '1 item skipped: 1 linked item' } });
  await act(async () => button('Add files…')!.click());
  assert.equal(status(), 'Saved photos.zip next to photos.');
  assert.isDefined(button('Show in folder'));
  assert.include(container.textContent, '1 item skipped: 1 linked item');
});

test('a zip can be cancelled once Rust has claimed it', async () => {
  rust({ cancel_conversion: true });
  render();
  await act(async () => button('Add folders…')!.click());
  await act(async () => button('Zip')!.click());
  await act(async () => button('Cancel')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['cancel_conversion', { job: 12 }]);
  assert.equal(status(), 'Cancelling…');
  send({ kind: 'cancelled', cleaned: true });
  assert.equal(status(), 'Zip cancelled. No zip was kept.');
  assert.isUndefined(button('Show in folder'));
  assert.isFalse(button('Zip')!.disabled);
});

test('what Rust refuses is said', async () => {
  rust({ start_zip: new Error('The chosen files and folders changed. Zip them again.') });
  render();
  await act(async () => button('Add folders…')!.click());
  await act(async () => button('Zip')!.click());
  assert.equal(status(), 'The chosen files and folders changed. Zip them again.');
  assert.isFalse(button('Zip')!.disabled);

  rust({ choose_zip_items: new Error('The file dialog is already open.') });
  await act(async () => button('Add files…')!.click());
  assert.equal(container.querySelector('[role="alert"]')?.textContent, 'The file dialog is already open.');
});

test('what Convertit says itself follows a change of language', async () => {
  const page = (locale: Locale) => (
    <I18nProvider locale={locale}>
      <ZipPanel desktop />
    </I18nProvider>
  );
  const alert = () => container.querySelector('[role="alert"]')?.textContent;
  invoke.mockImplementation(async (command: string) => {
    if (command === 'start_zip') throw new Error('no answer');
    return { choose_zip_items: CHOSEN }[command];
  });
  act(() => root.render(page('en')));
  await act(async () => button('Add folders…')!.click());
  await act(async () => button('Zip')!.click());
  assert.equal(alert(), 'Zipping could not start.');
  assert.equal(status(), '');
  assert.isFalse(button('Zip')!.disabled);

  act(() => root.render(page('ar')));
  assert.equal(alert(), 'تعذّر بدء الحزم.');
  assert.equal(container.querySelector('.files')?.getAttribute('aria-label'), 'عنصران للحزم في ملف zip');
});
