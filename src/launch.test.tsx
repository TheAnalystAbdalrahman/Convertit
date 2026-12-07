// @vitest-environment jsdom
import { act } from 'react';
import { assert, test, vi } from 'vitest';

// The desktop app: every command is recorded, and channels keep their message handler so
// the test can play Rust's part.
const calls: { command: string; args?: Record<string, unknown> }[] = [];
const channels: { onmessage: (message: unknown) => void }[] = [];

vi.mock('@tauri-apps/api/core', () => ({
  isTauri: () => true,
  invoke: vi.fn(async (command: string, args?: Record<string, unknown>) => {
    calls.push({ command, args });
    switch (command) {
      case 'list_jobs':
        return { notice: null, jobs: [] };
      case 'open_launch_files':
        return true;
      default:
        return undefined;
    }
  }),
  Channel: class {
    constructor(public onmessage: (message: unknown) => void) {
      channels.push(this);
    }
  },
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const commands = () => calls.map((call) => call.command);
const tool = (name: string) =>
  [...document.querySelectorAll<HTMLButtonElement>('.tool')].find((button) => button.textContent === name)!;

test('files Convertit is started with open in Convert, and a later start brings it back there', async () => {
  const root = document.createElement('div');
  root.id = 'root';
  document.body.append(root);
  await act(async () => {
    await import('./main');
  });
  // At startup the page asks for waiting files once Rust accepts files in Convert.
  const started = commands();
  assert.isAbove(started.indexOf('open_launch_files'), started.indexOf('watch_input_drops'));
  assert.isAbove(started.indexOf('open_launch_files'), started.indexOf('set_input_workspace'));
  assert.strictEqual(started.filter((command) => command === 'open_launch_files').length, 1);
  // The drop channel, which Rust also uses to say files are waiting.
  const drops = calls.find((call) => call.command === 'watch_input_drops')!.args!.channel as {
    onmessage: (message: unknown) => void;
  };
  assert.include(channels, drops);

  await act(async () => tool('Rename').click());
  assert.strictEqual(tool('Rename').getAttribute('aria-pressed'), 'true');
  calls.length = 0;

  // Rust says another start left files waiting: Convert shows, then the page asks for them.
  await act(async () => drops.onmessage({ kind: 'filesWaiting' }));
  assert.strictEqual(tool('Convert').getAttribute('aria-pressed'), 'true');
  assert.deepEqual(
    calls.map((call) => call.command),
    ['set_input_workspace', 'open_launch_files'],
  );
  assert.deepEqual(calls[0].args, { convert: true });

  // Opened files are reported as opened, not dropped.
  await act(async () => drops.onmessage({ kind: 'checking', count: 2, opened: true }));
  assert.include(document.body.textContent, 'Checking 2 items to open…');
  await act(async () =>
    drops.onmessage({ kind: 'accepted', names: ['a.mp4', 'ü 音.wav'], skipped: null, generation: 1, opened: true }),
  );
  assert.include(document.body.textContent, '2 files opened.');
  assert.notInclude(document.body.textContent, 'from the drop');
});
