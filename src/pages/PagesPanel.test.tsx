// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, assert, beforeEach, test, vi } from 'vitest';
import { axeProblems } from '../testing/axe';
import type { FileDetail } from '../convert/inspection';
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

const { PagesPanel } = await import('./PagesPanel');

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
    // Even after a failed check, so no React root is left for the next test.
    act(() => root.unmount());
    container.remove();
  }
});

const pdf = (pages: number): FileDetail => ({ pdf: { pages, repaired: false } });
const song: FileDetail = {
  summary: { container: 'mov', durationSeconds: 10, hasVideo: false, audio: [], subtitles: [] },
};

function respond(job: number | Promise<number>) {
  invoke.mockImplementation(async (command: string) => {
    if (command === 'start_pdf_edit') return job;
    return true;
  });
}

function render(
  props: {
    names?: string[];
    details?: (FileDetail | undefined)[];
    selection?: number;
    unreadable?: string | null;
    onEnded?: () => void;
  } = {},
) {
  const names = props.names ?? ['report.pdf'];
  act(() =>
    root.render(
      <PagesPanel
        desktop
        selection={props.selection ?? 1}
        generation={7}
        names={names}
        details={props.details ?? names.map(() => pdf(9))}
        unreadable={props.unreadable}
        onEnded={props.onEnded}
      />,
    ),
  );
}

const button = (label: string) => [...container.querySelectorAll('button')].find((item) => item.textContent === label);
const field = (label: string) =>
  [...container.querySelectorAll('label')]
    .find((item) => item.querySelector('span')?.firstChild?.textContent === label)!
    .querySelector<HTMLInputElement | HTMLSelectElement>('input, select')!;
const reason = () => container.querySelector('.row .hint')?.textContent ?? null;
const status = () => container.querySelector('.job-status')?.textContent;
const plan = () =>
  [...container.querySelectorAll('.hint')].map((item) => item.textContent).find((text) => text?.startsWith('Makes'));
const pagesError = () => container.querySelector('[data-error][id]')?.textContent ?? null;
const send = (event: ConvertEvent) => act(() => sent!(event));
const call = () => invoke.mock.calls.find((item) => item[0] === 'start_pdf_edit')!;

function type(input: HTMLInputElement | HTMLSelectElement, value: string) {
  act(() => {
    const prototype = input instanceof HTMLSelectElement ? HTMLSelectElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event(input instanceof HTMLSelectElement ? 'change' : 'input', { bubbles: true }));
  });
}

function choose(label: string) {
  act(() => field(label).click());
}

test('rotates every page by default, says what it makes, and can show it', async () => {
  respond(5);
  const ended = vi.fn();
  render({ onEnded: ended });
  assert.include(container.textContent, 'PDF · 9 pages');
  assert.isTrue((field('Rotate') as HTMLInputElement).checked);
  assert.isTrue((field('90° clockwise') as HTMLInputElement).checked);
  assert.equal(field('Pages').getAttribute('placeholder'), 'All');
  assert.equal(plan(), 'Makes report rotated.pdf with 9 pages.');
  assert.isNull(reason());

  choose('90° counterclockwise');
  type(field('Pages'), '2-3');
  await act(async () => button('Rotate pages')!.click());
  assert.deepEqual(
    { ...call()[1], channel: undefined },
    { generation: 7, index: 0, edit: { rotate: 270 }, pages: '2-3', channel: undefined },
  );
  assert.equal(status(), 'Reading the PDF…');
  assert.isTrue(field('Pages').matches(':disabled'));
  assert.isFalse(button('Cancel')!.disabled);
  send({ kind: 'cutting' });
  assert.equal(status(), 'Writing the new PDF…');
  send({ kind: 'validating' });
  assert.equal(status(), 'Checking the new PDF…');
  send({ kind: 'finished', name: 'report rotated.pdf' });
  assert.equal(status(), 'Saved report rotated.pdf next to the original.');
  assert.equal(ended.mock.calls.length, 1);
  assert.isNull(button('Cancel') ?? null);

  await act(async () => button('Show in folder')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['show_conversion_output', { job: 5 }]);

  // Changing what would be made clears the result.
  type(field('Pages'), '2');
  assert.equal(status(), '');
  assert.isNull(button('Show in folder') ?? null);
});

test('deletes the pages typed, and shows how many are left', async () => {
  respond(6);
  render();
  choose('Delete pages');
  assert.deepEqual(
    [...container.querySelectorAll('legend')].map((item) => item.textContent),
    ['Change'],
  );
  assert.equal(field('Pages').getAttribute('placeholder'), '1-3, 5');
  assert.equal(pagesError(), 'Type the pages to delete.');
  assert.isTrue(button('Delete pages')!.disabled);

  type(field('Pages'), '1-3, 2');
  assert.isNull(pagesError());
  assert.equal(plan(), 'Makes report pages deleted.pdf with 6 pages.');
  await act(async () => button('Delete pages')!.click());
  assert.deepEqual({ ...call()[1], channel: undefined }, {
    generation: 7,
    index: 0,
    edit: 'delete',
    pages: '1-3, 2',
    channel: undefined,
  });
  send({ kind: 'cancelled', cleaned: true });
  assert.equal(status(), 'Cancelled. No new PDF was kept.');
});

