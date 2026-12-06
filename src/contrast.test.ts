import { assert, test } from 'vitest';
import css from './styles.css?raw';

/** The colours named in `:root`, such as `--ink: #000`. */
const tokens = new Map([...css.matchAll(/--([a-z]+):\s*(#[0-9a-f]{3,6})\s*;/gi)].map(([, name, hex]) => [name, hex]));

/** A colour as `#rgb`, `#rrggbb` or `var(--name)`; `null` for a system colour. */
function hexOf(value: string): string | null {
  const named = /^var\(--([a-z]+)\)$/i.exec(value.trim());
  const hex = named ? tokens.get(named[1]) : value.trim();
  if (hex === undefined) throw new Error(`Unknown colour ${value}`);
  return /^#[0-9a-f]{3}([0-9a-f]{3})?$/i.test(hex) ? hex : null;
}

/** WCAG 2.2 relative luminance. */
function luminance(hex: string): number {
  const digits = hex.length === 4 ? [...hex.slice(1)].map((digit) => digit + digit) : hex.slice(1).match(/../g)!;
  const [r, g, b] = digits.map((pair) => {
    const channel = parseInt(pair, 16) / 255;
    return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function ratio(a: string, b: string): number {
  const [light, dark] = [luminance(hexOf(a)!), luminance(hexOf(b)!)].sort((x, y) => y - x);
  return (light + 0.05) / (dark + 0.05);
}

/** Every background the stylesheet paints behind text, outlines and borders. */
const BACKGROUNDS = ['var(--sky)', 'var(--paper)', 'var(--blue)', 'var(--lavender)', 'var(--sun)'];

test('the stylesheet names its colours', () => {
  for (const name of ['ink', 'paper', 'sky', 'blue', 'lavender', 'sun']) assert.ok(tokens.has(name), name);
});

test('text meets WCAG AA contrast on the backgrounds it is shown on', () => {
  const pairs: [text: string, background: string][] = [
    ...BACKGROUNDS.map((background): [string, string] => ['var(--ink)', background]),
    // Pressed tools and buttons.
    ['var(--paper)', 'var(--ink)'],
    // Disabled buttons, which WCAG exempts, are kept readable anyway.
    ['var(--ink)', '#e9e9e9'],
    // Rename's unchanged rows, on the list and on the selected row.
    ['#444', 'var(--paper)'],
    ['#444', 'var(--lavender)'],
  ];
  for (const [text, background] of pairs) {
    assert.isAtLeast(ratio(text, background), 4.5, `${text} on ${background}`);
  }
});

test('every focus ring and outline stands out from every background', () => {
  const outlines = [...css.matchAll(/outline:\s*\d+px\s+solid\s+([^;]+);/g)].map(([, colour]) => colour);
  assert.isAtLeast(outlines.length, 2);
  for (const colour of outlines) {
    // System colours, used when Windows contrast themes are on, are Windows' to choose.
    if (hexOf(colour) === null) continue;
    for (const background of BACKGROUNDS) {
      assert.isAtLeast(ratio(colour, background), 3, `${colour} outline on ${background}`);
    }
  }
});
