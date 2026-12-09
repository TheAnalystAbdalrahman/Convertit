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
    ['Convert', 'Compress', 'Merge', 'Split', 'Pages', 'Passwords', 'Metadata', 'Rename', 'Checksums', 'Tags', 'Duplicates', 'Archives'],
  );
  for (const tool of tools) {
    await act(async () => tool.click());
    assert.equal(tool.getAttribute('aria-pressed'), 'true');
    assert.deepEqual(await axeProblems(document.body, { window: true }), [], tool.textContent!);
  }
  assert.strictEqual(document.documentElement.lang, 'en');
  assert.strictEqual(document.documentElement.dir, 'ltr');

  // Arabic, chosen while the app runs: the page turns right to left, and axe still finds nothing.
  const language = document.querySelector<HTMLSelectElement>('.language select')!;
  await act(async () => {
    language.value = 'ar';
    language.dispatchEvent(new Event('change', { bubbles: true }));
  });
  assert.strictEqual(document.documentElement.lang, 'ar');
  assert.strictEqual(document.documentElement.dir, 'rtl');
  assert.strictEqual(localStorage.getItem('convertit.language'), 'ar');
  assert.deepEqual(
    tools.map((tool) => tool.textContent),
    ['تحويل', 'ضغط', 'دمج', 'تقسيم', 'الصفحات', 'كلمات المرور', 'البيانات الوصفية', 'إعادة تسمية', 'قيم التحقق', 'الوسوم', 'النسخ المكررة', 'الأرشيفات'],
  );
  for (const tool of tools) {
    await act(async () => tool.click());
    assert.deepEqual(await axeProblems(document.body, { window: true }), [], `ar: ${tool.textContent}`);
  }
  // Each language is offered in its own name.
  assert.deepEqual(
    [...language.options].map((option) => [option.value, option.lang, option.textContent]),
    [
      ['en', 'en', 'English'],
      ['ar', 'ar', 'العربية'],
    ],
  );
  // Two axe passes per tool over the whole window take several seconds when every test file runs at once.
}, 40_000);
