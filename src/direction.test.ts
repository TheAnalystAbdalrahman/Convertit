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

/** Shorthands whose four values run top, right, bottom, left. */
const BOX = /^(margin|padding|inset|border-(width|style|color)|scroll-(margin|padding))$/;

/** Whether a shorthand's right and left values differ, as in `padding: 0 1rem 0 2rem`. */
function lopsided(property: string, value: string) {
  const parts = value.split(/\s+(?![^(]*\))/);
  if (BOX.test(property)) return parts.length === 4 && parts[1] !== parts[3];
  if (property === 'border-radius') {
    // Corners run top-left, top-right, bottom-right, bottom-left; a value after / is vertical.
    return value.split('/').some((half) => {
      const [a, b = a, c = a, d = b] = half.trim().split(/\s+/);
      return a !== b || c !== d;
    });
  }
  return false;
}

/** The declarations of `text` that place something by a physical left or right. */
function physical(text: string) {
  return declarations(text).filter(
    ({ property, value }) =>
      /(^|-)(left|right)($|-)/.test(property) ||
      (/^(text-align|float|clear|background-position|background)$/.test(property) && /\b(left|right)\b/.test(value)) ||
      /translate(x|3d)?\(\s*[^0\s)]/.test(value.replace(/translatey\([^)]*\)/g, '')) ||
      lopsided(property, value),
  );
}

test('the finder catches physical sides and lets logical ones be', () => {
  const sample = `
    a { left: 0; margin-right: 1px; border-top-left-radius: 2px; text-align: right; float: left; }
    b { padding: 0 1rem 0 2rem; border-radius: 1px 2px; background-position: right top; }
    c { transform: translateX(4px); inset: 0 auto 0 0; }
    d { inset-inline: 0; margin-inline-end: 1px; text-align: start; transform: rotate(-6deg); }
    e { padding: 0.5rem 1rem 0.75rem; margin: 0 auto; border-radius: 50%; transform: translateY(2px); }
    f { padding-inline: 2rem 1rem; border-radius: 1px 1px 2px 2px; inset: 0 1px 0 1px; }
  `;
  assert.deepEqual(
    physical(sample).map(({ property }) => property),
    [
      'left',
      'margin-right',
      'border-top-left-radius',
      'text-align',
      'float',
      'padding',
      'border-radius',
      'background-position',
      'transform',
      'inset',
    ],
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
