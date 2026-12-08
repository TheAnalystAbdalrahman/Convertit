import { assert, test } from 'vitest';
import { say } from '../i18n/i18n';
import { t } from '../testing/english';
import { comparison, expectedHash, newRunId, progress, summary, type FileRow } from './model';

const progressText = (done: number, total: number) => say(progress(done, total), t);
const summaryText = (rows: FileRow[], expected: string | null) => say(summary(rows, expected), t);

const ABC = 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad';
const row = (sha256: string | null, error: string | null = null, listed: string | null = null): FileRow => ({
  name: 'a.txt',
  sha256,
  error,
  listed,
});

test('a pasted checksum ignores case and surrounding spaces', () => {
  assert.strictEqual(expectedHash(`  ${ABC.toUpperCase()}\r\n`), ABC);
  assert.strictEqual(expectedHash(ABC), ABC);
});

test('anything other than 64 hexadecimal characters is not a checksum', () => {
  for (const text of ['', ABC.slice(1), `${ABC}0`, ABC.replace('b', 'g'), `${ABC.slice(0, 32)} ${ABC.slice(32)}`]) {
    assert.strictEqual(expectedHash(text), null, text);
  }
});

test('each file matches or does not, and files without a checksum are not compared', () => {
  assert.strictEqual(comparison(row(ABC), ABC), 'match');
  assert.strictEqual(comparison(row(ABC), 'e'.repeat(64)), 'mismatch');
  assert.strictEqual(comparison(row(ABC), null), null);
  assert.strictEqual(comparison(row(null, 'The file could not be read.'), ABC), null);
  assert.strictEqual(comparison(row(null), ABC), null);
});

test("a checksum file's own checksum is used in place of a pasted one", () => {
  assert.strictEqual(comparison(row(ABC, null, ABC), 'e'.repeat(64)), 'match');
  assert.strictEqual(comparison(row(ABC, null, 'e'.repeat(64)), ABC), 'mismatch');
  assert.strictEqual(comparison(row(ABC, null, ABC), null), 'match');
});

test('progress never reads more than the total', () => {
  assert.strictEqual(progressText(512 * 1024, 2 * 1024 * 1024), 'Read 512 KB of 2.0 MB');
  assert.strictEqual(progressText(5 * 1024 * 1024, 2 * 1024 * 1024), 'Read 2.0 MB of 2.0 MB');
});

test('the summary counts checksums, failures and matches', () => {
  assert.strictEqual(summaryText([row(ABC)], null), 'Calculated the checksum of 1 file.');
  assert.strictEqual(
    summaryText([row(ABC), row(null, 'x')], ABC),
    'Calculated 1 file; 1 could not be checked. It matches the expected checksum.',
  );
  assert.strictEqual(
    summaryText([row(ABC), row(ABC)], 'e'.repeat(64)),
    'Calculated the checksum of 2 files. 0 of 2 match the expected checksum.',
  );
  assert.strictEqual(
    summaryText([row(ABC, null, ABC), row(ABC, null, 'e'.repeat(64)), row(null, 'x', ABC)], null),
    'Calculated 2 files; 1 could not be checked. 1 of 2 match the checksum file.',
  );
  assert.strictEqual(summaryText([row(null, 'x')], ABC), 'No checksum could be calculated for 1 file.');
});

test('run IDs are never zero', () => {
  for (let i = 0; i < 100; i += 1) assert.ok(newRunId() >= 1);
});
