/** Checksums page model (#136): files, their SHA-256 and comparison with an expected value. */
import { sizeText } from '../compress/model';
import type { Message } from '../i18n/i18n';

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
export function progress(done: number, total: number): Message {
  return { key: 'checksums.progress', params: { done: sizeText(Math.min(done, total)), total: sizeText(total) } };
}

/** The summary after a run: how many got a checksum, and how many compare as expected. */
export function summary(rows: FileRow[], expected: string | null): Message {
  const hashed = rows.filter((row) => row.sha256).length;
  const failed = rows.filter((row) => row.error).length;
  const calculated: Message =
    failed === 0
      ? { key: 'checksums.allCalculated', params: { count: hashed } }
      : hashed === 0
        ? { key: 'checksums.noneCalculated', params: { count: failed } }
        : { key: 'checksums.someCalculated', params: { count: hashed, failed } };
  const compared = rows.map((row) => comparison(row, expected)).filter((result) => result !== null);
  if (compared.length === 0) return calculated;
  const matches = compared.filter((result) => result === 'match').length;
  const list = rows.some((row) => row.listed);
  let against: Message;
  if (compared.length > 1) {
    const key = list ? 'checksums.someMatchList' : 'checksums.someMatchPasted';
    against = { key, params: { count: compared.length, matches } };
  } else if (matches) {
    against = { key: list ? 'checksums.matchesList' : 'checksums.matchesPasted' };
  } else {
    against = { key: list ? 'checksums.mismatchesList' : 'checksums.mismatchesPasted' };
  }
  return { key: 'checksums.summary', params: { calculated, compared: against } };
}

/** A nonzero ID for one calculation, so a Stop is applied to that run only. */
export function newRunId(): number {
  return Math.floor(Math.random() * 2 ** 52) + 1;
}
