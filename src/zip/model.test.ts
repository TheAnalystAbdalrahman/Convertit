import { describe, expect, it } from 'vitest';
import { t } from '../testing/english';
import { unzipStatus, zipAdvance, zipStatus, type ZipState } from './model';

const running: ZipState = { stage: 'running', step: 'packing', fraction: null };

describe('a running zip', () => {
  it('reads as zipping with progress, then checking the zip', () => {
    expect(zipStatus(running, 'photos', t)).toBe('Zipping…');
    const packing = zipAdvance(running, { kind: 'progress', outSeconds: null, fraction: 0.426, done: false });
    expect(zipStatus(packing, 'photos', t)).toBe('Zipping: 42%');
    const checking = zipAdvance(packing, { kind: 'validating' });
    expect(zipStatus(checking, 'photos', t)).toBe('Checking the zip…');
  });

  it('ends once, and ignores what comes after', () => {
    const ended = zipAdvance(running, { kind: 'finished', name: 'photos.zip' });
    expect(zipStatus(ended, 'photos', t)).toBe('Saved photos.zip next to photos.');
    expect(zipAdvance(ended, { kind: 'progress', outSeconds: null, fraction: 0.5, done: false })).toBe(ended);
    expect(zipAdvance(ended, { kind: 'cancelled', cleaned: true })).toBe(ended);
    expect(zipAdvance({ stage: 'idle' }, { kind: 'validating' })).toEqual({ stage: 'idle' });
  });

  it('reads each ending', () => {
    const end = (ending: Parameters<typeof zipAdvance>[1]) => zipStatus(zipAdvance(running, ending), 'photos', t);
    expect(end({ kind: 'finished', name: 'photos.zip', note: '1 link was left out: links are never followed.' })).toBe(
      'Saved photos.zip next to photos. 1 link was left out: links are never followed.',
    );
    expect(end({ kind: 'cancelled', cleaned: true })).toBe('Zip cancelled. No zip was kept.');
    expect(end({ kind: 'cancelled', cleaned: false })).toBe('Zip cancelled, but a temporary file could not be removed.');
    expect(end({ kind: 'failed', message: 'The drive is full.', cleaned: true })).toBe('The drive is full.');
    expect(end({ kind: 'failed', message: 'The drive is full.', cleaned: false })).toBe(
      'The drive is full. A temporary file could not be removed.',
    );
    expect(zipStatus({ stage: 'idle' }, 'photos', t)).toBe('');
  });
});

describe('unpacking', () => {
  it('reads its progress and each ending', () => {
    expect(unzipStatus(running, 'photos.zip', t)).toBe('Unpacking…');
    const half = zipAdvance(running, { kind: 'progress', outSeconds: null, fraction: 0.5, done: false });
    expect(unzipStatus(half, 'photos.zip', t)).toBe('Unpacking: 50%');
    const end = (ending: Parameters<typeof zipAdvance>[1]) => unzipStatus(zipAdvance(running, ending), 'photos.zip', t);
    const note = '2 links were left out: links in archives are never created.';
    expect(end({ kind: 'finished', name: 'photos' })).toBe('Unpacked photos.zip into photos.');
    expect(end({ kind: 'finished', name: 'photos', note })).toBe(`Unpacked photos.zip into photos. ${note}`);
    expect(end({ kind: 'cancelled', cleaned: true })).toBe('Unpacking cancelled. Nothing was kept.');
    expect(end({ kind: 'cancelled', cleaned: false })).toBe(
      'Unpacking cancelled, but the temporary folder could not be removed.',
    );
    expect(end({ kind: 'failed', message: 'This archive is damaged.', cleaned: true })).toBe('This archive is damaged.');
    expect(unzipStatus({ stage: 'idle' }, 'photos.zip', t)).toBe('');
  });
});
