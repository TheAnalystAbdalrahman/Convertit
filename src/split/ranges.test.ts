import { assert, test } from 'vitest';
import { everyPage, MAX_RANGES, overlaps, partName, rangeLabel as label, readRanges as read } from './ranges';
import { say } from '../i18n/i18n';
import { t } from '../testing/english';

/** The ranges, or the problem written in English. */
const readRanges = (text: string, pages: number) => {
  const ranges = read(text, pages);
  return Array.isArray(ranges) ? ranges : say(ranges, t);
};
/** A range's label, written in English. */
const rangeLabel = (...args: Parameters<typeof label>) => say(label(...args), t);

test('ranges are pages, ranges and open ranges separated by commas', () => {
  assert.deepEqual(readRanges(' 1-3, 5 ,8-', 9), [
    { first: 1, last: 3 },
    { first: 5, last: 5 },
    { first: 8, last: null },
  ]);
  assert.deepEqual(readRanges('2 - 4,2-4', 9), [
    { first: 2, last: 4 },
    { first: 2, last: 4 },
  ]);
  assert.deepEqual(readRanges('9-9', 9), [{ first: 9, last: 9 }]);
});

test('ranges Rust would refuse are refused with its words', () => {
  const invalid = 'Type pages and ranges separated by commas, such as 1-3, 5 or 8- for page 8 to the end.';
  for (const bad of ['z', '1-z', '-3', '1,,2', ',', '1-2-3', '1.5', '+1', '１', '1 2', '1:3']) {
    assert.equal(readRanges(bad, 9), invalid, bad);
  }
  assert.equal(readRanges('  ', 9), 'Type the pages to split out, such as 1-3, 5 or 8-.');
  assert.equal(readRanges('0', 9), 'Pages are counted from 1.');
  assert.equal(readRanges('2-0', 9), 'Pages are counted from 1.');
  assert.equal(readRanges('5-3', 9), 'The range 5-3 ends before it starts.');
  // Rust checks every range's form before any page count.
  assert.equal(readRanges('20, 5-3', 9), 'The range 5-3 ends before it starts.');
  assert.equal(readRanges('2, 10-', 9), 'There is no page 10: this PDF has 9 pages.');
  assert.equal(readRanges('1-4', 1), 'There is no page 4: this PDF has 1 page.');
  assert.equal(readRanges('99999999999', 9), 'There is no page 4294967295: this PDF has 9 pages.');
  assert.equal(
    readRanges(Array.from({ length: MAX_RANGES + 1 }, () => '1').join(','), 9),
    'A PDF can be split into at most 1,000 files at a time.',
  );
});

test('every page, labels, names and overlaps', () => {
  assert.deepEqual(everyPage(3), [
    { first: 1, last: 1 },
    { first: 2, last: 2 },
    { first: 3, last: 3 },
  ]);
  assert.equal(rangeLabel({ first: 2, last: 3 }, 9), 'Pages 2-3');
  assert.equal(rangeLabel({ first: 8, last: null }, 9), 'Pages 8-9');
  assert.equal(rangeLabel({ first: 9, last: null }, 9), 'Page 9');
  assert.equal(partName('report', { first: 2, last: 3 }, 9), 'report pages 2-3.pdf');
  assert.equal(partName('report', { first: 5, last: 5 }, 9), 'report page 5.pdf');
  assert.equal(partName('report', { first: 4, last: null }, 9), 'report pages 4-9.pdf');
  assert.isFalse(
    overlaps(
      [
        { first: 4, last: 5 },
        { first: 1, last: 3 },
        { first: 6, last: null },
      ],
      9,
    ),
  );
  assert.isTrue(
    overlaps(
      [
        { first: 1, last: 3 },
        { first: 3, last: 3 },
      ],
      9,
    ),
  );
  assert.isTrue(
    overlaps(
      [
        { first: 5, last: null },
        { first: 1, last: 6 },
      ],
      9,
    ),
  );
});
