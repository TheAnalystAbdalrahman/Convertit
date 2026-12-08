import { describe, expect, it } from 'vitest';
import { readPages as read } from './pages';
import { say } from '../i18n/i18n';
import { t } from '../testing/english';

/** What `text` picks, with any error written in English. */
const readPages = (text: string, pages: number) => {
  const picked = read(text, pages);
  return 'error' in picked ? { error: say(picked.error, t) } : picked;
};

describe('typed pages', () => {
  it('counts pages and ranges in any direction, with repeats', () => {
    expect(readPages(' 1-3, 5 ,9-7,5', 9)).toEqual({ count: 8 });
    expect(readPages('', 4)).toEqual({ count: 4 });
    expect(readPages('  ', 1)).toEqual({ count: 1 });
    expect(readPages('2-2', 3)).toEqual({ count: 1 });
    // Trimmed as Rust trims: U+0085 is space, U+FEFF is not.
    expect(readPages('\u00851\u0085', 3)).toEqual({ count: 1 });
    expect(readPages('\u3000 2 - 3\u2028', 3)).toEqual({ count: 2 });
    expect(readPages('\u0085', 3)).toEqual({ count: 3 });
  });

  it('refuses what Rust refuses, with the same words', () => {
    const invalid = { error: 'Type pages as numbers and ranges separated by commas, such as 1-3, 5.' };
    for (const bad of ['z', '1-z', 'r1', '1:even', '1-2-3', '1,,2', ',', '-', '1-', '-3', '1.5', '+1', '１', '1 2']) {
      expect(readPages(bad, 9), bad).toEqual(invalid);
    }
    expect(readPages('\ufeff1\ufeff', 9)).toEqual(invalid);
    expect(readPages('\ufeff', 9)).toEqual(invalid);
    expect(readPages('0', 9)).toEqual({ error: 'Pages are counted from 1.' });
    expect(readPages('3-0', 9)).toEqual({ error: 'Pages are counted from 1.' });
    expect(readPages('2,10', 9)).toEqual({ error: 'There is no page 10: this PDF has 9 pages.' });
    expect(readPages('4', 1)).toEqual({ error: 'There is no page 4: this PDF has 1 page.' });
    expect(readPages('99999999999', 9)).toEqual({ error: 'There is no page 4294967295: this PDF has 9 pages.' });
    expect(readPages('1,'.repeat(600), 9)).toEqual({ error: 'This page list is too long.' });
  });
});
