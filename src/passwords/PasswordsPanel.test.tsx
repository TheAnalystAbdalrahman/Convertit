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

const { PasswordsPanel } = await import('./PasswordsPanel');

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
const LOCKED = 'This PDF is protected by a password, so Convertit cannot open it.';
const locked: FileDetail = { error: LOCKED };
const song: FileDetail = {
  summary: { container: 'mov', durationSeconds: 10, hasVideo: false, audio: [], subtitles: [] },
};

function respond(job: number | Promise<number>) {
  invoke.mockImplementation(async (command: string) => {
    if (command === 'start_pdf_protect' || command === 'start_pdf_unlock') return job;
    return true;
  });
}

function render(
  props: {
    names?: string[];
    details?: (FileDetail | undefined)[];
    selection?: number;
    onEnded?: () => void;
  } = {},
) {
  const names = props.names ?? ['report.pdf'];
  act(() =>
    root.render(
      <PasswordsPanel
        desktop
        selection={props.selection ?? 1}
        generation={7}
        names={names}
        details={props.details ?? names.map(() => pdf(9))}
        onEnded={props.onEnded}
      />,
    ),
  );
}

const button = (label: string) => [...container.querySelectorAll('button')].find((item) => item.textContent === label);
const label = (text: string) =>
  [...container.querySelectorAll('label')].find((item) => item.querySelector('span')?.firstChild?.textContent === text);
const field = (text: string) => label(text)!.querySelector<HTMLInputElement | HTMLSelectElement>('input, select')!;
const input = (text: string) => field(text) as HTMLInputElement;
const reason = () => container.querySelector('.row .hint')?.textContent ?? null;
const status = () => container.querySelector('.job-status')?.textContent;
const errors = () => [...container.querySelectorAll('p[data-error]')].map((item) => item.textContent);
const send = (event: ConvertEvent) => act(() => sent!(event));
const call = (command: string) => invoke.mock.calls.find((item) => item[0] === command)!;
const started = () => invoke.mock.calls.filter((item) => String(item[0]).startsWith('start_')).length;

function type(target: HTMLInputElement | HTMLSelectElement, value: string) {
  act(() => {
    const prototype = target instanceof HTMLSelectElement ? HTMLSelectElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(prototype, 'value')!.set!.call(target, value);
    target.dispatchEvent(new Event(target instanceof HTMLSelectElement ? 'change' : 'input', { bubbles: true }));
  });
}

function click(text: string) {
  act(() => input(text).click());
}

test('adds a password typed twice, allowing what was chosen, and forgets it once sent', async () => {
  respond(5);
  const ended = vi.fn();
  render({ onEnded: ended });
  assert.include(container.textContent, 'PDF · 9 pages');
  assert.isTrue(input('Add a password').checked);
  assert.equal(input('New password').type, 'password');
  assert.equal(input('Type the new password again').type, 'password');
  assert.equal(input('New password').autocomplete, 'new-password');
  assert.deepEqual(
    ['Print it', 'Copy its text and pictures', 'Change its pages, comments and forms'].map((text) => input(text).checked),
    [true, true, true],
  );
  assert.equal(reason(), 'Type a password.');
  assert.isTrue(button('Add the password')!.disabled);

  type(input('New password'), 'two words');
  assert.equal(reason(), 'Type the new password again to confirm it.');
  assert.deepEqual(errors(), []);
  type(input('Type the new password again'), 'two word');
  assert.deepEqual(errors(), ['The two passwords are not the same.']);
  assert.equal(input('Type the new password again').getAttribute('aria-invalid'), 'true');
  assert.isTrue(button('Add the password')!.disabled);
  type(input('Type the new password again'), 'two words');
  assert.deepEqual(errors(), []);
  assert.isNull(input('Type the new password again').getAttribute('aria-invalid'));
  assert.isNull(reason());
  assert.include(container.textContent, 'Makes report protected.pdf.');

  click('Copy its text and pictures');
  await act(async () => button('Add the password')!.click());
  assert.deepEqual(
    { ...call('start_pdf_protect')[1], channel: undefined },
    {
      generation: 7,
      index: 0,
      password: 'two words',
      permissions: { print: true, copy: false, edit: true },
      channel: undefined,
    },
  );
  // The page keeps no copy of the password once Rust has it.
  assert.equal(input('New password').value, '');
  assert.equal(input('Type the new password again').value, '');
  assert.isTrue(input('New password').matches(':disabled'));
  assert.equal(status(), 'Reading the PDF…');
  send({ kind: 'cutting' });
  assert.equal(status(), 'Writing the new PDF…');
  send({ kind: 'validating' });
  assert.equal(status(), 'Checking the new PDF…');
  send({ kind: 'finished', name: 'report protected.pdf' });
  assert.equal(status(), 'Saved report protected.pdf next to the original.');
  assert.equal(ended.mock.calls.length, 1);

  await act(async () => button('Show in folder')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['show_conversion_output', { job: 5 }]);
  // A new job asks for the password again.
  assert.equal(reason(), 'Type a password.');
});

test('the passwords can be shown while typing them', () => {
  render();
  click('Show the passwords');
  assert.equal(input('New password').type, 'text');
  assert.equal(input('Type the new password again').type, 'text');
  click('Show the passwords');
  assert.equal(input('New password').type, 'password');
});

