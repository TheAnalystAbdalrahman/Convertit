// @vitest-environment jsdom
import { act, createElement } from 'react';
import { createRoot } from 'react-dom/client';
import { assert, test } from 'vitest';
import { en } from './en';
import { createI18n, I18nProvider, LOCALES, pickLocale, say, useI18n, type I18n, type Plural } from './i18n';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

test('English messages fill in their placeholders, numbers the language’s way', () => {
  const { t } = createI18n('en', en);
  assert.strictEqual(t('history.retryNamed', { name: 'song.mp3' }), 'Retry song.mp3');
  assert.strictEqual(t('history.mergeWith', { count: 1 }), 'Merge with 1 more file');
  assert.strictEqual(t('history.mergeWith', { count: 1200 }), 'Merge with 1,200 more files');
  // A placeholder with nothing to fill it stays visible rather than vanishing.
  assert.strictEqual(t('history.retryNamed'), 'Retry {name}');
  // Text put into a message is not read for placeholders again.
  assert.strictEqual(t('history.retryNamed', { name: '{name}' }), 'Retry {name}');
});

test('a message a translation lacks falls back to English', () => {
  const { t } = createI18n('ar', { history: { retry: 'إعادة المحاولة' } });
  assert.strictEqual(t('history.retry'), 'إعادة المحاولة');
  assert.strictEqual(t('history.cancel'), 'Cancel');
  assert.strictEqual(t('history.state.failed'), 'Failed');
});

test('Arabic plural forms are chosen for 0, 1, 2, 3–10, 11–99 and 100+', () => {
  const forms: Plural = {
    zero: 'zero {count}',
    one: 'one {count}',
    two: 'two {count}',
    few: 'few {count}',
    many: 'many {count}',
    other: 'other {count}',
  };
  const { t } = createI18n('ar', { history: { mergeWith: forms } });
  const form = (count: number) => t('history.mergeWith', { count }).split(' ')[0];
  assert.deepEqual([0, 1, 2].map(form), ['zero', 'one', 'two']);
  assert.deepEqual([3, 7, 10].map(form), ['few', 'few', 'few']);
  assert.deepEqual([11, 50, 99].map(form), ['many', 'many', 'many']);
  assert.deepEqual([100, 101, 102, 1000].map(form), ['other', 'other', 'other', 'other']);
  // The count is written as the language writes numbers.
  assert.strictEqual(t('history.mergeWith', { count: 1000 }), `other ${new Intl.NumberFormat('ar').format(1000)}`);
  // A form a translation leaves out falls back to its `other`.
  const { t: short } = createI18n('ar', { history: { mergeWith: { other: 'other' } } });
  assert.strictEqual(short('history.mergeWith', { count: 1 }), 'other');
});

test('a key that names a group, or no message, is refused', () => {
  const { t } = createI18n('en', en);
  const loose = t as unknown as (key: string, params?: object) => string;
  assert.throws(() => loose('history.state'), /No message for history.state/);
  assert.throws(() => loose('history.nothing'), /No message/);
  assert.throws(() => loose('history.mergeWith'), /needs a count/);
});

test('the language comes from the first wanted one Convertit has, else English', () => {
  assert.strictEqual(pickLocale(['en-GB', 'ar']), 'en');
  assert.strictEqual(pickLocale(['xx', 'EN-us']), 'en');
  assert.strictEqual(pickLocale([]), 'en');
  assert.strictEqual(pickLocale(['zz']), 'en');
  assert.deepEqual(LOCALES, ['en']);
});

test('every English message is text or plural forms with `other`', () => {
  const check = (node: unknown, path: string) => {
    if (typeof node === 'string') return;
    assert.isObject(node, path);
    const entries = Object.entries(node as object);
    if (entries.some(([key]) => key === 'other')) {
      for (const [key, value] of entries) {
        assert.include(['zero', 'one', 'two', 'few', 'many', 'other'], key, path);
        assert.isString(value, `${path}.${key}`);
      }
      return;
    }
    for (const [key, value] of entries) check(value, path ? `${path}.${key}` : key);
  };
  check(en, '');
});

test('components get the provider’s language, and English outside any provider', () => {
  const seen: I18n[] = [];
  const Title = () => {
    const i18n = useI18n();
    seen.push(i18n);
    return createElement('p', { lang: i18n.locale }, i18n.t('history.title'));
  };
  const container = document.createElement('div');
  const root = createRoot(container);
  const page = createElement('div', null, createElement(Title), createElement(I18nProvider, { locale: 'en', children: createElement(Title) }));
  act(() => root.render(page));
  assert.deepEqual(
    [...container.querySelectorAll('p')].map((p) => [p.lang, p.textContent]),
    [
      ['en', 'Recent conversions'],
      ['en', 'Recent conversions'],
    ],
  );
  // Inside, the provider's own value, not the default; English is all there is so far.
  assert.strictEqual(seen.length, 2);
  assert.notStrictEqual(seen[0], seen[1]);
  act(() => root.unmount());
});

test('a kept message is written when it is shown, its own messages included', () => {
  const message = { key: 'job.notAac', params: { codec: { key: 'job.unknownCodec' } } } as const;
  const { t } = createI18n('en', en);
  assert.strictEqual(say(message, t), 'This track is an unknown format, not AAC, so it cannot be copied. Choose MP3 instead.');
  const { t: arabic } = createI18n('ar', { job: { notAac: 'المسار {codec} وليس AAC.', unknownCodec: 'بصيغة مجهولة' } });
  assert.strictEqual(say(message, arabic), 'المسار بصيغة مجهولة وليس AAC.');
  // Text that came as text, such as Rust's own words, stays as it is.
  assert.strictEqual(say('Disk full.', arabic), 'Disk full.');
});
