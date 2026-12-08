/** Passwords page model (#127): the password typed, checked as Rust's `Password::new`
 * checks it, and the new PDF's name. A running job reads as a change to pages does, so the
 * page uses the Pages model's states. Rust checks the password again before it uses it. */
import { labelledName } from '../pages/model';
import type { Message, Translate } from '../i18n/i18n';

export type PasswordAction = 'protect' | 'unlock';

/** What a person with the password may do with a protected PDF, as Rust's `Permissions`. */
export interface Permissions {
  print: boolean;
  copy: boolean;
  edit: boolean;
}

/** The longest password in UTF-8 bytes, as Rust's `MAX_PASSWORD_LEN`. */
export const MAX_PASSWORD_BYTES = 127;

/** The changes the page offers, in the language of `t`. */
export function actions(t: Translate): { value: PasswordAction; label: string; button: string; hint: string }[] {
  return [
    { value: 'protect', label: t('passwords.protect'), button: t('passwords.protectButton'), hint: t('passwords.protectHint') },
    { value: 'unlock', label: t('passwords.unlock'), button: t('passwords.unlockButton'), hint: t('passwords.unlockHint') },
  ];
}

/** The permissions the page offers, in the language of `t`. */
export function allowed(t: Translate): { value: keyof Permissions; label: string }[] {
  return [
    { value: 'print', label: t('passwords.print') },
    { value: 'copy', label: t('passwords.copy') },
    { value: 'edit', label: t('passwords.edit') },
  ];
}

/** Rust's `char::is_control`: a code point of Unicode's Cc category. */
function isControl(char: string): boolean {
  const code = char.codePointAt(0)!;
  return code < 0x20 || (code >= 0x7f && code < 0xa0);
}

/** Why `text` cannot be a password, in Rust's order, or `null`. */
export function passwordProblem(text: string): Message | null {
  if (text === '') return { key: 'passwords.typePassword' };
  if ([...text].some(isControl)) return { key: 'passwords.control' };
  if (new TextEncoder().encode(text).length > MAX_PASSWORD_BYTES) return { key: 'passwords.tooLong' };
  return null;
}

/** Why a new password and its confirmation cannot be used yet, or `null`. */
export function confirmProblem(password: string, confirmation: string): Message | null {
  if (confirmation === '') return { key: 'passwords.confirmFirst' };
  return confirmation === password ? null : { key: 'passwords.mismatch' };
}

/** The new PDF's name as Rust gives it, unless a file of that name is already there. */
export function outputName(name: string, action: PasswordAction): string {
  return labelledName(name, action === 'protect' ? 'protected' : 'unlocked');
}