test('says under the field why a password cannot be used', () => {
  render();
  const field = input('New password');
  type(field, `tab${String.fromCodePoint(9)}here`);
  assert.deepEqual(errors(), ['A password cannot hold line breaks, tabs or other control characters.']);
  assert.equal(field.getAttribute('aria-invalid'), 'true');
  const described = field.getAttribute('aria-describedby')!.split(' ');
  assert.include(document.getElementById(described[0])!.textContent, 'control characters');
  assert.include(document.getElementById(described[1])!.textContent, 'Up to 127 English letters');

  type(field, 'a'.repeat(128));
  type(input('Type the new password again'), 'a'.repeat(128));
  assert.deepEqual(errors(), [
    'This password is too long. A PDF password can be up to 127 bytes: 127 English letters, or about 60 Arabic ones.',
  ]);
  assert.isTrue(button('Add the password')!.disabled);
  assert.equal(started(), 0);
});

test('removes the password of a PDF that cannot be opened without it', async () => {
  respond(6);
  render({ names: ['locked.pdf'], details: [locked] });
  // Adding one needs a PDF that can be read.
  assert.equal(reason(), LOCKED);
  assert.isUndefined(label('New password'));

  click('Remove the password');
  // Rust's reason is about opening the file, which removing the password is for.
  assert.notInclude(container.textContent, LOCKED);
  assert.isUndefined(label('Type the new password again'));
  assert.isUndefined(label('Print it'));
  assert.equal(input('Password').type, 'password');
  assert.equal(input('Password').autocomplete, 'off');
  assert.include(container.textContent, 'type its owner password');
  assert.equal(reason(), 'Type a password.');

  type(input('Password'), 'open sesame');
  assert.include(container.textContent, 'Makes locked unlocked.pdf.');
  await act(async () => button('Remove the password')!.click());
  assert.deepEqual(
    { ...call('start_pdf_unlock')[1], channel: undefined },
    { generation: 7, index: 0, password: 'open sesame', channel: undefined },
  );
  assert.equal(input('Password').value, '');
  send({ kind: 'failed', message: 'The password is wrong, so nothing was written.', cleaned: true });
  assert.equal(status(), 'The password is wrong, so nothing was written.');
  assert.equal(reason(), 'Type a password.');
});

test('removes the password of a PDF that opens but is restricted', async () => {
  respond(7);
  render({ names: ['a.pdf', 'b.pdf'], details: [pdf(1), pdf(3)] });
  type(field('PDF to change'), '1');
  click('Remove the password');
  assert.include(container.textContent, 'PDF · 3 pages');
  type(input('Password'), 'owner');
  await act(async () => button('Remove the password')!.click());
  assert.deepEqual(
    { ...call('start_pdf_unlock')[1], channel: undefined },
    { generation: 7, index: 1, password: 'owner', channel: undefined },
  );
  send({ kind: 'finished', name: 'b unlocked.pdf' });
  assert.equal(status(), 'Saved b unlocked.pdf next to the original.');
});

test('says why a file cannot be used, in either change', () => {
  render({ names: ['song.m4a'], details: [song] });
  assert.equal(reason(), 'Choose a PDF to add or remove its password.');
  assert.isUndefined(label('New password'));
  click('Remove the password');
  assert.equal(reason(), 'Choose a PDF to add or remove its password.');
  assert.isUndefined(label('Password'));

  // A file that is not named as a PDF is not one, even when it cannot be read.
  render({ names: ['broken.mp4'], details: [{ error: 'The file is damaged.' }], selection: 2 });
  assert.equal(reason(), 'Choose a PDF to add or remove its password.');

  render({ names: ['new.pdf'], details: [undefined], selection: 3 });
  assert.equal(reason(), 'Wait until this file has been read.');
  click('Add a password');
  assert.equal(reason(), 'Wait until this file has been read.');
  assert.isTrue(button('Add the password')!.disabled);
});

test('a new selection or another file forgets the passwords typed', () => {
  render({ names: ['a.pdf', 'b.pdf'] });
  type(input('New password'), 'secret');
  type(input('Type the new password again'), 'secret');
  type(field('PDF to change'), '1');
  assert.equal(input('New password').value, '');
  assert.equal(input('Type the new password again').value, '');

  type(input('New password'), 'secret');
  render({ names: ['c.pdf'], selection: 2 });
  assert.equal(input('New password').value, '');

  // Changing to Remove keeps the password but not its confirmation.
  type(input('New password'), 'secret');
  type(input('Type the new password again'), 'secret');
  click('Remove the password');
  assert.equal(input('Password').value, 'secret');
  click('Add a password');
  assert.equal(input('Type the new password again').value, '');
});

test('a job Rust refuses to start says why', async () => {
  invoke.mockRejectedValue('Choose the file again: the chosen files changed.');
  render();
  type(input('New password'), 'secret');
  type(input('Type the new password again'), 'secret');
  await act(async () => button('Add the password')!.click());
  assert.equal(status(), 'Choose the file again: the chosen files changed.');
});

test('cancel names the running job, and says when it cannot', async () => {
  respond(9);
  render();
  click('Remove the password');
  type(input('Password'), 'secret');
  await act(async () => button('Remove the password')!.click());
  invoke.mockRejectedValueOnce('This job has already ended.');
  await act(async () => button('Cancel')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['cancel_conversion', { job: 9 }]);
  assert.equal(container.querySelector('[role="alert"]')?.textContent, 'This job has already ended.');
  assert.isFalse(button('Cancel')!.disabled);
  send({ kind: 'cancelled', cleaned: true });
  assert.equal(status(), 'Cancelled. No new PDF was kept.');
});
