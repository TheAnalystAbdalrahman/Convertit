/**
 * No interface text is written into the components that have moved to the catalogues (#137):
 * it comes from `t`. Each part of the interface joins {@link MOVED} as it moves, until all have.
 */
import { parseAst } from 'rolldown/parseAst';
import { assert, test } from 'vitest';

const MOVED = ['convert/JobHistory.tsx', 'convert/history.ts'];

/** The interface's source files, by their path under src. */
const SOURCES = Object.fromEntries(
  Object.entries(
    import.meta.glob<string>(['../**/*.{ts,tsx}', '!../**/*.test.{ts,tsx}'], {
      query: '?raw',
      import: 'default',
      eager: true,
    }),
  ).map(([path, source]) => [path.replace(/^\.\.\//, ''), source]),
);

/** Attributes a person reads or hears. */
const READ_ATTRIBUTES = new Set(['aria-label', 'aria-description', 'aria-roledescription', 'title', 'placeholder', 'alt', 'label']);

type Node = { type: string; [key: string]: unknown };

/** Whether `text` reads as words: two words with a space between, or one capitalised word. */
function isWords(text: string): boolean {
  const words = text.replace(/\$\{[^}]*\}/g, ' ').trim();
  return /\p{L}{2,}\s+\p{L}{2,}/u.test(words) || /^\p{Lu}\p{Ll}+[.…!?]?$/u.test(words);
}

/** The interface text written into `source`, with the line of each. */
export function writtenText(source: string, lang: 'ts' | 'tsx'): string[] {
  const found: string[] = [];
  const line = (node: Node) => source.slice(0, node.start as number).split('\n').length;
  const visit = (node: unknown, parent: Node | null, key: string) => {
    if (Array.isArray(node)) {
      for (const item of node) visit(item, parent, key);
      return;
    }
    if (typeof node !== 'object' || node === null || typeof (node as Node).type !== 'string') return;
    const current = node as Node;
    switch (current.type) {
      case 'ImportDeclaration':
      case 'ExportAllDeclaration':
      case 'TSLiteralType':
      case 'TSImportType':
        return;
      case 'JSXText': {
        const text = String(current.value).trim();
        if (/\p{L}/u.test(text)) found.push(`${line(current)}: ${text}`);
        return;
      }
      case 'JSXAttribute': {
        const name = (current.name as Node).name;
        // className, type, data-* and the like are not read.
        if (typeof name === 'string' && READ_ATTRIBUTES.has(name)) {
          const value = current.value as Node | null;
          const text = value?.type === 'Literal' ? String(value.value) : null;
          if (text !== null) {
            if (/\p{L}/u.test(text)) found.push(`${line(current)}: ${name}="${text}"`);
          } else {
            visit(value, current, 'value');
          }
        }
        return;
      }
      case 'CallExpression': {
        // A catalogue key, as in t('history.title').
        const callee = current.callee as Node;
        if (callee.type === 'Identifier' && callee.name === 't') return;
        break;
      }
      case 'Literal':
      case 'TemplateLiteral': {
        const text =
          current.type === 'Literal'
            ? typeof current.value === 'string'
              ? current.value
              : ''
            : (current.quasis as Node[]).map((quasi) => (quasi.value as { cooked: string }).cooked).join('${}');
        // A key compared with, such as event.key === 'Enter', or a property name.
        const compared =
          parent !== null &&
          ((parent.type === 'BinaryExpression' && /^[!=]==?$/.test(String(parent.operator))) ||
            parent.type === 'SwitchCase' ||
            (parent.type === 'Property' && key === 'key'));
        if (!compared && isWords(text)) found.push(`${line(current)}: ${text}`);
        if (current.type === 'TemplateLiteral') visit(current.expressions, current, 'expressions');
        return;
      }
    }
    for (const [childKey, child] of Object.entries(current)) {
      if (childKey !== 'type') visit(child, current, childKey);
    }
  };
  visit(parseAst(source, { lang }), null, '');
  return found;
}

test('the finder catches written text and lets keys, classes and catalogue lookups be', () => {
  const sample = `
    import { x } from 'some module';
    type Mode = 'Fast mode';
    const shown = <p title="Hi there" className="btn btn-quiet" aria-label={t('history.title')}>Hello {name}</p>;
    const label = <b aria-label={\`Retry \${name}\`}>{t('history.retry')}</b>;
    const fallback = error ?? 'The list could not be read.';
    const single = 'Retry';
    if (event.key === 'Enter' || event.key === 'ArrowDown') go();
    const stage = { stage: 'starting', name: 'idle' };
    invoke('list_jobs');
  `;
  const lines = writtenText(sample, 'tsx').map((entry) => entry.replace(/^\d+: /, ''));
  assert.deepEqual(lines, [
    'title="Hi there"',
    'Hello',
    'Retry ${}',
    'The list could not be read.',
    'Retry',
  ]);
});

test.each(MOVED)('%s writes no interface text of its own', (path) => {
  const source = SOURCES[path];
  assert.isString(source, path);
  assert.deepEqual(writtenText(source, path.endsWith('.tsx') ? 'tsx' : 'ts'), []);
});
