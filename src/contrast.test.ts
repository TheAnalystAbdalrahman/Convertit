import { assert, test } from 'vitest';
import css from './styles.css?raw';

/** One rule of a stylesheet; rules inside `@media` blocks are listed as their own. */
interface Rule {
  selectors: string[];
  declarations: Map<string, string>;
  order: number;
}

function rulesOf(text: string): Rule[] {
  const plain = text.replace(/\/\*[\s\S]*?\*\//g, '');
  return [...plain.matchAll(/([^{}]+)\{([^{}]*)\}/g)].map(([, head, body], order) => ({
    order,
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
// currentColor is left out: what it stands for depends on the element, so it is refused below.
const KEYWORDS = new Set('none solid dashed dotted double transparent inherit initial unset'.split(' '));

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
 * system colour. A colour written any other way, such as `rgb()`, a name or `currentColor`, even
 * through a custom property, cannot be checked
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
function contrastProblems(text: string, classLists: string[][] = []): string[] {
  const rules = rulesOf(text);
  const properties = propertiesOf(rules);
  const problems: string[] = [];
  const texts = new Set<string>();
  const backgrounds = new Set<string>();
  const pairs: [string, string, string][] = [];
  const outlines: [string, string][] = [];
  // Outlines in the text colour, resolved once the inherited text colours are known.
  const currentOutlines: [string[], string][] = [];
  const colourOf = (rule: Rule, name: string) => {
    const value = rule.declarations.get(name);
    return value === undefined ? [] : coloursIn(value, properties).filter((each) => each !== null);
  };
  for (const rule of rules) {
    const where = rule.selectors.join(', ');
    const decorative = rule.selectors.every((selector) => selector.includes('::'));
    const foreground = colourOf(rule, 'color');
    const background = [...colourOf(rule, 'background'), ...colourOf(rule, 'background-color')];
    const outlineValues = ['outline', 'outline-color']
      .map((name) => rule.declarations.get(name))
      .filter((value) => value !== undefined);
    const given = [...colourOf(rule, 'outline'), ...colourOf(rule, 'outline-color')];
    given.forEach((each) => outlines.push([each, where]));
    // A style with no colour, in the shorthand or in outline-style, draws the outline in the text
    // colour.
    const style = `${rule.declarations.get('outline') ?? ''} ${rule.declarations.get('outline-style') ?? ''}`;
    const styled = /\b(solid|dashed|dotted|double|groove|ridge|inset|outset|auto)\b/i.test(style);
    const system = outlineValues.some((value) => coloursIn(value, properties).includes(null));
    if (styled && given.length === 0 && !system) currentOutlines.push([foreground, where]);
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
  for (const [own, where] of currentOutlines) {
    for (const each of own.length > 0 ? own : texts) outlines.push([each, where]);
  }
  // Classes rendered together, such as `btn btn-quiet`, take each colour from the rule that wins
  // the cascade among those matching them, in each state a rule names, such as `:disabled`.
  for (const list of classLists) {
    const matching = rules
      .flatMap((rule) =>
        rule.selectors.map((selector) => {
          const parts = /^((?:\.[\w-]+)+)((?::[\w-]+|\[[^\]]+\])*)$/.exec(selector);
          if (!parts) return null;
          const classes = parts[1].slice(1).split('.');
          if (!classes.every((name) => list.includes(name))) return null;
          const states = parts[2].match(/:[\w-]+|\[[^\]]+\]/g) ?? [];
          return { rule, state: states.join(''), specificity: classes.length + states.length };
        }),
      )
      .filter((match) => match !== null);
    for (const state of new Set(['', ...matching.map((match) => match.state)])) {
      const applied = matching
        .filter((match) => match.state === '' || match.state === state)
        .sort((a, b) => a.specificity - b.specificity || a.rule.order - b.rule.order);
      // The colours the winning declaration gives; a transparent background shows what is behind.
      const last = (names: string[], behind: Set<string>) =>
        applied.reduce<Iterable<string> | null>((found, { rule }) => {
          const given = names.flatMap((name) => (rule.declarations.has(name) ? colourOf(rule, name) : []));
          if (given.length > 0) return given;
          const clear = names.some((name) => /\btransparent\b/i.test(rule.declarations.get(name) ?? ''));
          return clear ? behind : found;
        }, null);
      const front = last(['color'], texts);
      const back = last(['background', 'background-color'], backgrounds);
      if (front === null && back === null) continue;
      const where = `.${list.join('.')}${state}`;
      for (const each of front ?? texts) for (const behind of back ?? backgrounds) pairs.push([each, behind, where]);
    }
  }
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

/** The class lists the components render, such as `btn` and `btn btn-quiet`. */
const CLASS_LISTS = [
  ...new Set(
    Object.values(import.meta.glob<string>('./**/*.tsx', { query: '?raw', import: 'default', eager: true })).flatMap(
      (source) => [...source.matchAll(/className="([^"]+)"/g)].map(([, names]) => names.trim()),
    ),
  ),
].map((names) => names.split(/\s+/));

test('the stylesheet meets WCAG AA contrast for text and focus rings', () => {
  const rules = rulesOf(css);
  assert.isAtLeast(rules.length, 50);
  assert.isTrue(rules.some((rule) => rule.declarations.has('outline')));
  assert.deepInclude(CLASS_LISTS, ['btn', 'btn-quiet']);
  assert.deepEqual(contrastProblems(css, CLASS_LISTS), []);
});

test('classes rendered together are checked with the colours that win the cascade', () => {
  const buttons = `${ROOT} .btn { color: #fff; background: #000; } .btn:disabled { color: #000; background: #e9e9e9; }`;
  const quiet = '.btn-quiet { color: var(--ink); background: #fff; }';
  assert.deepEqual(contrastProblems(`${buttons} ${quiet}`, [['btn', 'btn-quiet']]), []);
  // Without its own text colour, a quiet button keeps .btn's white text on its white background.
  assert.deepEqual(contrastProblems(`${buttons} .btn-quiet { background: #fff; }`, [['btn', 'btn-quiet']]), [
    '.btn.btn-quiet: text #ffffff on #ffffff is 1.00:1, below 4.5:1',
  ]);
  // A state that wins the cascade is checked as its own pair.
  assert.deepEqual(
    contrastProblems(`${buttons} ${quiet} .btn:disabled { color: #999; }`, [['btn', 'btn-quiet']]).filter((problem) =>
      problem.startsWith('.btn.btn-quiet:disabled'),
    ),
    ['.btn.btn-quiet:disabled: text #999999 on #e9e9e9 is 2.35:1, below 4.5:1'],
  );
  // A state of a single class is checked too: white text on a hover that turns white.
  assert.deepEqual(contrastProblems(`${buttons} .btn:hover { background: #fff; }`, [['btn']]), [
    '.btn:hover: text #ffffff on #ffffff is 1.00:1, below 4.5:1',
  ]);
  // A transparent background shows what is behind, so white text is checked against the page.
  assert.deepEqual(contrastProblems(`${buttons} .btn-quiet { background: transparent; }`, [['btn', 'btn-quiet']]), [
    '.btn.btn-quiet: text #ffffff on #dceeff is 1.19:1, below 4.5:1',
  ]);
});

test('an outline in the text colour is checked in that colour', () => {
  assert.deepEqual(
    contrastProblems(
      `${ROOT} .zone:focus { color: #4da2ff; background: #000; outline-style: solid; outline-width: 3px; }`,
    ),
    ['.zone:focus: outline #4da2ff on #dceeff is 2.23:1, below 3:1'],
  );
  assert.deepEqual(contrastProblems(`${ROOT} .pill { color: #4da2ff; background: #000; outline: 3px solid; }`), [
    '.pill: outline #4da2ff on #dceeff is 2.23:1, below 3:1',
  ]);
  // Without its own colour, it is checked in each inherited text colour.
  assert.deepEqual(contrastProblems(`${ROOT} .zone:focus { outline: 3px solid; }`), []);
  assert.deepEqual(contrastProblems(`${ROOT} .zone:focus { outline: none; }`), []);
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
  for (const value of ['3px solid rgb(77 162 255)', '3px solid blue', 'hsl(0 0% 50%)', '3px solid currentColor']) {
    assert.throws(() => contrastProblems(`${ROOT} .zone { outline: ${value}; }`), /cannot be checked/);
  }
  // currentColor is refused wherever it is used, even through a custom property.
  assert.throws(() => contrastProblems(`${ROOT} .zone { background: currentColor; }`), /cannot be checked/);
  assert.throws(
    () =>
      contrastProblems(
        `${ROOT} .zone { --ring: currentColor; color: #4da2ff; background: #000; outline: 3px solid #000; outline-color: var(--ring); }`,
      ),
    /cannot be checked/,
  );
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
