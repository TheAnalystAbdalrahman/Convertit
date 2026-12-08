// @vitest-environment jsdom
import { act, createElement } from 'react';
import { createRoot } from 'react-dom/client';
import { assert, test } from 'vitest';
import { ar } from './ar';
import { en } from './en';
import {
  createI18n,
  I18nProvider,
  isolate,
  languageName,
  LOCALES,
  pickLocale,
  say,
  textDirection,
  useI18n,
  type I18n,
  type Plural,
} from './i18n';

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
  assert.strictEqual(pickLocale(['fr-FR', 'ar-EG']), 'ar');
  assert.strictEqual(pickLocale([]), 'en');
  assert.strictEqual(pickLocale(['zz']), 'en');
  assert.deepEqual(LOCALES, ['en', 'ar']);
});

test('Arabic is written right to left, and each language is named in itself', () => {
  assert.strictEqual(textDirection('en'), 'ltr');
  assert.strictEqual(textDirection('ar'), 'rtl');
  assert.deepEqual(LOCALES.map(languageName), ['English', 'العربية']);
});

test('the Arabic catalogue counts files in each of its six forms', () => {
  const { t } = createI18n('ar', ar);
  const chosen = (count: number) => t('shell.chosen', { count });
  const digits = new Intl.NumberFormat('ar');
  assert.strictEqual(chosen(0), `اختير ${digits.format(0)} ملف.`);
  assert.strictEqual(chosen(1), 'اختير ملف واحد.');
  assert.strictEqual(chosen(2), 'اختير ملفان.');
  assert.strictEqual(chosen(3), `اختير ${digits.format(3)} ملفات.`);
  assert.strictEqual(chosen(11), `اختير ${digits.format(11)} ملفًا.`);
  assert.strictEqual(chosen(100), `اختير ${digits.format(100)} ملف.`);
  // After a preposition the dual takes its other form.
  assert.strictEqual(t('shell.reading', { count: 2 }), 'جارٍ قراءة ملفين…');
});

test('Arabic counted lines keep their number, take the right case, and say آخر once', () => {
  const { t } = createI18n('ar', ar);
  const digits = new Intl.NumberFormat('ar');
  // The dual after a preposition or a verbal noun takes its other form.
  assert.strictEqual(t('merge.total', { count: 2 }), 'سيحتوي ملف PDF المدمج على صفحتين.');
  assert.strictEqual(t('pages.makes', { count: 2, name: 'a.pdf' }), `يُنشئ ${isolate('a.pdf')} من صفحتين.`);
  assert.strictEqual(t('rename.renamed', { count: 2 }), 'أُعيدت تسمية ملفين. يمكنك التراجع عن ذلك.');
  assert.include(t('rename.unlisted', { count: 2 }), 'فحص مجلدين');
  assert.strictEqual(t('inspect.read', { count: 2 }), 'تمت قراءة ملفين.');
  assert.include(t('pages.hint', { count: 2 }), 'على صفحتين.');
  assert.include(t('split.rangesHint', { count: 2 }), 'على صفحتين.');
  // Counted on its own, the dual and its adjective are both nominative.
  assert.strictEqual(t('rename.invalidCount', { count: 2 }), 'اسمان غير صالحان');
  // "Merged with other files": آخر once, agreeing with its noun.
  assert.strictEqual(t('history.mergeWith', { count: 1 }), 'دمج مع ملف آخر');
  assert.strictEqual(t('history.mergeWith', { count: 2 }), 'دمج مع ملفين آخرين');
  assert.strictEqual(t('history.mergeWith', { count: 3 }), `دمج مع ${digits.format(3)} ملفات أخرى`);
  assert.strictEqual(t('history.mergeWith', { count: 11 }), `دمج مع ${digits.format(11)} ملفًا آخر`);
  // The batch size is the files examined, not the files read.
  assert.strictEqual(
    t('inspect.someUnreadable', { count: 5, failed: 2 }),
    `فُحصت الملفات (${digits.format(5)}). تعذّرت قراءة ${digits.format(2)} منها؛ والبقية جاهزة.`,
  );
  assert.strictEqual(t('duplicates.leftInPlace', { count: 2 }), 'بقيت نسختان في مكانهما.');
  assert.strictEqual(t('job.notAac', { codec: t('job.unknownCodec') }).split('،')[0], 'هذا المسار بصيغة غير معروفة وليس AAC');
});

