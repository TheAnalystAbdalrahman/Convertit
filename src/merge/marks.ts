/** What a user sets on a photo that becomes a page of a PDF (#261): quarter turns, and areas
 * to keep sharp. Rust reads the same text, as `photo_pdf::PageMarks`. */

/** A page's side, in the units an area's place and size are counted in. */
export const UNITS = 10_000;
/** The most areas one page can hold, as Rust's `photo_pdf::MOST_MARKS`. */
export const MOST_MARKS = 12;
/** The smallest side an area is given: a fiftieth of the page's. */
export const SMALLEST = 200;
/** How far an arrow key moves or sizes an area: a hundredth of the page's side. */
export const STEP = 100;

/** An area of the page as it is shown, after its turns, from its top left corner. */
export interface Mark {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** Quarter turns clockwise, and the areas marked on the turned page. */
export interface PageMarks {
  turns: 0 | 1 | 2 | 3;
  areas: Mark[];
}

export const NO_MARKS: PageMarks = { turns: 0, areas: [] };

/** `marks` as Rust reads them: blank for no turn and no area, else the turns and, after a
 * colon, each area's `x,y,width,height` with semicolons between. */
export function marksText(marks: PageMarks | undefined): string {
  if (!marks || (marks.turns === 0 && marks.areas.length === 0)) return '';
  if (marks.areas.length === 0) return String(marks.turns);
  const areas = marks.areas.map(({ x, y, width, height }) => [x, y, width, height].join(','));
  return `${marks.turns}:${areas.join(';')}`;
}

/** `mark` as whole units, at least {@link SMALLEST} each way where the page allows, and
 * inside the page. */
export function inPage(mark: Mark): Mark {
  const side = (size: number) => Math.min(UNITS, Math.max(SMALLEST, Math.round(size)));
  const width = side(mark.width);
  const height = side(mark.height);
  const place = (at: number, size: number) => Math.min(UNITS - size, Math.max(0, Math.round(at)));
  return { x: place(mark.x, width), y: place(mark.y, height), width, height };
}

/** `marks` with one more area, in the middle of the page and stepped aside from any area
 * already there; unchanged when the page holds {@link MOST_MARKS}. */
export function addMark(marks: PageMarks): PageMarks {
  if (marks.areas.length >= MOST_MARKS) return marks;
  const aside = (marks.areas.length % 6) * 300;
  const area = inPage({ x: 3500 + aside, y: 4250 + aside, width: 3000, height: 1500 });
  return { ...marks, areas: [...marks.areas, area] };
}

/** `marks` with area `at` moved by (`right`, `down`), kept inside the page. */
export function moveMark(marks: PageMarks, at: number, right: number, down: number): PageMarks {
  return change(marks, at, (mark) => ({ ...mark, x: mark.x + right, y: mark.y + down }));
}

/** `marks` with area `at` made wider by `wider` and taller by `taller` from its top left
 * corner, never past the page's edge nor under {@link SMALLEST}. */
export function sizeMark(marks: PageMarks, at: number, wider: number, taller: number): PageMarks {
  return change(marks, at, (mark) => ({
    ...mark,
    width: Math.min(UNITS - mark.x, mark.width + wider),
    height: Math.min(UNITS - mark.y, mark.height + taller),
  }));
}

function change(marks: PageMarks, at: number, make: (mark: Mark) => Mark): PageMarks {
  if (at < 0 || at >= marks.areas.length) return marks;
  return { ...marks, areas: marks.areas.map((mark, index) => (index === at ? inPage(make(mark)) : mark)) };
}

/** `marks` without area `at`. */
export function removeMark(marks: PageMarks, at: number): PageMarks {
  return { ...marks, areas: marks.areas.filter((_, index) => index !== at) };
}

/** `marks` after the page is turned a quarter turn, clockwise or not: each area stays over
 * the same part of the photo. */
export function turnMarks(marks: PageMarks, clockwise: boolean): PageMarks {
  const turns = ((marks.turns + (clockwise ? 1 : 3)) % 4) as PageMarks['turns'];
  const areas = marks.areas.map(({ x, y, width, height }) =>
    clockwise
      ? { x: UNITS - y - height, y: x, width: height, height: width }
      : { x: y, y: UNITS - x - width, width: height, height: width },
  );
  return { turns, areas };
}

/** A part of the page's side as a whole percentage, such as 35 for 3,500 units. */
export function percent(units: number): number {
  return Math.round(units / 100);
}
