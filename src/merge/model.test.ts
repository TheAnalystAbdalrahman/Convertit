import { describe, expect, it } from 'vitest';
import { initialOrder, keepsType, leaveOut, mergeAdvance, mergeKind, mergeText, move, type MergeState } from './model';
import type { FileDetail } from '../convert/inspection';
import { t } from '../testing/english';

const running: MergeState = { stage: 'running', step: 'reading', fraction: null };

describe('merge order', () => {
  it('starts with every file in the order chosen', () => {
    expect(initialOrder(3)).toEqual([0, 1, 2]);
    expect(initialOrder(0)).toEqual([]);
  });

  it('moves a file up or down and leaves one out', () => {
    expect(move([0, 1, 2], 2, 0)).toEqual([2, 0, 1]);
    expect(move([0, 1, 2], 0, 1)).toEqual([1, 0, 2]);
    expect(move([0, 1, 2], 0, 3)).toEqual([0, 1, 2]);
    expect(move([0, 1, 2], -1, 0)).toEqual([0, 1, 2]);
    expect(leaveOut([2, 0, 1], 1)).toEqual([2, 1]);
  });
});

describe('a running merge', () => {
  it('reads as checking, merging with progress, then checking the result', () => {
    expect(mergeText(running, t)).toBe('Checking that the files can be merged…');
    const merging = mergeAdvance(running, { kind: 'merging' });
    expect(mergeText(merging, t)).toBe('Merging…');
    const halfway = mergeAdvance(merging, { kind: 'progress', outSeconds: 1, fraction: 0.42, done: false });
    expect(mergeText(halfway, t)).toBe('Merging: 42%');
    expect(mergeText(mergeAdvance(halfway, { kind: 'validating' }), t)).toBe('Checking the merged file…');
  });

  it('ends once, naming the merged file or the reason', () => {
    const saved = mergeAdvance(running, { kind: 'finished', name: 'a joined.m4a' });
    expect(saved).toEqual({
      stage: 'ended',
      ok: true,
      saved: 'a joined.m4a',
      message: { key: 'merge.saved', params: { name: 'a joined.m4a' } },
    });
    expect(mergeText(saved, t)).toBe('Saved a joined.m4a next to the first file.');
    // Nothing changes an ended merge.
    expect(mergeAdvance(saved, { kind: 'failed', message: 'late', cleaned: true })).toBe(saved);
    expect(mergeText(mergeAdvance(running, { kind: 'cancelled', cleaned: true }), t)).toBe(
      'Merge cancelled. No merged file was kept.',
    );
    expect(mergeText(mergeAdvance(running, { kind: 'failed', message: 'b.m4a cannot be merged.', cleaned: false }), t)).toBe(
      'b.m4a cannot be merged. A temporary file could not be removed.',
    );
  });
});

describe('what is merged', () => {
  const pdf = (pages: number): FileDetail => ({ pdf: { pages, repaired: false } });
  const song: FileDetail = {
    summary: { container: 'mov', durationSeconds: 1, hasVideo: false, audio: [], subtitles: [] },
  };

  it('adds up the pages of PDFs, counting a file listed twice twice', () => {
    expect(mergeKind([pdf(3), pdf(1), pdf(3)])).toEqual({ kind: 'pdf', pages: 7 });
  });

  it('keeps only the media types Convertit writes', () => {
    for (const name of ['a.mp4', 'b.M4A', 'c d.wav']) expect(keepsType(name)).toBe(true);
    for (const name of ['a.mov', 'a.mkv', 'a.webm', 'a.pdf', 'mp4', '.mp4', 'a.mp4.part']) {
      expect(keepsType(name)).toBe(false);
    }
  });

  it('tells media from a mix, and leaves out files not read or unreadable', () => {
    expect(mergeKind([song, song])).toEqual({ kind: 'media' });
    expect(mergeKind([pdf(2), song])).toEqual({ kind: 'mixed' });
    expect(mergeKind([pdf(2), undefined])).toEqual({ kind: 'pdf', pages: null });
    expect(mergeKind([pdf(2), { error: 'Damaged.' }])).toEqual({ kind: 'pdf', pages: null });
    expect(mergeKind([undefined, { error: 'Damaged.' }])).toBeNull();
    expect(mergeKind([])).toBeNull();
  });
});
