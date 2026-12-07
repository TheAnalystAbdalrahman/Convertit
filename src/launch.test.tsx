// @vitest-environment jsdom
import { act } from 'react';
import { assert, test, vi } from 'vitest';

// The desktop app: every command is recorded, and channels keep their message handler so
// the test can play Rust's part.
const calls: { command: string; args?: Record<string, unknown> }[] = [];
let openFails = false;

vi.mock('@tauri-apps/api/core', () => ({
  isTauri: () => true,
  invoke: vi.fn(async (command: string, args?: Record<string, unknown>) => {
    calls.push({ command, args });
    switch (command) {
      case 'list_jobs':
        return { notice: null, jobs: [] };
      case 'open_launch_files':
        if (openFails) throw 'Opening files is only available in the main window.';
        return true;
      default:
        return undefined;
    }
  }),
  Channel: class {
    constructor(public onmessage: (message: unknown) => void) {}
  },
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const tool = (name: string) =>
  [...document.querySelectorAll<HTMLButtonElement>('.tool')].find((button) => button.textContent === name)!;
const showing = () => document.querySelector('.tool[aria-pressed="true"]')?.textContent;

test('waiting files open in the tool showing, or in Convert, when Rust says so', async () => {
  const root = document.createElement('div');
  root.id = 'root';
  document.body.append(root);
  await act(async () => {
    await import('./main');
  });
  // Rust keeps the last drop channel, which it also uses to say files are waiting.
  const watched = calls.filter((call) => call.command === 'watch_input_drops');
  const drops = watched[watched.length - 1].args!.channel as { onmessage: (message: unknown) => void };
  const tell = (message: unknown) => act(async () => drops.onmessage(message));
  // Nothing is asked for until Rust says files are waiting.
  assert.notInclude(
    calls.map((call) => call.command),
    'open_launch_files',
  );
  calls.length = 0;

  await tell({ kind: 'filesWaiting' });
  assert.strictEqual(showing(), 'Convert');
  assert.deepEqual(
    calls.map((call) => call.command),
    ['open_launch_files'],
  );
  // Opened files are reported as opened, not dropped.
  await tell({ kind: 'checking', count: 2, opened: true });
  assert.include(document.body.textContent, 'Checking 2 items to open…');
  await tell({ kind: 'accepted', names: ['a.mp4', 'ü 音.wav'], skipped: null, generation: 1, opened: true });
  assert.include(document.body.textContent, '2 files opened.');
  assert.notInclude(document.body.textContent, 'from the drop');

  // A tool that takes files stays showing.
  await act(async () => tool('Merge').click());
  calls.length = 0;
  await tell({ kind: 'filesWaiting' });
  assert.strictEqual(showing(), 'Merge');
  assert.deepEqual(
    calls.map((call) => call.command),
    ['open_launch_files'],
  );

  // Another tool gives way to Convert first.
  await act(async () => tool('Rename').click());
  assert.strictEqual(showing(), 'Rename');
  calls.length = 0;
  await tell({ kind: 'filesWaiting' });
  assert.strictEqual(showing(), 'Convert');
  assert.deepEqual(
    calls.map((call) => call.command),
    ['set_input_workspace', 'open_launch_files'],
  );
  assert.deepEqual(calls[0].args, { convert: true });

  // A failed request says what to do instead.
  openFails = true;
  await tell({ kind: 'filesWaiting' });
  assert.include(document.body.textContent, 'could not be opened. Choose them instead.');
});
