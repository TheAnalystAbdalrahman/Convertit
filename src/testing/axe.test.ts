// @vitest-environment jsdom
import { assert, test } from 'vitest';
import { axeProblems } from './axe';

test('axe-core runs in the test environment and reports what it finds', async () => {
  const root = document.createElement('div');
  root.innerHTML = '<button type="button"></button><input type="text"><p role="status">Ready</p>';
  document.body.append(root);
  try {
    const problems = await axeProblems(root);
    assert.isTrue(
      problems.some((problem) => problem.startsWith('button-name: ')),
      problems.join('\n'),
    );
    assert.isTrue(
      problems.some((problem) => problem.startsWith('label: ')),
      problems.join('\n'),
    );
    root.innerHTML = '<button type="button">Convert</button><label>Name <input type="text"></label>';
    assert.deepEqual(await axeProblems(root), []);
  } finally {
    root.remove();
  }
});
