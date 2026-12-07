/**
 * The layout is written by logical sides, start and end, so a right-to-left language mirrors it
 * (#137), and file names keep their own direction inside it.
 */
import { assert, test } from 'vitest';
import css from './styles.css?raw';

/** Each declaration of the stylesheet, with the selectors of its rule and its line. */
function declarations(text: string) {
  const found: { selectors: string[]; property: string; value: string; line: number }[] = [];
  const plain = text.replace(/\/\*[\s\S]*?\*\//g, (comment) => comment.replace(/[^\n]/g, ' '));
  for (const match of plain.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    const [, head, body] = match;
    const selectors = head
      .split(',')
      .map((selector) => selector.trim())
      .filter(Boolean);
    const line = plain.slice(0, match.index + head.length).split('\n').length;
    for (const declaration of body.split(';')) {
      const at = declaration.indexOf(':');
      if (at < 0) continue;
      found.push({
        selectors,
        property: declaration.slice(0, at).trim().toLowerCase(),
        value: declaration.slice(at + 1).trim().toLowerCase(),
        line,
      });
    }
  }
  return found;
}

/** The declarations of `text` that place something by a physical left or right. */
function physical(text: string) {
  return declarations(text).filter(
    ({ property, value }) =>
      /(^|-)(left|right)($|-)/.test(property) ||
      (/^(text-align|float|clear)$/.test(property) && /\b(left|right)\b/.test(value)),
  );
}

test('the finder catches physical sides and lets logical ones be', () => {
  const sample = `
    a { left: 0; margin-right: 1px; border-top-left-radius: 2px; text-align: right; float: left; }
    b { inset-inline: 0; margin-inline-end: 1px; text-align: start; transform: rotate(-6deg); }
  `;
  assert.deepEqual(
    physical(sample).map(({ property }) => property),
    ['left', 'margin-right', 'border-top-left-radius', 'text-align', 'float'],
  );
});

test('no rule places anything by a physical left or right', () => {
  assert.deepEqual(
    physical(css).map(({ selectors, property, line }) => `${line}: ${selectors.join(', ')} { ${property} }`),
    [],
  );
});

test('file names and checksums take their direction from their own text', () => {
  const plaintext = new Set(
    declarations(css)
      .filter(({ property, value }) => property === 'unicode-bidi' && value === 'plaintext')
      .flatMap(({ selectors }) => selectors),
  );
  for (const selector of ['.file-name', '.checksum-name', '.checksum', '.preview-row .name']) {
    assert.isTrue(plaintext.has(selector), selector);
  }
});
