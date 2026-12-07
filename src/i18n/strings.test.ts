/**
 * No interface text is written into the components that have moved to the catalogues (#137):
 * it comes from `t`. Each part of the interface joins {@link MOVED} as it moves, until all have.
 */
import { parseAst } from 'rolldown/parseAst';
import { assert, test } from 'vitest';

const MOVED = [
  'convert/JobHistory.tsx',
  'convert/history.ts',
  'convert/job.ts',
  'convert/inspection.ts',
  'convert/queue.ts',
  'convert/ConvertPanel.tsx',
  'metadata/model.ts',
  'metadata/MetadataPanel.tsx',
  'compress/model.ts',
  'compress/CompressPanel.tsx',
  'duplicates/DuplicatesPanel.tsx',
  'duplicates/model.ts',
  'merge/model.ts',
  'merge/MergePanel.tsx',
  'merge/pages.ts',
  'pages/model.ts',
  'pages/PagesPanel.tsx',
  'split/model.ts',
  'split/ranges.ts',
  'split/SplitPanel.tsx',
  'checksums/model.ts',
  'checksums/ChecksumsPanel.tsx',
  'rename/model.ts',
  'rename/RenameWorkspace.tsx',
  'tags/model.ts',
  'tags/TagsPanel.tsx',
  'main.tsx',
];

/** Words a moved file may still hold, by file, because they are not interface text. */
const KEPT: Record<string, string[]> = {
  // The labels in the new PDF's name, as Rust names it; the name is shown as it is.
  'pages/model.ts': ['pages deleted', 'pages extracted'],
  // The name Rust gives each range's PDF, shown as it is.
  'split/ranges.ts': ['${} page ${}.pdf', '${} pages ${}-${}.pdf'],
  // The product's name, and an error for developers when the page has no root element.
  'main.tsx': ['Convertit', 'Missing app root'],
};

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

/** Attributes a person reads or hears: any text in them is interface text. */
const READ_ATTRIBUTES = new Set(['aria-label', 'aria-description', 'aria-roledescription', 'title', 'placeholder', 'alt', 'label']);

/** Attributes that hold names for the code, never text a person reads. */
const CODE_ATTRIBUTES = new Set([
  'className',
  'id',
  'key',
  'ref',
  'type',
  'role',
  'name',
  'htmlFor',
  'href',
  'src',
  'rel',
  'target',
  'lang',
  'dir',
  'inputMode',
  'autoComplete',
  'accept',
  'form',
  'style',
]);

const isCodeAttribute = (name: string) =>
  CODE_ATTRIBUTES.has(name) || name.startsWith('data-') || (name.startsWith('aria-') && !READ_ATTRIBUTES.has(name));

type Node = { type: string; [key: string]: unknown };

/**
 * Whether `text` reads as words: two words with a space between, a capitalised word standing
 * on its own, or a number and a word. `0` stands for what a template fills in.
 */
function isWords(text: string): boolean {
  return (
    /\p{L}{2,}\s+\p{L}{2,}/u.test(text) ||
    /(?<![\p{L}\p{N}_-])\p{Lu}\p{Ll}+(?![\p{L}\p{N}_-])/u.test(text) ||
    /\p{N}\s+\p{L}{2,}/u.test(text)
  );
}

/**
 * The interface text written into `source`, with the line of each. Text is a JSX text node, a
 * literal in an attribute a person reads, any literal with letters that JSX shows, or a literal
 * that reads as words anywhere else, such as a component's `text` prop or an error message.
 * Literals compared with, property names, imports, types and catalogue keys are not text.
 */
