// @vitest-environment jsdom
import { act } from 'react';
import { assert, test, vi } from 'vitest';
import { axeProblems } from './testing/axe';

// The browser preview: no desktop backend, so nothing is invoked.
vi.mock('@tauri-apps/api/core', () => ({
  isTauri: () => false,
  invoke: vi.fn(async () => undefined),
  Channel: class {},
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

test('the whole window, in each tool, has nothing axe-core finds wrong, landmarks included', async () => {
  const root = document.createElement('div');
  root.id = 'root';
  document.body.append(root);
  // main.tsx renders the app into #root when it is loaded.
  await act(async () => {
    await import('./main');
  });
  const tools = [...document.querySelectorAll<HTMLButtonElement>('.tool')];
  assert.deepEqual(
    tools.map((tool) => tool.textContent),
    ['Convert', 'Compress', 'Merge', 'Split', 'Pages', 'Metadata', 'Rename', 'Checksums', 'Tags', 'Duplicates'],
  );
  for (const tool of tools) {
    await act(async () => tool.click());
    assert.equal(tool.getAttribute('aria-pressed'), 'true');
    assert.deepEqual(await axeProblems(document.body, { window: true }), [], tool.textContent!);
  }
  // One axe pass per tool over the whole window takes several seconds when every test file runs at once.
}, 20_000);
