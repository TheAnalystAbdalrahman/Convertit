// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, assert, beforeEach, test, vi } from 'vitest';
import { axeProblems } from '../testing/axe';
import type { ChecksumUpdate } from './model';

const invoke = vi.fn();
let send: ((update: ChecksumUpdate) => void) | null = null;
vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => invoke(...args),
  Channel: class {
    constructor(handler: (update: ChecksumUpdate) => void) {
      send = handler;
    }
  },
}));

const { ChecksumsPanel } = await import('./ChecksumsPanel');

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const ABC = 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad';
const EMPTY = 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855';

let container: HTMLDivElement;
let root: Root;
/** Ends the pending `compute_checksums` call, as Rust does once the run is over. */
let finishRun: () => void = () => {};

beforeEach(() => {
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  send = null;
  invoke.mockReset();
  invoke.mockImplementation(async (command: string) => {
    switch (command) {
      case 'choose_checksum_files':
        return { kind: 'chosen', names: ['abc.txt', 'empty.txt', 'cloud.docx'], skipped: '1 item skipped: 1 folder', version: 3 };
      case 'open_checksum_list':
        return {
          kind: 'listed',
          names: ['ubuntu.iso', 'sub/notes.txt', 'gone.zip'],
          expected: [ABC, ABC, EMPTY],
          unreadableLines: 2,
          version: 4,
        };
      case 'export_checksums':
        return { kind: 'saved', count: 2, name: 'SHA256SUMS.txt' };
      case 'compute_checksums':
        return new Promise<void>((resolve) => {
          finishRun = resolve;
        });
      default:
        return undefined;
    }
  });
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

const button = (name: string) =>
  [...container.querySelectorAll('button')].find((item) => item.textContent === name)!;
const statuses = () => [...container.querySelectorAll('[role="status"]')].map((item) => item.textContent);
const items = () => [...container.querySelectorAll('.checksum-list li')].map((item) => item.textContent);
const input = () => container.querySelector<HTMLInputElement>('.checksum-expected input')!;

async function click(name: string) {
  await act(async () => button(name).click());
}

function emit(...updates: ChecksumUpdate[]) {
  act(() => {
    for (const update of updates) send!(update);
  });
}

function type(text: string) {
  act(() => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
    setter.call(input(), text);
    input().dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function chooseAndCalculate() {
  act(() => root.render(<ChecksumsPanel desktop />));
  await click('Choose files');
  await click('Calculate checksums');
}

test('chosen files are calculated with progress, and each shows its checksum or why not', async () => {
  await chooseAndCalculate();
  assert.include(statuses()[0], '3 files chosen. 1 item skipped: 1 folder.');
  const [, args] = invoke.mock.calls.find(([command]) => command === 'compute_checksums')!;
  assert.strictEqual(args.version, 3);
  assert.ok(args.run >= 1);

  emit({ kind: 'started', count: 3, totalBytes: 2 * 1024 * 1024 });
  emit({ kind: 'progress', index: 0, doneBytes: 1024 * 1024 });
  assert.include(container.textContent, 'Read 1.0 MB of 2.0 MB');
  assert.strictEqual(container.querySelector('progress')?.getAttribute('aria-label'), 'Checksum progress');
  assert.ok(button('Stop'));

  emit(
    { kind: 'file', index: 0, sha256: ABC, error: null },
    { kind: 'file', index: 1, sha256: EMPTY, error: null },
    { kind: 'file', index: 2, sha256: null, error: 'This file is only in OneDrive online.' },
    { kind: 'done' },
  );
  await act(async () => finishRun());
  assert.deepEqual(items(), [`abc.txt${ABC}`, `empty.txt${EMPTY}`, 'cloud.docxThis file is only in OneDrive online.']);
  assert.include(statuses(), 'Calculated 2 files; 1 could not be checked.');
  assert.isNull(container.querySelector('progress'));
});

test('a pasted checksum is compared with each file, ignoring case and spaces', async () => {
  await chooseAndCalculate();
  emit(
    { kind: 'started', count: 3, totalBytes: 3 },
    { kind: 'file', index: 0, sha256: ABC, error: null },
    { kind: 'file', index: 1, sha256: EMPTY, error: null },
    { kind: 'file', index: 2, sha256: null, error: 'The file could not be read.' },
    { kind: 'done' },
  );
  await act(async () => finishRun());

  type(`  ${ABC.toUpperCase()}  `);
  assert.deepEqual(
    [...container.querySelectorAll('.checksum-compared')].map((item) => item.textContent),
    ['Matches', 'Does not match'],
  );
  assert.include(statuses(), 'Calculated 2 files; 1 could not be checked. 1 of 2 match the expected checksum.');

  type('not a checksum');
  assert.strictEqual(input().getAttribute('aria-invalid'), 'true');
  assert.include(container.textContent, 'A SHA-256 checksum has 64 characters');
  assert.lengthOf(container.querySelectorAll('.checksum-compared'), 0);
});

test('a checksum file lists the files to check, and each is compared with its own checksum', async () => {
  act(() => root.render(<ChecksumsPanel desktop />));
  type(EMPTY);
  await click('Open checksum file');
  assert.include(statuses()[0], 'The checksum file lists 3 files. 2 lines were not understood and skipped.');
  assert.isTrue(input().disabled);
  assert.include(container.textContent, 'Each file is compared with the checksum the checksum file lists for it.');

  await click('Calculate checksums');
  assert.strictEqual(invoke.mock.calls.at(-1)![1].version, 4);
  emit(
    { kind: 'started', count: 3, totalBytes: 6 },
    { kind: 'file', index: 0, sha256: ABC, error: null },
    { kind: 'file', index: 1, sha256: EMPTY, error: null },
    { kind: 'file', index: 2, sha256: null, error: 'This file was not found.' },
    { kind: 'done' },
  );
  await act(async () => finishRun());
  assert.deepEqual(
    [...container.querySelectorAll('.checksum-compared')].map((item) => item.textContent),
    ['Matches', 'Does not match'],
  );
  assert.include(items()[2], 'This file was not found.');
  assert.include(statuses(), 'Calculated 2 files; 1 could not be checked. 1 of 2 match the checksum file.');

  // Choosing files again goes back to comparing with the pasted checksum.
  await click('Choose files');
  assert.isFalse(input().disabled);
});

test('the checksums found can be saved as a checksum list once the run is over', async () => {
  await chooseAndCalculate();
  emit({ kind: 'started', count: 3, totalBytes: 3 }, { kind: 'file', index: 0, sha256: ABC, error: null });
  assert.isUndefined(button('Save checksum list'));
  emit(
    { kind: 'file', index: 1, sha256: EMPTY, error: null },
    { kind: 'file', index: 2, sha256: null, error: 'The file could not be read.' },
    { kind: 'done' },
  );
  await act(async () => finishRun());

  await click('Save checksum list');
  assert.deepEqual(invoke.mock.calls.at(-1), ['export_checksums', { version: 3 }]);
  assert.include(statuses(), 'Saved the checksums of 2 files in SHA256SUMS.txt.');

  invoke.mockResolvedValueOnce({ kind: 'cancelled' });
  await click('Save checksum list');
  assert.include(statuses(), 'Dialog cancelled. Nothing was saved.');

  invoke.mockRejectedValueOnce("Choose another name: the checksum list can't replace a file being checked.");
  await click('Save checksum list');
  assert.include(statuses(), "Choose another name: the checksum list can't replace a file being checked.");

  // A new calculation clears the old message.
  await click('Calculate checksums');
  assert.notInclude(statuses(), "Choose another name: the checksum list can't replace a file being checked.");
});

test('Stop asks Rust to stop this run, and says how far it got', async () => {
  await chooseAndCalculate();
  type(ABC);
  const run = invoke.mock.calls.find(([command]) => command === 'compute_checksums')![1].run;
  emit({ kind: 'started', count: 3, totalBytes: 9 }, { kind: 'file', index: 0, sha256: ABC, error: null });
  await click('Stop');
  assert.deepEqual(invoke.mock.calls.at(-1), ['cancel_checksums', { run }]);
  assert.ok(button('Stopping…').disabled);

  emit({ kind: 'cancelled' });
  await act(async () => finishRun());
  assert.include(statuses(), 'Stopped. 1 file finished before you stopped.');
  // The finished file is still compared, but the run is not reported as complete.
  assert.deepEqual(
    [...container.querySelectorAll('.checksum-compared')].map((item) => item.textContent),
    ['Matches'],
  );
  type(EMPTY);
  assert.include(statuses(), 'Stopped. 1 file finished before you stopped.');
  assert.isFalse(button('Calculate checksums').disabled);
  assert.isFalse(button('Choose files').disabled);
});

test('choosing again is blocked while calculating, and a failed choice keeps the files', async () => {
  await chooseAndCalculate();
  assert.isTrue(button('Choose files').disabled);
  emit({ kind: 'done' });
  await act(async () => finishRun());

  invoke.mockRejectedValueOnce('The file dialog is already open.');
  await click('Choose files');
  assert.include(statuses()[0], 'The file dialog is already open. Previous files kept.');
  assert.lengthOf(items(), 3);
});

test('an error starting the run is shown, and the page can try again', async () => {
  act(() => root.render(<ChecksumsPanel desktop />));
  await click('Choose files');
  invoke.mockRejectedValueOnce('The chosen files changed. Calculate again.');
  await click('Calculate checksums');
  assert.include(statuses(), 'The chosen files changed. Calculate again.');
  assert.isFalse(button('Calculate checksums').disabled);
});

test('the browser preview has nothing to calculate', () => {
  act(() => root.render(<ChecksumsPanel desktop={false} />));
  assert.isTrue(button('Choose files').disabled);
  assert.isTrue(button('Calculate checksums').disabled);
  assert.include(container.textContent, 'Files are only read, never changed.');
});