test('refuses to delete every page, and names a page that is not there', () => {
  render();
  choose('Delete pages');
  type(field('Pages'), '9-1');
  assert.equal(pagesError(), 'A PDF needs at least one page, so not every page can be deleted.');
  assert.equal(field('Pages').getAttribute('aria-invalid'), 'true');
  assert.isTrue(button('Delete pages')!.disabled);
  type(field('Pages'), '10');
  assert.equal(pagesError(), 'There is no page 10: this PDF has 9 pages.');
  assert.isNull(plan() ?? null);
  assert.isFalse(invoke.mock.calls.some((item) => item[0] === 'start_pdf_edit'));
});

test('extracts the pages in the order typed, repeats included', async () => {
  respond(8);
  render({ names: ['a.pdf', 'scan.final.pdf'], details: [pdf(2), pdf(5)] });
  type(field('PDF to change'), '1');
  assert.include(container.textContent, 'PDF · 5 pages');
  choose('Extract pages');
  type(field('Pages'), '5-4, 1, 1');
  assert.equal(plan(), 'Makes scan.final pages extracted.pdf with 4 pages.');
  await act(async () => button('Extract pages')!.click());
  assert.deepEqual({ ...call()[1], channel: undefined }, {
    generation: 7,
    index: 1,
    edit: 'extract',
    pages: '5-4, 1, 1',
    channel: undefined,
  });
  send({ kind: 'failed', message: 'This PDF needs a password.', cleaned: true });
  assert.equal(status(), 'This PDF needs a password.');
  assert.isFalse(button('Extract pages')!.disabled);
});

test('says why a file that is not a readable PDF cannot be changed', () => {
  render({ names: ['song.m4a'], details: [song] });
  assert.equal(reason(), 'Choose a PDF to change its pages.');
  assert.isTrue(button('Rotate pages')!.disabled);
  assert.isNull(container.querySelector('fieldset'));

  render({ names: ['locked.pdf'], details: [{ error: 'This PDF needs a password.' }], selection: 2 });
  assert.equal(reason(), 'This PDF needs a password.');

  render({ names: ['new.pdf'], details: [undefined], selection: 3 });
  assert.equal(reason(), 'Wait until this file has been read.');
});

test('a change Rust refuses to start says why', async () => {
  invoke.mockRejectedValue('Choose the file again: the chosen files changed.');
  render();
  await act(async () => button('Rotate pages')!.click());
  assert.equal(status(), 'Choose the file again: the chosen files changed.');
  assert.isFalse(button('Rotate pages')!.disabled);
});

test('cancel names the running change, and says when it cannot', async () => {
  respond(9);
  render();
  await act(async () => button('Rotate pages')!.click());
  invoke.mockRejectedValueOnce('This change has already ended.');
  await act(async () => button('Cancel')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['cancel_conversion', { job: 9 }]);
  assert.equal(container.querySelector('[role="alert"]')?.textContent, 'This change has already ended.');
  assert.isFalse(button('Cancel')!.disabled);
});

test('a new selection goes back to its first file while a change keeps running', async () => {
  respond(4);
  render({ names: ['a.pdf', 'b.pdf'] });
  type(field('PDF to change'), '1');
  await act(async () => button('Rotate pages')!.click());
  render({ names: ['c.pdf', 'd.pdf'], selection: 2 });
  assert.equal((field('PDF to change') as HTMLSelectElement).value, '0');
  assert.equal(status(), 'Reading the PDF…');
  send({ kind: 'finished', name: 'b rotated.pdf' });
  assert.equal(status(), 'Saved b rotated.pdf next to the original.');
});

test('events from an earlier change are ignored', async () => {
  respond(1);
  render();
  await act(async () => button('Rotate pages')!.click());
  const first = sent!;
  send({ kind: 'finished', name: 'report rotated.pdf' });
  respond(2);
  await act(async () => button('Rotate pages')!.click());
  assert.notEqual(sent, first);
  act(() => first({ kind: 'failed', message: 'Old news.', cleaned: true }));
  assert.equal(status(), 'Reading the PDF…');
  send({ kind: 'finished', name: 'report rotated (2).pdf' });
  await act(async () => button('Show in folder')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['show_conversion_output', { job: 2 }]);
});

test('Cancel waits for the job ID, and a change that ends first still shows its folder', async () => {
  let claim!: (job: number) => void;
  respond(new Promise<number>((resolve) => (claim = resolve)));
  render();
  await act(async () => button('Rotate pages')!.click());
  assert.isTrue(button('Cancel')!.disabled);
  send({ kind: 'finished', name: 'report rotated.pdf' });
  assert.equal(status(), 'Saved report rotated.pdf next to the original.');
  // No job ID yet, so nothing to show.
  assert.isNull(button('Show in folder') ?? null);
  await act(async () => claim(3));
  assert.isNull(button('Cancel') ?? null);
  await act(async () => button('Show in folder')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['show_conversion_output', { job: 3 }]);
});

test('a change that ends while Cancel is pending says how it ended', async () => {
  respond(4);
  render();
  await act(async () => button('Rotate pages')!.click());
  let answer!: (done: boolean) => void;
  invoke.mockImplementationOnce(() => new Promise<boolean>((resolve) => (answer = resolve)));
  await act(async () => button('Cancel')!.click());
  assert.equal(status(), 'Cancelling…');
  assert.isTrue(button('Cancelling…')!.disabled);
  send({ kind: 'cancelled', cleaned: true });
  await act(async () => answer(true));
  assert.equal(status(), 'Cancelled. No new PDF was kept.');
  assert.isFalse(button('Rotate pages')!.disabled);

  // The next change can be cancelled again.
  await act(async () => button('Rotate pages')!.click());
  assert.equal(button('Cancel')!.textContent, 'Cancel');
});
