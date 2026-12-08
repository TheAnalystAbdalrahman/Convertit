import { assert, test } from 'vitest';
import { describeFinding, findingOf, type Found, metadataBlocker, takenText } from './model';
import { say } from '../i18n/i18n';
import { t } from '../testing/english';

const NONE: Found = { location: false, camera: null, taken: null, personal: false };

test('a finding shows the location, camera and date, or what else is there', () => {
  const phone: Found = { location: true, camera: 'Canon EOS R5', taken: '2024:05:01 12:30:00', personal: true };
  assert.strictEqual(describeFinding({ found: phone }, t), 'Location · Canon EOS R5 · Taken 2024-05-01 12:30');
  assert.strictEqual(describeFinding({ found: { ...NONE, location: true, personal: true } }, t), 'Location');
  assert.strictEqual(describeFinding({ found: { ...NONE, personal: true } }, t), 'Other personal data');
  assert.strictEqual(describeFinding({ found: NONE }, t), 'Nothing personal');
  assert.strictEqual(describeFinding({ error: 'Damaged.' }, t), 'Damaged.');
});

test('dates read as people write them, and odd ones as they are', () => {
  assert.strictEqual(takenText('2024:05:01 12:30:00'), '2024-05-01 12:30');
  assert.strictEqual(takenText('2024:05:01'), '2024:05:01');
  assert.strictEqual(takenText('    :  :     :  :  '), '    :  :     :  :  ');
});

test('updates become findings', () => {
  assert.deepStrictEqual(findingOf({ found: NONE, error: null }), { found: NONE });
  assert.deepStrictEqual(findingOf({ found: null, error: 'Damaged.' }), { error: 'Damaged.' });
});

/** The blocker as the page shows it, in English. */
const blocker = (...args: Parameters<typeof metadataBlocker>) => {
  const reason = metadataBlocker(...args);
  return reason === null ? null : say(reason, t);
};

test('each mode says when a file has nothing for it to remove', () => {
  const located = { found: { ...NONE, location: true, personal: true } };
  const camera = { found: { ...NONE, camera: 'Canon EOS R5', personal: true } };
  assert.strictEqual(blocker(located, 'location'), null);
  assert.strictEqual(blocker(located, 'all'), null);
  assert.strictEqual(blocker(camera, 'location'), 'Nothing to remove: it holds no location.');
  assert.strictEqual(blocker(camera, 'all'), null);
  assert.strictEqual(blocker({ found: NONE }, 'all'), 'Nothing to remove: it holds no personal data.');
  assert.strictEqual(blocker(undefined, 'all'), 'Wait until this file has been read.');
  assert.strictEqual(blocker({ error: 'Damaged.' }, 'location'), 'Damaged.');
});
