/**
 * Page lists typed on the Merge page, such as "1-3, 5, 9-7", read by the same rules as
 * Rust's `pdf_pages` so the page can show the total and any mistake before a merge starts.
 * Rust checks them again when the merge runs.
 */

/** Longer lists are refused, as in Rust. */
export const MAX_PAGES_TEXT = 1000;

/** How many pages `text` picks from a PDF with `pages` pages, or what is wrong with it. */
export function readPages(text: string, pages: number): { count: number } | { error: string } {
  if (new TextEncoder().encode(text).length > MAX_PAGES_TEXT) return { error: 'This page list is too long.' };
  if (text.trim() === '') return { count: pages };
  const invalid = { error: 'Type pages as numbers and ranges separated by commas, such as 1-3, 5.' };
  const page = (part: string): number | { error: string } => {
    const digits = part.trim();
    if (!/^[0-9]+$/.test(digits)) return invalid;
    const number = Number(digits);
    if (number === 0) return { error: 'Pages are counted from 1.' };
    if (number > pages) {
      const shown = Number.isSafeInteger(number) && number <= 4_294_967_295 ? number : 4_294_967_295;
      return {
        error:
          pages === 1
            ? `There is no page ${shown}: this PDF has 1 page.`
            : `There is no page ${shown}: this PDF has ${pages} pages.`,
      };
    }
    return number;
  };
  let count = 0;
  for (const part of text.split(',')) {
    const dash = part.indexOf('-');
    const ends = dash === -1 ? [part] : [part.slice(0, dash), part.slice(dash + 1)];
    const read = ends.map(page);
    const problem = read.find((end): end is { error: string } => typeof end !== 'number');
    if (problem) return problem;
    const [first, last = first] = read as number[];
    count += Math.abs(last - first) + 1;
  }
  return { count };
}
