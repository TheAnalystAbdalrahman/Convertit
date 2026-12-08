import type { Message } from '../i18n/i18n';

/**
 * Page ranges typed on the Split page for a PDF (#26), such as "1-3, 5, 8-", checked as
 * Rust's `pdf_split` checks them, which it does again before anything is copied.
 */

/** Pages `first` to `last`, 1-based; `last: null` runs to the end. Sent to Rust as is. */
export interface PageRange {
  first: number;
  last: number | null;
}

/** At most this many files from one split, as Rust allows. */
export const MAX_RANGES = 1000;

/** Rust reads page numbers as 32-bit; a larger number is past the end of any PDF. */
const U32_MAX = 4_294_967_295;

const INVALID: Message = { key: 'split.rangesInvalid' };

/** The page as typed, without the grouping a count gets. */
function pastEnd(page: number, pages: number): Message {
  return { key: 'pageList.noPage', params: { page: String(page), count: pages } };
}

/** Every page as its own file. */
export function everyPage(pages: number): PageRange[] {
  return Array.from({ length: pages }, (_, at) => ({ first: at + 1, last: at + 1 }));
}

/** The ranges typed in `text` for a PDF with `pages` pages, or what is wrong with them. */
export function readRanges(text: string, pages: number): PageRange[] | Message {
  if (text.trim() === '') return { key: 'split.typeRanges' };
  const ranges: PageRange[] = [];
  for (const part of text.split(',')) {
    const match = /^\s*(\d+)\s*(?:(-)\s*(\d*)\s*)?$/.exec(part);
    if (!match) return INVALID;
    const [, from, dash, to] = match;
    const first = Math.min(Number(from), U32_MAX);
    const last = dash === undefined ? first : to === '' ? null : Math.min(Number(to), U32_MAX);
    ranges.push({ first, last });
  }
  return checkRanges(ranges, pages);
}

/** `ranges`, or the first problem Rust would find in them for a PDF with `pages` pages. */
export function checkRanges(ranges: PageRange[], pages: number): PageRange[] | Message {
  if (ranges.length === 0) return { key: 'split.chooseRange' };
  if (ranges.length > MAX_RANGES) return { key: 'split.tooManyRanges', params: { count: MAX_RANGES } };
  for (const { first, last } of ranges) {
    if (first === 0 || last === 0) return { key: 'pageList.fromOne' };
    if (last !== null && last < first) {
      return { key: 'split.rangeBackwards', params: { first: String(first), last: String(last) } };
    }
  }
  for (const { first, last } of ranges) {
    if (first > pages) return pastEnd(first, pages);
    if (last !== null && last > pages) return pastEnd(last, pages);
  }
  return ranges;
}

/** The first and last page a range takes from a PDF with `pages` pages. */
export function resolve({ first, last }: PageRange, pages: number): [number, number] {
  return [first, last ?? pages];
}

/** Such as "Pages 1-3" or "Page 5", for a range of a PDF with `pages` pages. Page numbers
 * are written as they are typed. */
export function rangeLabel(range: PageRange, pages: number): Message {
  const [first, last] = resolve(range, pages);
  return first === last
    ? { key: 'preset.page', params: { first: String(first) } }
    : { key: 'preset.pages', params: { first: String(first), last: String(last) } };
}

/** The name Rust gives a range's file, before any number it adds to keep it free, such as
 * "report pages 1-3.pdf". Rust may shorten a very long name. */
export function partName(stem: string, range: PageRange, pages: number): string {
  const [first, last] = resolve(range, pages);
  return first === last ? `${stem} page ${first}.pdf` : `${stem} pages ${first}-${last}.pdf`;
}

/** Whether any page is in more than one of `ranges`. */
export function overlaps(ranges: PageRange[], pages: number): boolean {
  const sorted = ranges.map((range) => resolve(range, pages)).sort((a, b) => a[0] - b[0]);
  return sorted.some(([first], at) => at > 0 && first <= sorted[at - 1][1]);
}
