import { assert, test } from 'vitest';
import type { Row } from '../convert/queue';
import { applyEvent, batchStatus } from '../convert/queue';
import { compressBlocker, compressRowStatus, compressStatus, savingText, sizeText } from './model';
import { t } from '../testing/english';
import { say } from '../i18n/i18n';

test('sizes read as Rust writes them', () => {
  assert.equal(sizeText(300), '1 KB');
  assert.equal(sizeText(512 * 1024), '512 KB');
  assert.equal(sizeText(5 * 1024 * 1024 + 300 * 1024), '5.3 MB');
  assert.equal(sizeText(12 * 1024 * 1024 + 300 * 1024), '12 MB');
  assert.equal(sizeText(1.5 * 1024 ** 3), '1.5 GB');
  assert.equal(savingText({ before: 2_000_000, after: 1_500_000 }, t), '1.9 MB to 1.4 MB, 25% smaller');
  assert.equal(savingText({ before: 1_000_000, after: 999_000 }, t), '977 KB to 976 KB, slightly smaller');
  // Exact savings are not rounded down by floating point.
  assert.equal(savingText({ before: 100_000, after: 71_000 }, t), '98 KB to 69 KB, 29% smaller');
});

test('only PDFs that could be read are compressed', () => {
  assert.isNull(compressBlocker({ pdf: { pages: 3, repaired: false } }));
  assert.deepEqual(compressBlocker(undefined), { key: 'compress.notRead' });
  assert.equal(compressBlocker({ error: 'This PDF needs a password.' }), 'This PDF needs a password.');
  assert.deepEqual(compressBlocker({ image: { format: 'png', width: 2, height: 2 } }), { key: 'compress.onlyPdf' });
  assert.equal(say(compressBlocker(undefined)!, t), 'Wait until this file has been read.');
});

const waiting = (name: string, item: number | null = 0): Row => ({
  name,
  item,
  state: item === null ? { stage: 'skipped', reason: 'Only PDFs can be compressed so far.' } : { stage: 'waiting' },
  outcome: null,
});

test('each file says what happened to it, with the saving', () => {
  let row = applyEvent(waiting('report.pdf'), { kind: 'optimizing' });
  assert.equal(compressRowStatus(row, undefined, t), 'Compressing…');
  row = applyEvent(row, { kind: 'validating' });
  assert.equal(compressRowStatus(row, undefined, t), 'Checking the result…');
  const sizes = { before: 2_000_000, after: 1_500_000 };
  const smaller = applyEvent(row, { kind: 'finished', name: 'report optimized.pdf', sizes });
  assert.equal(smaller.outcome, 'converted');
  assert.equal(compressRowStatus(smaller, sizes, t), 'Saved report optimized.pdf: 1.9 MB to 1.4 MB, 25% smaller.');
  const message = 'This PDF is digitally signed. Optimizing it would invalidate the signature, so it was left as it is.';
  const kept = applyEvent(row, { kind: 'skipped', message, cleaned: true });
  assert.equal(kept.outcome, 'kept');
  assert.equal(compressRowStatus(kept, undefined, t), message);
});

test('the batch reads as one line, counting files left as they were', () => {
  const sizes = new Map([[0, { before: 3_000_000, after: 1_000_000 }]]);
  const smaller = applyEvent(waiting('a.pdf'), { kind: 'finished', name: 'a optimized.pdf' });
  const kept = applyEvent(waiting('b.pdf', 1), { kind: 'skipped', message: 'No saving.', cleaned: true });
  const failed = applyEvent(waiting('c.pdf', 2), { kind: 'failed', message: 'Damaged.', cleaned: true });
  const rows = [smaller, kept, failed, waiting('d.png', null)];
  assert.equal(compressStatus(rows, false, sizes, t), 'Compressing 3 files: 3 done.');
  assert.equal(
    compressStatus(rows, true, sizes, t),
    'Done: 1 smaller, 1 left as it was, 1 failed, 1 skipped. 1.9 MB saved in all.',
  );
  assert.equal(compressStatus([kept, kept], true, new Map(), t), 'Done: 0 smaller, 2 left as they were.');
  assert.equal(compressStatus([waiting('a.pdf')], false, new Map(), t), 'Compressing a.pdf…');
  assert.equal(compressStatus([kept], true, new Map(), t), 'No saving.');
  // Convert's own line counts them too, should one ever reach it.
  assert.equal(batchStatus([smaller, kept], true, t), 'Done: 1 converted, 1 left as it was.');
});
