import { assert, test } from 'vitest';
import { confirmProblem, MAX_PASSWORD_BYTES, outputName, passwordProblem } from './model';

const char = (code: number) => String.fromCodePoint(code);
/** An Arabic letter, two bytes in UTF-8. */
const KAF = char(0x643);

test('a password is checked as Rust checks it, in the same order', () => {
  assert.deepEqual(passwordProblem(''), { key: 'passwords.typePassword' });
  for (const control of [0x0, 0x9, 0xa, 0xd, 0x1f, 0x7f, 0x85, 0x9f]) {
    assert.deepEqual(passwordProblem(`pass${char(control)}word`), { key: 'passwords.control' }, String(control));
  }
  // A control character is named before the length.
  assert.deepEqual(passwordProblem(`${'a'.repeat(200)}${char(0x9)}`), { key: 'passwords.control' });

  // Spaces anywhere, letters of any script, and separators that are not control characters.
  for (const fine of [' ', '  two  spaces  ', `${KAF} ${KAF}`, char(0xa0), char(0x2028), char(0x1f512)]) {
    assert.isNull(passwordProblem(fine), JSON.stringify(fine));
  }
});

test('a password is counted in UTF-8 bytes, up to 127', () => {
  assert.equal(MAX_PASSWORD_BYTES, 127);
  assert.isNull(passwordProblem('a'.repeat(127)));
  assert.deepEqual(passwordProblem('a'.repeat(128)), { key: 'passwords.tooLong' });
  assert.isNull(passwordProblem(KAF.repeat(63)));
  assert.deepEqual(passwordProblem(KAF.repeat(64)), { key: 'passwords.tooLong' });
  // Four bytes each: 31 fit with three letters to spare, a 32nd does not.
  assert.isNull(passwordProblem(`${char(0x1f512).repeat(31)}abc`));
  assert.deepEqual(passwordProblem(char(0x1f512).repeat(32)), { key: 'passwords.tooLong' });
});

test('a new password must be typed twice the same', () => {
  assert.deepEqual(confirmProblem('secret', ''), { key: 'passwords.confirmFirst' });
  assert.deepEqual(confirmProblem('secret', 'Secret'), { key: 'passwords.mismatch' });
  assert.deepEqual(confirmProblem('secret', 'secret '), { key: 'passwords.mismatch' });
  assert.isNull(confirmProblem('secret', 'secret'));
});

test('the new PDF is named as Rust names it', () => {
  assert.equal(outputName('report.pdf', 'protect'), 'report protected.pdf');
  assert.equal(outputName('scan.final.PDF', 'unlock'), 'scan.final unlocked.pdf');
  const long = outputName(`${'x'.repeat(300)}.pdf`, 'protect');
  assert.equal(long.length, 255 - 8);
  assert.isTrue(long.endsWith('x protected.pdf'));
});
