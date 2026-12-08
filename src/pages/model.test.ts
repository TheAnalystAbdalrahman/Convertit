import { assert, test } from 'vitest';
import { editOf, outputName, pagesAdvance, pagesText, planPages as plan, type PagesState } from './model';
import { say } from '../i18n/i18n';
import { t } from '../testing/english';

/** A plan, with its error written in English. */
const planPages = (...args: Parameters<typeof plan>) => {
  const planned = plan(...args);
  return 'error' in planned ? { error: say(planned.error, t) } : planned;
};

test('Rust is asked for the change chosen', () => {
  assert.deepEqual(editOf('rotate', 270), { rotate: 270 });
  assert.equal(editOf('delete', 90), 'delete');
  assert.equal(editOf('extract', 180), 'extract');
});

test('rotating keeps every page, and blank pages turn them all', () => {
  assert.deepEqual(planPages('rotate', '', 9), { pages: 9 });
  assert.deepEqual(planPages('rotate', ' 2-3 ', 9), { pages: 9 });
  assert.deepEqual(planPages('rotate', '10', 9), { error: 'There is no page 10: this PDF has 9 pages.' });
});

test('deleting leaves out each page typed once, however often it is typed', () => {
  assert.deepEqual(planPages('delete', '2', 9), { pages: 8 });
  assert.deepEqual(planPages('delete', '1-3, 2, 3-1, 9', 9), { pages: 5 });
  assert.deepEqual(planPages('delete', '5-3, 4-6', 9), { pages: 5 });
  assert.deepEqual(planPages('delete', '1-8', 9), { pages: 1 });
  assert.deepEqual(planPages('delete', '9-1', 9), {
    error: 'A PDF needs at least one page, so not every page can be deleted.',
  });
  assert.deepEqual(planPages('delete', '1, 2', 2), {
    error: 'A PDF needs at least one page, so not every page can be deleted.',
  });
});

test('extracting keeps the pages in the order typed, repeats included', () => {
  assert.deepEqual(planPages('extract', '3-1', 9), { pages: 3 });
  assert.deepEqual(planPages('extract', '2, 2, 2', 9), { pages: 3 });
  assert.deepEqual(planPages('extract', '1-9, 9-1', 9), { pages: 18 });
});

test('deleting or extracting needs pages, and refuses pages that are not there', () => {
  assert.deepEqual(planPages('delete', ' ', 9), { error: 'Type the pages to delete.' });
  assert.deepEqual(planPages('extract', '', 9), { error: 'Type the pages to extract.' });
  assert.deepEqual(planPages('extract', '0', 9), { error: 'Pages are counted from 1.' });
  assert.deepEqual(planPages('delete', '2-x', 9), {
    error: 'Type pages as numbers and ranges separated by commas, such as 1-3, 5.',
  });
  assert.deepEqual(planPages('delete', '1', 1), { error: 'A PDF needs at least one page, so not every page can be deleted.' });
  assert.deepEqual(planPages('extract', '2', 1), { error: 'There is no page 2: this PDF has 1 page.' });
});

test('pages are read with white space as Rust reads it', () => {
  // U+0085 is white space to Rust's trim but not to JavaScript's.
  assert.deepEqual(planPages('delete', '1-3', 3), {
    error: 'A PDF needs at least one page, so not every page can be deleted.',
  });
  assert.deepEqual(planPages('delete', '1, 2', 3), { pages: 1 });
  assert.deepEqual(planPages('extract', '', 3), { error: 'Type the pages to extract.' });
});

