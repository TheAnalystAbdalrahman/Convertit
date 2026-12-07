/** Checksums page model (#136): files, their SHA-256 and comparison with an expected value. */
import { sizeText } from '../compress/model';

/** Sent by Rust while it calculates. Carries indexes, byte counts and digests, never paths. */
export type ChecksumUpdate =
  | { kind: 'started'; count: number; totalBytes: number }
  | { kind: 'progress'; index: number; doneBytes: number }
  | { kind: 'file'; index: number; sha256: string | null; error: string | null }
  | { kind: 'done' }
  | { kind: 'cancelled' };

/** What Save checksum list did. */
export type ExportOutcome = { kind: 'saved'; count: number; name: string } | { kind: 'cancelled' };

export type ChecksumPick =
  | { kind: 'chosen'; names: string[]; skipped: string | null; version: number }
  /** The files a checksum file lists, each with the SHA-256 it should have. */
  | { kind: 'listed'; names: string[]; expected: string[]; unreadableLines: number; version: number }
  | { kind: 'cancelled' };

/** One chosen file: waiting, its checksum, or why it has none. */
export interface FileRow {
  name: string;
  sha256: string | null;
  error: string | null;
  /** The checksum a checksum file lists for it; it takes the place of a pasted one. */
  listed: string | null;
}

/** A pasted checksum, with case and surrounding spaces ignored, or `null` when it is not one. */
export function expectedHash(text: string): string | null {
  const hash = text.trim().toLowerCase();
  return /^[0-9a-f]{64}$/.test(hash) ? hash : null;
}

/** How a row compares with its listed checksum, else the pasted one, or `null` when there is
 * nothing to compare. */
export function comparison(row: FileRow, pasted: string | null): 'match' | 'mismatch' | null {
  const expected = row.listed ?? pasted;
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
  const compared = rows.map((row) => comparison(row, expected)).filter((result) => result !== null);
  if (compared.length > 0) {
    const matches = compared.filter((result) => result === 'match').length;
    const against = rows.some((row) => row.listed) ? 'the checksum file' : 'the expected checksum';
    text +=
      compared.length === 1
        ? ` It ${matches ? 'matches' : 'does not match'} ${against}.`
        : ` ${matches} of ${compared.length} match ${against}.`;
  }
  return text;
}

/** A nonzero ID for one calculation, so a Stop is applied to that run only. */
export function newRunId(): number {
  return Math.floor(Math.random() * 2 ** 52) + 1;
}
