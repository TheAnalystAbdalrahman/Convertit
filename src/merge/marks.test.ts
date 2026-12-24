import { describe, expect, it } from 'vitest';
import {
  addMark,
  inPage,
  marksText,
  MOST_MARKS,
  moveMark,
  NO_MARKS,
  type PageMarks,
  percent,
  removeMark,
  sizeMark,
  SMALLEST,
  turnMarks,
  UNITS,
} from './marks';

const one: PageMarks = { turns: 0, areas: [{ x: 500, y: 250, width: 3000, height: 800 }] };

describe('marks as Rust reads them', () => {
  it('writes nothing for a page neither turned nor marked', () => {
    expect(marksText(undefined)).toBe('');
    expect(marksText(NO_MARKS)).toBe('');
    expect(marksText({ turns: 3, areas: [] })).toBe('3');
    expect(marksText(one)).toBe('0:500,250,3000,800');
    const two: PageMarks = { turns: 1, areas: [...one.areas, { x: 6000, y: 9000, width: 1500, height: 500 }] };
    expect(marksText(two)).toBe('1:500,250,3000,800;6000,9000,1500,500');
  });

  it('keeps an area whole, large enough and inside the page', () => {
    expect(inPage({ x: -50, y: 9990.4, width: 10.2, height: 20_000 })).toEqual({
      x: 0,
      y: 0,
      width: SMALLEST,
      height: UNITS,
    });
    expect(inPage({ x: 9900, y: 12.6, width: 500, height: 300 })).toEqual({ x: 9500, y: 13, width: 500, height: 300 });
  });
});

describe('changing areas', () => {
  it('adds areas in the page, each aside from the last, up to the most a page holds', () => {
    let marks = NO_MARKS;
    for (let count = 1; count <= MOST_MARKS; count += 1) {
      marks = addMark(marks);
      expect(marks.areas).toHaveLength(count);
    }
    expect(addMark(marks)).toBe(marks);
    expect(marks.areas[0]).not.toEqual(marks.areas[1]);
    for (const { x, y, width, height } of marks.areas) {
      expect(x >= 0 && y >= 0 && x + width <= UNITS && y + height <= UNITS).toBe(true);
    }
    expect(NO_MARKS.areas).toHaveLength(0);
  });

  it('moves and sizes one area, never past the page nor too small', () => {
    expect(moveMark(one, 0, 100, -100).areas[0]).toEqual({ x: 600, y: 150, width: 3000, height: 800 });
    expect(moveMark(one, 0, -9000, 20_000).areas[0]).toEqual({ x: 0, y: 9200, width: 3000, height: 800 });
    expect(sizeMark(one, 0, 100, 100).areas[0]).toEqual({ x: 500, y: 250, width: 3100, height: 900 });
    expect(sizeMark(one, 0, 20_000, -5000).areas[0]).toEqual({ x: 500, y: 250, width: 9500, height: SMALLEST });
    // Another place leaves the areas as they are.
    expect(moveMark(one, 1, 100, 100)).toBe(one);
    expect(sizeMark(one, -1, 100, 100)).toBe(one);
    expect(removeMark(one, 0).areas).toEqual([]);
    expect(removeMark(one, 4).areas).toEqual(one.areas);
  });

  it('turns a page with its areas, and four turns bring everything back', () => {
    // The top left of the page goes to the top right when turned clockwise.
    const right = turnMarks(one, true);
    expect(right).toEqual({ turns: 1, areas: [{ x: 8950, y: 500, width: 800, height: 3000 }] });
    const left = turnMarks(one, false);
    expect(left).toEqual({ turns: 3, areas: [{ x: 250, y: 6500, width: 800, height: 3000 }] });
    expect(turnMarks(right, false)).toEqual(one);
    let turned = one;
    for (let turn = 0; turn < 4; turn += 1) turned = turnMarks(turned, true);
    expect(turned).toEqual(one);
    expect(percent(3549)).toBe(35);
  });
});
