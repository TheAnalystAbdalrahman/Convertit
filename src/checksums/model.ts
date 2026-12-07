/** Checksums page model (#136): files, their SHA-256 and comparison with an expected value. */
import { sizeText } from '../compress/model';

/** Sent by Rust while it calculates. Carries indexes, byte counts and digests, never paths. */
export type ChecksumUpdate =
  | { kind: 'started'; count: number; totalBytes: number }
  | { kind: 'progress'; index: number; doneBytes: number }
  | { kind: 'file'; index: number; sha256: string | null; error: string | null }
  | { kind: 'done' }
  | { kind: 'cancelled' };

export type ChecksumPick =
  | { kind: 'chosen'; names: string[]; skipped: string | null; version: number }
  | { kind: 'cancelled' };

/** One chosen file: waiting, its checksum, or why it has none. */
export interface FileRow {
  name: string;
  sha256: string | null;
  error: string | null;
}

/** A pasted checksum, with case and surrounding spaces ignored, or `null` when it is not one. */
export function expectedHash(text: string): string | null {
  const hash = text.trim().toLowerCase();
  return /^[0-9a-f]{64}$/.test(hash) ? hash : null;
}

/** How a row compares with the expected checksum, or `null` when there is nothing to compare. */
export function comparison(row: FileRow, expected: string | null): 'match' | 'mismatch' | null {
  if (!expected || !row.sha256) return null;
  return row.sha256 === expected ? 'match' : 'mismatch';
}

/** Such as "Read 1.2 GB of 3.4 GB". */
export function progressText(done: number, total: number): string {
  return `Read ${sizeText(Math.min(done, total))} of ${sizeText(total)}`;
}

/** The summary after a run: how many got a checksum, and how many compare as expected. */
export function summaryText(rows: FileRow[], expected: string | null): string {
  const hashed = rows.filter((row) => row.sha256).length;
  const failed = rows.filter((row) => row.error).length;
  const files = (count: number) => `${count} file${count === 1 ? '' : 's'}`;
  let text =
    failed === 0
      ? `Calculated the checksum of ${files(hashed)}.`
      : hashed === 0
        ? `No checksum could be calculated for ${files(failed)}.`
        : `Calculated ${files(hashed)}; ${failed} could not be checked.`;
  if (expected && hashed > 0) {
    const matches = rows.filter((row) => comparison(row, expected) === 'match').length;
    text +=
      matches === 0
        ? ' None match the expected checksum.'
        : ` ${files(matches)} ${matches === 1 ? 'matches' : 'match'} the expected checksum.`;
  }
  return text;
}

/** A nonzero ID for one calculation, so a Stop is applied to that run only. */
export function newRunId(): number {
  return Math.floor(Math.random() * 2 ** 52) + 1;
}
