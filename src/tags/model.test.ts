import { assert, test } from 'vitest';
import { say } from '../i18n/i18n';
import { t } from '../testing/english';
import { changes, coverLine, editOf, fieldProblem, saveSummary, sentences, shared, tagLine, type Tags } from './model';

/** What `message` reads as in English, or `null`. */
const english = (message: Parameters<typeof say>[0] | null) => (message === null ? null : say(message, t));

const song = (fields: Partial<Tags>): Tags => ({
  format: 'mp3',
  title: null,
  artist: null,
  album: null,
  albumArtist: null,
  track: null,
  trackTotal: null,
  year: null,
  genre: null,
  cover: null,
  images: 0,
  ...fields,
});

test('a field shows the value the files share, nothing, or that they differ', () => {
  const a = song({ album: 'Live', artist: 'Ana', year: 1999 });
  const b = song({ album: 'Live', artist: 'Bo', year: 1999 });
  assert.strictEqual(shared([a, b], 'album'), 'Live');
  assert.strictEqual(shared([a, b], 'year'), '1999');
  assert.deepEqual(shared([a, b], 'artist'), { mixed: true });
  assert.strictEqual(shared([a, b], 'genre'), null);
  // One file with an album and one without differ too.
  assert.deepEqual(shared([a, song({})], 'album'), { mixed: true });
  assert.strictEqual(shared([], 'title'), null);
});

test('the form says what Rust would refuse before anything is saved', () => {
  assert.strictEqual(english(fieldProblem('title', '')), null);
  assert.strictEqual(english(fieldProblem('title', 'أغنية')), null);
  assert.strictEqual(english(fieldProblem('title', 'Two\nlines')), 'A tag cannot hold line breaks or other control characters.');
  assert.strictEqual(english(fieldProblem('title', 'x'.repeat(1000))), null);
  assert.strictEqual(english(fieldProblem('title', 'x'.repeat(1001))), 'A tag can hold up to 1,000 characters.');
  // Counted by character, as Rust counts, so 1,000 emoji fit.
  assert.strictEqual(english(fieldProblem('album', '🎵'.repeat(1000))), null);
  for (const text of ['0', '10000', '1.5', '-2', 'two', '1e3']) {
    assert.strictEqual(english(fieldProblem('track', text)), 'Type a track number from 1 to 9999.', text);
    assert.strictEqual(english(fieldProblem('year', text)), 'Type a year from 1 to 9999.', text);
  }
  assert.strictEqual(english(fieldProblem('track', ' 7 ')), null);
  assert.strictEqual(english(fieldProblem('year', '9999')), null);
});

test('only changed fields are in the edit; an emptied one is cleared', () => {
  const edit = editOf({ title: '  New  ', album: '', track: '07', year: ' ' }, { change: 'keep' });
  assert.deepEqual(edit, {
    title: { change: 'set', value: 'New' },
    album: { change: 'clear' },
    track: { change: 'set', value: 7 },
    year: { change: 'clear' },
  });
  assert.isTrue(changes(edit));
  assert.deepEqual(editOf({}, { change: 'keep' }), {});
  assert.isFalse(changes(editOf({}, { change: 'keep' })));
  assert.deepEqual(editOf({}, { change: 'set', value: 3 }), { cover: { change: 'set', value: 3 } });
  assert.deepEqual(editOf({}, { change: 'clear' }), { cover: { change: 'clear' } });
});

test('a file reads as its title, artist and album, and its cover as its type and size', () => {
  assert.strictEqual(english(tagLine(song({ title: 'Song', album: 'Live' }))), 'Song · Live');
  assert.strictEqual(english(tagLine(song({}))), 'No title, artist or album');
  assert.strictEqual(english(coverLine(null)), null);
  assert.strictEqual(english(coverLine({ mime: 'image/jpeg', bytes: 9, width: 600, height: 400 })), 'JPEG cover, 600 × 400');
  assert.strictEqual(english(coverLine({ mime: 'image/png', bytes: 9, width: null, height: null })), 'PNG cover');
  assert.strictEqual(english(coverLine({ mime: null, bytes: 9, width: 1, height: 1 })), 'Image cover, 1 × 1');
  // Sizes are not grouped, as Rust does not group them.
  assert.strictEqual(english(coverLine({ mime: 'image/jpeg', bytes: 9, width: 1200, height: 1600 })), 'JPEG cover, 1200 × 1600');
});

test('the summary after a save says what was saved, what was not, and a stop', () => {
  assert.strictEqual(english(saveSummary(1, 0, false)), 'Saved 1 tagged copy next to the originals.');
  assert.strictEqual(english(saveSummary(3, 1, false)), 'Saved 3 tagged copies next to the originals. 1 could not be saved; each says why.');
  assert.strictEqual(english(saveSummary(0, 2, false)), 'No copies were saved. 2 could not be saved; each says why.');
  assert.strictEqual(english(saveSummary(2, 0, true)), 'Saved 2 tagged copies next to the originals. Stopped before the rest.');
  assert.strictEqual(
    english(saveSummary(0, 1, false, true)),
    'No copies were saved. 1 could not be saved; each says why. A temporary file could not be removed; Convertit removes it when it next starts.',
  );
});

test('sentences are joined in order, and one sentence stays as it is', () => {
  assert.strictEqual(sentences('One.'), 'One.');
  assert.strictEqual(say(sentences('One.', { key: 'tags.stopped' }, 'Three.'), t), 'One. Stopped before the rest. Three.');
});
