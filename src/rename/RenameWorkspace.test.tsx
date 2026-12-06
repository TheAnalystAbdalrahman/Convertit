// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, assert, beforeEach, test, vi } from 'vitest';
import { axeProblems } from '../testing/axe';
import type { Preview, PreviewRow, RowStatus } from './model';

const invoke = vi.fn();
vi.mock('@tauri-apps/api/core', () => ({ invoke: (...args: unknown[]) => invoke(...args) }));

const { PreviewTable, RenameWorkspace } = await import('./RenameWorkspace');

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
    // Even after a failed check, so no React root is left for the next test.
    act(() => root.unmount());
    container.remove();
  }
});

function rows(count: number, status: RowStatus = 'ready'): PreviewRow[] {
  return Array.from({ length: count }, (_, i) => ({
    original: `IMG_${i}.jpg`,
    proposed: `${i}.jpg`,
    status,
    reason: null,
  }));
}

function preview(list: PreviewRow[], unlistedFolders = 0): Preview {
  return {
    rows: list,
    canApply: unlistedFolders === 0 && list.some((row) => row.status === 'ready'),
    unlistedFolders,
    version: 4,
  };
}

const grid = () => container.querySelector<HTMLElement>('[role="grid"]')!;
const body = () => container.querySelectorAll<HTMLElement>('[role="rowgroup"]')[1];
const selected = () => container.querySelector<HTMLElement>('[aria-selected="true"]');
const bodyRows = () => body().querySelectorAll('[role="row"]');
const hint = () => container.querySelector('.hint:last-child')?.textContent;

function press(key: string) {
  act(() => {
    grid().dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true }));
  });
}

test('the preview table renders only the visible window of a long list', () => {
  act(() => root.render(<PreviewTable preview={preview(rows(500))} />));
  assert.strictEqual(grid().getAttribute('aria-rowcount'), '501');
  assert.ok(bodyRows().length <= 16, `rendered ${bodyRows().length} rows`);
  assert.strictEqual(selected()?.getAttribute('aria-rowindex'), '2');
  assert.strictEqual(grid().getAttribute('aria-activedescendant'), selected()?.id);
});

test('arrow, page, Home and End keys move the active row and scroll it into view', () => {
  act(() => root.render(<PreviewTable preview={preview(rows(500))} />));
  press('ArrowDown');
  assert.strictEqual(selected()?.textContent?.startsWith('IMG_1.jpg'), true);
  press('ArrowUp');
  press('ArrowUp');
  assert.strictEqual(selected()?.textContent?.startsWith('IMG_0.jpg'), true);
  press('PageDown');
  assert.strictEqual(selected()?.textContent?.startsWith('IMG_9.jpg'), true);
  press('End');
  assert.strictEqual(selected()?.textContent?.startsWith('IMG_499.jpg'), true);
  assert.strictEqual(body().scrollTop, 500 * 32 - 320);
  assert.strictEqual(grid().getAttribute('aria-activedescendant'), selected()?.id);
  press('PageUp');
  assert.strictEqual(selected()?.textContent?.startsWith('IMG_490.jpg'), true);
  press('Home');
  assert.strictEqual(selected()?.textContent?.startsWith('IMG_0.jpg'), true);
  assert.strictEqual(body().scrollTop, 0);
});

test('the grid stops naming the active row once scrolling unmounts it', () => {
  act(() => root.render(<PreviewTable preview={preview(rows(500))} />));
  act(() => {
    body().scrollTop = 200 * 32;
    body().dispatchEvent(new Event('scroll'));
  });
  assert.strictEqual(selected(), null);
  assert.strictEqual(grid().hasAttribute('aria-activedescendant'), false);
});

async function settle() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 200));
  });
}

async function choose(result: Preview | Error) {
  invoke.mockImplementation(async (command: string) => {
    if (command === 'choose_rename_files') return { kind: 'chosen', count: 1, skipped: null };
    if (result instanceof Error) throw 'The preview failed.';
    return result;
  });
  const button = [...container.querySelectorAll('button')].find(
    (item) => item.textContent === 'Choose files',
  )!;
  await act(async () => button.click());
  await settle();
}

test('an all-unchanged preview asks for a rule instead of reporting conflicts', async () => {
  act(() => root.render(<RenameWorkspace desktop />));
  await choose(preview(rows(5, 'unchanged')));
  assert.strictEqual(hint(), 'No name changes yet. Add or edit a rule.');
  await choose(preview([...rows(2), ...rows(1, 'conflict')]));
  assert.strictEqual(hint(), 'Fix every conflict and invalid name first.');
  await choose(preview(rows(2), 1));
  assert.strictEqual(hint(), 'Renaming is blocked until every folder can be checked.');
});

test('a new selection resets the table and a failed preview hides the old one', async () => {
  act(() => root.render(<RenameWorkspace desktop />));
  await choose(preview(rows(500)));
  press('End');
  assert.strictEqual(selected()?.textContent?.startsWith('IMG_499.jpg'), true);

  await choose(preview(rows(5)));
  assert.strictEqual(selected()?.textContent?.startsWith('IMG_0.jpg'), true);
  assert.strictEqual(body().scrollTop, 0);

  await choose(new Error());
  assert.strictEqual(container.querySelector('[role="grid"]'), null);
  assert.ok(container.textContent?.includes('The preview failed.'));
});

test('returning to a hidden table restores its scroll position', () => {
  const list = preview(rows(500));
  act(() => root.render(<PreviewTable preview={list} visible />));
  press('End');
  const kept = body().scrollTop;
  act(() => root.render(<PreviewTable preview={list} visible={false} />));
  // Hiding with display: none drops the scroll position without a scroll event.
  body().scrollTop = 0;
  act(() => root.render(<PreviewTable preview={list} visible />));
  assert.strictEqual(body().scrollTop, kept);
  assert.ok(selected(), 'the active row is rendered again');
});

