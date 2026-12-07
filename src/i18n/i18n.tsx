/**
 * Interface text by key (#137). Each language is a catalogue shaped like {@link en}; `t` looks a
 * key up in the chosen language and falls back to English for a message it lacks, so a gap shows
 * English instead of a key. TypeScript refuses a catalogue that lacks a message, so a gap fails
 * the build first.
 */
import { createContext, useContext, useMemo, type ReactNode } from 'react';
import { ar } from './ar';
import { en } from './en';

/** A message's forms by `Intl.PluralRules` category. */
export type Plural = Partial<Record<Exclude<Intl.LDMLPluralRule, 'other'>, string>> & { other: string };

type Shape<T> = { [K in keyof T]: T[K] extends string ? string : T[K] extends { other: string } ? Plural : Shape<T[K]> };

/** A complete translation: every message of {@link en}, in the same shape. */
export type Catalogue = Shape<typeof en>;

type DeepPartial<T> = { [K in keyof T]?: T[K] extends string | Plural ? T[K] : DeepPartial<T[K]> };

/** Keys whose message is plain text, such as `history.title`. */
export type TextKey = KeysOf<typeof en, string>;
/** Keys whose message has plural forms; `t` needs their `count`. */
export type PluralKey = KeysOf<typeof en, { other: string }>;

type KeysOf<T, Leaf, Prefix extends string = ''> = {
  [K in keyof T & string]: T[K] extends Leaf
    ? `${Prefix}${K}`
    : T[K] extends string | { other: string }
      ? never
      : KeysOf<T[K], Leaf, `${Prefix}${K}.`>;
}[keyof T & string];

/**
 * What fills a message's `{name}` placeholders. Numbers are written the language's way, and text
 * with letters written the other way, such as a Latin file name in Arabic, is isolated.
 */
export type Params = Record<string, string | number>;

export interface Translate {
  (key: TextKey, params?: Params): string;
  (key: PluralKey, params: Params & { count: number }): string;
}

/**
 * A message kept as its key and parameters, so it is written in the language chosen when it is
 * shown rather than when it was made. A parameter may itself be a message.
 */
export interface Message {
  key: TextKey | PluralKey;
  params?: Record<string, string | number | Message>;
}

/** `text` as it is, such as a message from Rust, or `message` in the language of `t`. */
export function say(text: string | Message, t: Translate): string {
  if (typeof text === 'string') return text;
  const params: Params = {};
  for (const [name, value] of Object.entries(text.params ?? {})) {
    params[name] = typeof value === 'object' ? say(value, t) : value;
  }
  return (t as (key: string, params?: Params) => string)(text.key, params);
}

export interface I18n {
  /** A BCP 47 language tag, such as `en` or `ar`. */
  locale: string;
  t: Translate;
}

/** The languages Convertit has catalogues for, the first being the default. */
const CATALOGUES = { en, ar } as const satisfies Record<string, Catalogue>;
export type Locale = keyof typeof CATALOGUES;
export const LOCALES = Object.keys(CATALOGUES) as Locale[];

/** The languages written right to left. */
const RIGHT_TO_LEFT: ReadonlySet<Locale> = new Set(['ar']);

/** Which way `locale` is written, for the page's `dir`. */
export function textDirection(locale: Locale): 'ltr' | 'rtl' {
  return RIGHT_TO_LEFT.has(locale) ? 'rtl' : 'ltr';
}

/** Letters written right to left: Hebrew, Arabic, Syriac, Thaana, N'Ko and their presentation forms. */
const RTL_LETTER = /[\u0590-\u08FF\uFB1D-\uFDFF\uFE70-\uFEFF]/;
/** Any other letter, written left to right. */
const LTR_LETTER = /(?![\u0590-\u08FF\uFB1D-\uFDFF\uFE70-\uFEFF])\p{L}/u;

/** `text` without the parts between isolate marks, innermost first. */
function outsideIsolates(text: string): string {
  let rest = text;
  for (let last = ''; last !== rest; ) {
    last = rest;
    rest = rest.replace(/⁨[^⁨⁩]*⁩/g, '');
  }
  return rest;
}

/**
 * `text` between First Strong Isolate and Pop Directional Isolate, so it keeps its own direction
 * inside a sentence: "report (1).pdf" in Arabic, or an Arabic name in English, keeps its order and
 * does not reorder the words around it. The marks are invisible.
 */
export function isolate(text: string): string {
  return `\u2068${text}\u2069`;
}

/** `locale`'s name in its own language, such as العربية, so a reader finds their own. */
export function languageName(locale: Locale): string {
  return CATALOGUES[locale].shell.languageName;
}

/** The first of `wanted`, such as `navigator.languages`, that Convertit has, else English. */
export function pickLocale(wanted: readonly string[]): Locale {
  for (const tag of wanted) {
    const language = tag.toLowerCase().split('-')[0];
    const found = LOCALES.find((locale) => locale === language);
    if (found) return found;
  }
  return 'en';
}

function lookup(tree: unknown, key: string): string | Plural | undefined {
  let node = tree;
  for (const part of key.split('.')) {
    if (typeof node !== 'object' || node === null || !Object.hasOwn(node, part)) return undefined;
    node = (node as Record<string, unknown>)[part];
  }
  if (typeof node === 'string') return node;
  if (typeof node === 'object' && node !== null && typeof (node as Plural).other === 'string') return node as Plural;
  return undefined;
}

/**
 * `t` for `locale` with `messages`, falling back to English message by message. `messages` may
 * be partial here, for tests; the catalogues Convertit ships are complete.
 */
export function createI18n(locale: string, messages: DeepPartial<Catalogue> | Catalogue): I18n {
  const plurals = new Intl.PluralRules(locale);
  const numbers = new Intl.NumberFormat(locale);
  const rightToLeft = (RIGHT_TO_LEFT as ReadonlySet<string>).has(locale.toLowerCase().split('-')[0]);
  const t = ((key: string, params: Params = {}) => {
    const message = lookup(messages, key) ?? lookup(en, key);
    if (message === undefined) throw new Error(`No message for ${key}`);
    let text: string;
    if (typeof message === 'string') {
      text = message;
    } else {
      const count = params.count;
      if (typeof count !== 'number') throw new Error(`${key} needs a count`);
      text = message[plurals.select(count)] ?? message.other;
    }
    return text.replace(/\{(\w+)\}/g, (whole, name: string) => {
      if (!Object.hasOwn(params, name)) return whole;
      const value = params[name];
      if (typeof value === 'number') return numbers.format(value);
      // Text with letters written the other way, such as a Latin file name in Arabic. Parts
      // already isolated, such as names inside a message given as a value, are not counted, so
      // a list of them is not isolated again and keeps the page's order.
      return (rightToLeft ? LTR_LETTER : RTL_LETTER).test(outsideIsolates(value)) ? isolate(value) : value;
    });
  }) as Translate;
  return { locale, t };
}

const I18nContext = createContext<I18n>(createI18n('en', en));

/** Gives the components inside it the interface text of `locale`. */
export function I18nProvider({ locale, children }: { locale: Locale; children: ReactNode }) {
  const value = useMemo(() => createI18n(locale, CATALOGUES[locale]), [locale]);
  return <I18nContext value={value}>{children}</I18nContext>;
}

/** The interface text of the language chosen above, English outside any provider. */
export function useI18n(): I18n {
  return useContext(I18nContext);
}