test('checks come in the order Rust makes them', () => {
  const long = ' '.repeat(1001);
  assert.deepEqual(planPages('delete', long, 9), { error: 'This page list is too long.' });
  assert.deepEqual(planPages('rotate', long, 9), { error: 'This page list is too long.' });
  // A list of 1,000 bytes is not too long, though 1,000 characters of two bytes are.
  assert.deepEqual(planPages('extract', ','.repeat(999) + '1', 9), {
    error: 'Type pages as numbers and ranges separated by commas, such as 1-3, 5.',
  });
  assert.deepEqual(planPages('rotate', 'é'.repeat(501), 9), { error: 'This page list is too long.' });
  assert.deepEqual(planPages('delete', '', 0), { error: 'Type the pages to delete.' });
  assert.deepEqual(planPages('rotate', '', 0), { error: 'This PDF has no pages.' });
  assert.deepEqual(planPages('extract', '2', 0), { error: 'This PDF has no pages.' });
});

test('the new PDF is named as Rust names it', () => {
  assert.equal(outputName('report.pdf', 'rotate'), 'report rotated.pdf');
  assert.equal(outputName('scan.final.PDF', 'delete'), 'scan.final pages deleted.pdf');
  assert.equal(outputName('notes', 'extract'), 'notes pages extracted.pdf');
  // Dots and spaces that would end the stem go, as Rust drops them.
  assert.equal(outputName('report..pdf', 'rotate'), 'report rotated.pdf');
  assert.equal(outputName('draft . .pdf', 'delete'), 'draft pages deleted.pdf');
  // A long stem is shortened so the name stays within 247 UTF-16 units, the label kept whole.
  const long = outputName(`${'a'.repeat(300)}.pdf`, 'rotate');
  assert.equal(long, `${'a'.repeat(247 - ' rotated.pdf'.length)} rotated.pdf`);
  assert.equal(long.length, 247);
  // A character outside the BMP counts as two units and is never split.
  assert.equal(outputName(`${'a'.repeat(234)}\u{1F600}b.pdf`, 'rotate'), `${'a'.repeat(234)} rotated.pdf`);
  // The stem is cut first, then any dot or space now ending it goes.
  assert.equal(outputName(`${'a'.repeat(233)}. b.pdf`, 'rotate'), `${'a'.repeat(233)} rotated.pdf`);
});

test('a change reads as it runs, then says how it ended', () => {
  let state: PagesState = { stage: 'running', step: 'reading' };
  assert.equal(pagesText(state, t), 'Reading the PDF…');
  state = pagesAdvance(state, { kind: 'cutting' });
  assert.equal(pagesText(state, t), 'Writing the new PDF…');
  // Updates only other jobs send change nothing.
  assert.deepEqual(pagesAdvance(state, { kind: 'merging' }), state);
  state = pagesAdvance(state, { kind: 'validating' });
  assert.equal(pagesText(state, t), 'Checking the new PDF…');
  state = pagesAdvance(state, { kind: 'finished', name: 'report rotated.pdf' });
  assert.deepEqual(state, {
    stage: 'ended',
    ok: true,
    saved: 'report rotated.pdf',
    message: { key: 'pages.saved', params: { name: 'report rotated.pdf' } },
  });
  assert.equal(pagesText(state, t), 'Saved report rotated.pdf next to the original.');
  // Nothing after the ending changes it.
  assert.deepEqual(pagesAdvance(state, { kind: 'cancelled', cleaned: true }), state);
  assert.equal(pagesText({ stage: 'idle' }, t), '');
});

test('a cancelled or failed change says whether a temporary file was left', () => {
  const running: PagesState = { stage: 'running', step: 'writing' };
  assert.equal(pagesText(pagesAdvance(running, { kind: 'cancelled', cleaned: true }), t), 'Cancelled. No new PDF was kept.');
  assert.equal(
    pagesText(pagesAdvance(running, { kind: 'cancelled', cleaned: false }), t),
    'Cancelled, but a temporary file could not be removed.',
  );
  const failed = pagesAdvance(running, { kind: 'failed', message: 'This PDF needs a password.', cleaned: true });
  assert.deepEqual(failed, { stage: 'ended', ok: false, saved: null, message: 'This PDF needs a password.' });
  assert.equal(
    pagesText(pagesAdvance(running, { kind: 'failed', message: 'qpdf stopped.', cleaned: false }), t),
    'qpdf stopped. A temporary file could not be removed.',
  );
});
