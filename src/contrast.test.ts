import { assert, test } from 'vitest';
import css from './styles.css?raw';

/** One rule of a stylesheet; rules inside `@media` blocks are listed as their own. */
interface Rule {
  selectors: string[];
  declarations: Map<string, string>;
}

function rulesOf(text: string): Rule[] {
  const plain = text.replace(/\/\*[\s\S]*?\*\//g, '');
  return [...plain.matchAll(/([^{}]+)\{([^{}]*)\}/g)].map(([, head, body]) => ({
    selectors: head
      .split(',')
      .map((selector) => selector.trim())
      .filter(Boolean),
    declarations: new Map(
      body
        .split(';')
        .filter((declaration) => declaration.includes(':'))
        .map((declaration) => {
          const at = declaration.indexOf(':');
          return [declaration.slice(0, at).trim().toLowerCase(), declaration.slice(at + 1).trim()];
        }),
    ),
  }));
}

/** Colours Windows chooses under its contrast themes, which are its to keep readable. */
const SYSTEM_COLOURS = new Set(
  'canvas canvastext linktext visitedtext activetext buttonface buttontext buttonborder field fieldtext highlight highlighttext selecteditem selecteditemtext mark marktext graytext accentcolor accentcolortext'.split(
    ' ',
  ),
);
const KEYWORDS = new Set('none solid dashed dotted double transparent inherit currentcolor initial unset'.split(' '));

/** Every value each custom property is given anywhere, such as `--accent` once per tool. */
function propertiesOf(rules: Rule[]): Map<string, string[]> {
  const values = new Map<string, string[]>();
  for (const { declarations } of rules) {
    for (const [name, value] of declarations) {
      if (name.startsWith('--')) values.set(name, [...(values.get(name) ?? []), value]);
    }
  }
  return values;
}

/**
 * The colours in a `color`, `background` or `outline` value, as `#rrggbb`, with `null` for a
 * system colour. A colour written any other way, such as `rgb()` or a name, cannot be checked
 * here, so it is refused.
 */
function coloursIn(value: string, properties: Map<string, string[]>): (string | null)[] {
  const parts = value.match(/[a-z-]+\([^)]*\)|\S+/gi) ?? [];
  return parts.flatMap((part): (string | null)[] => {
    const word = part.toLowerCase();
    const named = /^var\((--[a-z-]+)\)$/.exec(word);
    if (named) {
      const given = properties.get(named[1]);
      if (!given) throw new Error(`${part} is not defined`);
      return given.flatMap((each) => coloursIn(each, properties));
    }
    if (/^#[0-9a-f]{3}$/.test(word)) return [`#${[...word.slice(1)].map((digit) => digit + digit).join('')}`];
    if (/^#[0-9a-f]{6}$/.test(word)) return [word];
    if (SYSTEM_COLOURS.has(word)) return [null];
    if (KEYWORDS.has(word) || /^-?[\d.]+(px|rem|em|%)?$/.test(word)) return [];
    throw new Error(`The colour in "${value}" cannot be checked; use #rrggbb or a custom property`);
  });
}

/** WCAG 2.2 relative luminance. */
function luminance(hex: string): number {
  const [r, g, b] = hex
    .slice(1)
    .match(/../g)!
    .map((pair) => {
      const channel = parseInt(pair, 16) / 255;
      return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
    });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function ratio(a: string, b: string): number {
  const [light, dark] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (light + 0.05) / (dark + 0.05);
}

/**
 * Every contrast problem in a stylesheet, judged from its own declarations:
 * - A rule that sets both a text colour and a background must meet 4.5:1 between them.
 * - Text that sets only its colour may sit on any background set without one, and the other way
 *   round, so each such colour must meet 4.5:1 on each such background. The `:root` colour and
 *   background count as these.
 * - An outline is drawn outside its element, on what is around it, so it must meet 3:1 on each
 *   background set without a text colour.
 * Pseudo-elements hold no text here, so their colours are only checked to be readable.
 */
function contrastProblems(text: string): string[] {
  const rules = rulesOf(text);
  const properties = propertiesOf(rules);
  const problems: string[] = [];
  const texts = new Set<string>();
  const backgrounds = new Set<string>();
  const pairs: [string, string, string][] = [];
  const outlines: [string, string][] = [];
  for (const rule of rules) {
    const where = rule.selectors.join(', ');
    const decorative = rule.selectors.every((selector) => selector.includes('::'));
    const colour = (name: string) => {
      const value = rule.declarations.get(name);
      return value === undefined ? [] : coloursIn(value, properties).filter((each) => each !== null);
    };
    const foreground = colour('color');
    const background = [...colour('background'), ...colour('background-color')];
    for (const name of ['outline', 'outline-color']) {
      for (const each of colour(name)) outlines.push([each, where]);
    }
    if (decorative) continue;
    // What the root sets, everything inherits.
    const inherited = rule.selectors.some((selector) => [':root', 'html', 'body'].includes(selector));
    if (foreground.length > 0 && background.length > 0 && !inherited) {
      for (const front of foreground) for (const back of background) pairs.push([front, back, where]);
    } else {
      foreground.forEach((each) => texts.add(each));
      background.forEach((each) => backgrounds.add(each));
    }
  }
  for (const front of texts)
    for (const back of backgrounds) pairs.push([front, back, 'text on an inherited background']);
  for (const [front, back, where] of pairs) {
    const found = ratio(front, back);
    if (found < 4.5) problems.push(`${where}: text ${front} on ${back} is ${found.toFixed(2)}:1, below 4.5:1`);
  }
  for (const [line, where] of outlines) {
    for (const back of backgrounds) {
      const found = ratio(line, back);
      if (found < 3) problems.push(`${where}: outline ${line} on ${back} is ${found.toFixed(2)}:1, below 3:1`);
    }
  }
  return problems;
}

const ROOT = ':root { --ink: #000; --sky: #dceeff; --blue: #4da2ff; color: var(--ink); background: var(--sky); }';

test('the stylesheet meets WCAG AA contrast for text and focus rings', () => {
  const rules = rulesOf(css);
  assert.isAtLeast(rules.length, 50);
  assert.isTrue(rules.some((rule) => rule.declarations.has('outline')));
  assert.deepEqual(contrastProblems(css), []);
});

test('an outline is checked whatever order its parts are written in', () => {
  assert.deepEqual(contrastProblems(`${ROOT} .zone:focus { outline: solid 3px var(--blue); }`), [
    '.zone:focus: outline #4da2ff on #dceeff is 2.23:1, below 3:1',
  ]);
  assert.deepEqual(contrastProblems(`${ROOT} .zone:focus { outline: 3px solid var(--ink); }`), []);
  // Windows contrast themes choose their own colours.
  assert.deepEqual(
    contrastProblems(`${ROOT} @media (forced-colors: active) { .row { outline: 2px solid Highlight; } }`),
    [],
  );
});

test('a colour that cannot be checked is refused, not skipped', () => {
  for (const value of ['3px solid rgb(77 162 255)', '3px solid blue', 'hsl(0 0% 50%)']) {
    assert.throws(() => contrastProblems(`${ROOT} .zone { outline: ${value}; }`), /cannot be checked/);
  }
});

test('text is checked against the backgrounds it may be shown on', () => {
  // A hint coloured blue may sit on the page's sky background.
  assert.deepEqual(contrastProblems(`${ROOT} .hint { color: var(--blue); }`), [
    'text on an inherited background: text #4da2ff on #dceeff is 2.23:1, below 4.5:1',
  ]);
  // A pill that sets both is checked as a pair, and only as a pair.
  assert.deepEqual(contrastProblems(`${ROOT} .pill { color: var(--sky); background: var(--ink); }`), []);
  assert.deepEqual(contrastProblems(`${ROOT} .pill { color: var(--sky); background: var(--blue); }`), [
    '.pill: text #dceeff on #4da2ff is 2.23:1, below 4.5:1',
  ]);
  // A panel's background is checked with the text it inherits.
  assert.deepEqual(contrastProblems(`${ROOT} .panel { background: #444; }`), [
    'text on an inherited background: text #000000 on #444444 is 2.16:1, below 4.5:1',
  ]);
});