test('a new selection hides the old rows until its preview arrives', async () => {
  act(() => root.render(<RenameWorkspace desktop />));
  await choose(preview(rows(500)));
  invoke.mockImplementation(async (command: string) =>
    command === 'choose_rename_files'
      ? { kind: 'chosen', count: 5, skipped: null }
      : new Promise(() => {}),
  );
  const button = [...container.querySelectorAll('button')].find(
    (item) => item.textContent === 'Choose files',
  )!;
  await act(async () => button.click());
  assert.strictEqual(container.querySelector('[role="grid"]'), null);
  assert.ok(container.textContent?.includes('Updating the preview…'));
});

test('a failed first pick does not claim earlier files were kept', async () => {
  invoke.mockRejectedValue('No files could be used. 1 not on a local drive.');
  act(() => root.render(<RenameWorkspace desktop />));
  const button = [...container.querySelectorAll('button')].find(
    (item) => item.textContent === 'Choose files',
  )!;
  await act(async () => button.click());
  assert.ok(container.textContent?.includes('1 not on a local drive.'));
  assert.ok(!container.textContent?.includes('Previous files kept'));
});

const buttonNamed = (label: string) =>
  [...container.querySelectorAll('button')].find((item) => item.textContent === label);
const outcome = () => container.querySelector('.rename-outcome')?.textContent;

/** Answers each command like Rust would; `status` is what rename_status reports. */
function backend(answers: Record<string, unknown>) {
  invoke.mockImplementation(async (command: string) => {
    const answer = answers[command];
    if (answer instanceof Error) throw answer.message;
    return answer;
  });
}

test('Rename files applies the previewed rules, then offers Undo', async () => {
  const status = { undo: null as number | null, recovery: null };
  backend({
    rename_status: status,
    choose_rename_files: { kind: 'chosen', count: 2, skipped: null },
    preview_renames: preview(rows(2)),
    apply_renames: 2,
  });
  act(() => root.render(<RenameWorkspace desktop />));
  await choose(preview(rows(2)));
  backend({ rename_status: { undo: 2, recovery: null }, preview_renames: preview(rows(2)), apply_renames: 2 });
  await act(async () => buttonNamed('Rename files')!.click());
  const applied = invoke.mock.calls.find((call) => call[0] === 'apply_renames')!;
  assert.deepEqual(applied[1].rules[0].kind, 'replace');
  assert.strictEqual(applied[1].version, 4);
  assert.strictEqual(outcome(), 'Renamed 2 files. You can undo this.');
  assert.ok(buttonNamed('Undo last rename (2 files)'));
});

test('Undo reports the files that kept their new names', async () => {
  backend({
    rename_status: { undo: 3, recovery: null },
    undo_renames: { restored: 2, skipped: ['"b.txt" was edited after the rename.'] },
  });
  act(() => root.render(<RenameWorkspace desktop />));
  await settle();
  backend({
    rename_status: { undo: null, recovery: null },
    undo_renames: { restored: 2, skipped: ['"b.txt" was edited after the rename.'] },
  });
  await act(async () => buttonNamed('Undo last rename (3 files)')!.click());
  assert.strictEqual(outcome(), 'Gave 2 files their old name back. 1 file kept the new name:');
  assert.include(container.querySelector('.skipped')?.textContent, 'was edited after the rename');
  assert.strictEqual(
    [...container.querySelectorAll('button')].some((item) => item.textContent?.startsWith('Undo')),
    false,
  );
});

test('what startup recovery did is shown once', async () => {
  backend({
    rename_status: { undo: null, recovery: 'A rename or undo was interrupted last time.' },
  });
  act(() => root.render(<RenameWorkspace desktop />));
  await settle();
  assert.strictEqual(outcome(), 'A rename or undo was interrupted last time.');
});

test('Rename files waits until the preview matches the rules', async () => {
  backend({ rename_status: { undo: null, recovery: null } });
  act(() => root.render(<RenameWorkspace desktop />));
  await choose(preview(rows(2)));
  assert.notOk(buttonNamed('Rename files')!.disabled);
  const find = container.querySelector<HTMLInputElement>('.rule input[type="text"]')!;
  act(() => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
    setter.call(find, 'IMG');
    find.dispatchEvent(new Event('input', { bubbles: true }));
  });
  assert.ok(buttonNamed('Rename files')!.disabled);
  await settle();
  assert.notOk(buttonNamed('Rename files')!.disabled);
});

test('Rename files is off while new files are being chosen', async () => {
  backend({ rename_status: { undo: null, recovery: null } });
  act(() => root.render(<RenameWorkspace desktop />));
  await choose(preview(rows(2)));
  assert.notOk(buttonNamed('Rename files')!.disabled);
  invoke.mockImplementation((command: string) =>
    command === 'choose_rename_files' ? new Promise(() => {}) : Promise.resolve(null),
  );
  await act(async () => buttonNamed('Choose files')!.click());
  assert.ok(buttonNamed('Rename files')!.disabled);
});

test('Undo is off while new files are being chosen', async () => {
  backend({ rename_status: { undo: 2, recovery: null } });
  act(() => root.render(<RenameWorkspace desktop />));
  await settle();
  assert.notOk(buttonNamed('Undo last rename (2 files)')!.disabled);
  invoke.mockImplementation((command: string) =>
    command === 'choose_rename_files' ? new Promise(() => {}) : Promise.resolve(null),
  );
  await act(async () => buttonNamed('Choose files')!.click());
  assert.ok(buttonNamed('Undo last rename (2 files)')!.disabled);
});
