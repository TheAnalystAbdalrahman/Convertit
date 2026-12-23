import { describe, expect, it } from 'vitest';
import {
  DEFAULT_PHOTO_LIMIT,
  initialOrder,
  keepsType,
  leaveOut,
  limitText,
  mergeAdvance,
  mergeKind,
  mergeText,
  move,
  PHOTO_LIMITS,
  type MergeState,
} from './model';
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
    expect(mergeKind([pdf(2), song])).toEqual({ kind: 'mixed', photos: false });
    expect(mergeKind([pdf(2), undefined])).toEqual({ kind: 'pdf', pages: null });
    expect(mergeKind([pdf(2), { error: 'Damaged.' }])).toEqual({ kind: 'pdf', pages: null });
    expect(mergeKind([undefined, { error: 'Damaged.' }])).toBeNull();
    expect(mergeKind([])).toBeNull();
  });

  it('tells photos, which become a PDF, from photos mixed with other files', () => {
    const photo: FileDetail = { image: { format: 'heic', width: 4000, height: 3000 } };
    expect(mergeKind([photo])).toEqual({ kind: 'photos' });
    expect(mergeKind([photo, undefined, { error: 'Damaged.' }])).toEqual({ kind: 'photos' });
    expect(mergeKind([photo, song])).toEqual({ kind: 'mixed', photos: true });
    expect(mergeKind([photo, pdf(1)])).toEqual({ kind: 'mixed', photos: false });
    expect(mergeKind([photo, song, pdf(1)])).toEqual({ kind: 'mixed', photos: false });
  });

  it('offers size limits Rust accepts, written as upload forms write them', () => {
    expect(PHOTO_LIMITS.map(limitText)).toEqual(['500 KB', '1 MB', '2 MB', '5 MB', '10 MB', '25 MB']);
    expect(PHOTO_LIMITS).toContain(DEFAULT_PHOTO_LIMIT);
    // Rust's photo_pdf::MIN_LIMIT and MAX_LIMIT.
    for (const bytes of PHOTO_LIMITS) expect(bytes >= 50_000 && bytes <= 200_000_000).toBe(true);
  });

  it('keeps the sizes Rust reports with a finished job', () => {
    const running: MergeState = { stage: 'running', step: 'checking', fraction: 1 };
    const sizes = { before: 9_000_000, after: 990_000 };
    expect(mergeAdvance(running, { kind: 'finished', name: 'a joined.pdf', sizes })).toMatchObject({ ok: true, sizes });
    expect(mergeAdvance(running, { kind: 'finished', name: 'a joined.pdf' })).not.toHaveProperty('sizes');
  });
});