export function writtenText(source: string, lang: 'ts' | 'tsx'): string[] {
  const found: string[] = [];
  const line = (node: Node) => source.slice(0, node.start as number).split('\n').length;
  // `shown`: the node's value is shown or read out as it is, as in {cond ? 'OK' : ''}.
  const visit = (node: unknown, parent: Node | null, key: string, shown: boolean) => {
    if (Array.isArray(node)) {
      for (const item of node) visit(item, parent, key, shown);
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
      case 'JSXExpressionContainer':
        // As a child of an element, its value is shown.
        visit(current.expression, current, 'expression', shown || key === 'children');
        return;
      case 'JSXAttribute': {
        const name = (current.name as Node).name;
        if (typeof name !== 'string' || isCodeAttribute(name)) return;
        const read = READ_ATTRIBUTES.has(name);
        const value = current.value as Node | null;
        if (value?.type === 'Literal') {
          const text = String(value.value);
          if (read ? /\p{L}/u.test(text) : isWords(text)) found.push(`${line(current)}: ${name}="${text}"`);
        } else {
          visit(value, current, 'value', read);
        }
        return;
      }
      // Only some parts of an expression are shown: not a condition, the left of && (whose
      // falsy value React leaves out), what is compared or tested, or a typeof.
      case 'ConditionalExpression':
        visit(current.test, current, 'test', false);
        visit(current.consequent, current, 'consequent', shown);
        visit(current.alternate, current, 'alternate', shown);
        return;
      case 'LogicalExpression':
        visit(current.left, current, 'left', shown && current.operator !== '&&');
        visit(current.right, current, 'right', shown);
        return;
      case 'BinaryExpression': {
        // Text joined with +, as in 'Total: ' + count, is shown; 'pdf' in detail is a test.
        const joined = shown && current.operator === '+';
        visit(current.left, current, 'left', joined);
        visit(current.right, current, 'right', joined);
        return;
      }
      case 'UnaryExpression':
        visit(current.argument, current, 'argument', false);
        return;
      case 'CallExpression': {
        // A catalogue key, as in t('history.title').
        const callee = current.callee as Node;
        if (callee.type === 'Identifier' && callee.name === 't') return;
        // What a call is given is not shown as it is, as in {format(size, 'short')}.
        visit(callee, current, 'callee', false);
        visit(current.arguments, current, 'arguments', false);
        return;
      }
      case 'Literal':
      case 'TemplateLiteral': {
        const parts =
          current.type === 'Literal'
            ? typeof current.value === 'string'
              ? [current.value]
              : []
            : (current.quasis as Node[]).map((quasi) => (quasi.value as { cooked: string }).cooked);
        // A key compared with, such as event.key === 'Enter', or a property name.
        const compared =
          parent !== null &&
          ((parent.type === 'BinaryExpression' && /^[!=]==?$/.test(String(parent.operator))) ||
            parent.type === 'SwitchCase' ||
            (parent.type === 'Property' && key === 'key'));
        const text = parts.join('0');
        if (parts.length > 0 && !compared && (isWords(text) || (shown && /\p{L}/u.test(text)))) {
          found.push(`${line(current)}: ${parts.join('${}')}`);
        }
        if (current.type === 'TemplateLiteral') visit(current.expressions, current, 'expressions', false);
        return;
      }
    }
    for (const [childKey, child] of Object.entries(current)) {
      if (childKey !== 'type') visit(child, current, childKey, shown);
    }
  };
  visit(parseAst(source, { lang }), null, '', false);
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
    const stage = { stage: 'starting', name: 'idle', preset: 'mp3Small' };
    invoke('list_jobs');
    const line = <StatusLine className="job-status" text="Clearing failed." urgent={!running} />;
    const progress = <StatusLine text={running ? 'Cancelling…' : ''} data-state="Running now" role="status" />;
    const handler = <button type="button" onClick={() => setError('Clearing failed again.')} />;
    const reading = \`Reading \${name}.\`;
    const counts = <b>{ok ? 'OK' : '3 files'}{\`\${count} files\`}</b>;
    const quiet = <Panel variant="primary" id={\`\${id}-title\`}>{format(size, 'short')}</Panel>;
    const tip = <i title={busy ? 'wait' : ''} />;
    const tested = <p>{detail && 'pdf' in detail && <span />}{'pages' in plan ? <b /> : null}{!('mp3' in x) && <i />}</p>;
    const either = <p>{name || 'untitled'}{'total ' + count}{kind === 'pdf' ? 'pages' : ''}</p>;
  `;
  const lines = writtenText(sample, 'tsx').map((entry) => entry.replace(/^\d+: /, ''));
  assert.deepEqual(lines, [
    'title="Hi there"',
    'Hello',
    'Retry ${}',
    'The list could not be read.',
    'Retry',
    'text="Clearing failed."',
    'Cancelling…',
    'Clearing failed again.',
    'Reading ${}.',
    'OK',
    '3 files',
    '${} files',
    'wait',
    'untitled',
    'total ',
    'pages',
  ]);
});

test.each(MOVED)('%s writes no interface text of its own', (path) => {
  const source = SOURCES[path];
  assert.isString(source, path);
  const kept = KEPT[path] ?? [];
  const found = writtenText(source, path.endsWith('.tsx') ? 'tsx' : 'ts');
  assert.deepEqual(
    found.filter((entry) => !kept.includes(entry.replace(/^\d+: /, ''))),
    [],
  );
});