test('every Arabic message keeps the placeholders of its English one', () => {
  const placeholders = (text: string) => [...text.matchAll(/\{(\w+)\}/g)].map((match) => match[1]).sort();
  const walk = (english: unknown, arabic: unknown, path: string) => {
    if (typeof english === 'string') {
      assert.isString(arabic, path);
      assert.deepEqual(placeholders(arabic as string), placeholders(english), path);
      return;
    }
    const forms = english as Record<string, unknown>;
    if (typeof forms.other === 'string') {
      // Every form needs the same values, but a form may say its number in words, as in ملف واحد.
      const wanted = placeholders(forms.other as string).filter((name) => name !== 'count');
      for (const [form, text] of Object.entries(arabic as Record<string, string>)) {
        assert.deepEqual(
          placeholders(text).filter((name) => name !== 'count'),
          wanted,
          `${path}.${form}`,
        );
      }
      return;
    }
    for (const [key, value] of Object.entries(forms)) walk(value, (arabic as Record<string, unknown>)[key], `${path}.${key}`);
  };
  walk(en, ar, 'ar');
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

test('a name written the other way keeps its own direction inside a sentence', () => {
  const english = createI18n('en', en).t;
  const arabic = createI18n('ar', ar).t;
  // A Latin name in Arabic, and an Arabic name in English, are isolated; the marks are invisible.
  assert.strictEqual(arabic('job.saved', { name: 'report (1).pdf' }), `حُفظ ${isolate('report (1).pdf')} بجوار الأصل.`);
  assert.strictEqual(english('job.saved', { name: 'تقرير (1).pdf' }), `Saved ${isolate('تقرير (1).pdf')} next to the original.`);
  assert.strictEqual(isolate('a'), '\u2068a\u2069');
  // Text already written the page's way, and numbers, are left as they are.
  assert.strictEqual(english('job.saved', { name: 'report (1).pdf' }), 'Saved report (1).pdf next to the original.');
  assert.strictEqual(arabic('job.saved', { name: 'تقرير' }), 'حُفظ تقرير بجوار الأصل.');
  assert.strictEqual(arabic('convert.atOnceCount', { count: 3 }), new Intl.NumberFormat('ar').format(3));
  // Isolate marks in a name, which Windows allows, are paired first: a stray closing mark is
  // dropped and an open one is closed, so the name stays inside its own isolate.
  assert.strictEqual(arabic('job.saved', { name: 'report\u2069 (1).pdf' }), `حُفظ \u2068report (1).pdf\u2069 بجوار الأصل.`);
  assert.strictEqual(arabic('job.saved', { name: 'report\u2068 (1).pdf' }), `حُفظ \u2068report\u2068 (1).pdf\u2069\u2069 بجوار الأصل.`);
  assert.strictEqual(isolate('a\u2069b\u2067c'), '\u2068ab\u2067c\u2069\u2069');
  // A name written the page's way is not wrapped, but an isolate it leaves open is still closed.
  assert.strictEqual(arabic('job.saved', { name: 'تقرير\u2066' }), 'حُفظ تقرير\u2066\u2069 بجوار الأصل.');
  assert.strictEqual(english('job.saved', { name: 'report\u2067' }), 'Saved report\u2067\u2069 next to the original.');
  // An override or embedding mark is isolated even in text written the page's way.
  assert.strictEqual(english('job.saved', { name: 'abc\u202Edef' }), `Saved \u2068abc\u202Edef\u2069 next to the original.`);
  // Arabic digits and punctuation are not letters written right to left.
  assert.strictEqual(english('job.saved', { name: '١٢، ٣' }), 'Saved ١٢، ٣ next to the original.');
  // A message given as a value is in the page's language: its own isolated names do not make
  // the whole value isolated again, which would turn a list of them the other way.
  const names = { key: 'duplicates.namesJoin', params: { first: 'Photos', next: 'Backup' } } as const;
  assert.strictEqual(
    say({ key: 'duplicates.chosen', params: { count: 2, names } }, arabic),
    `اختير مجلدان: ${isolate('Photos')}، ${isolate('Backup')}.`,
  );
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
