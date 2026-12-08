// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, assert, beforeEach, test, vi } from 'vitest';
import { axeProblems } from '../testing/axe';
import type { TagFile, Tags, TagUpdate } from './model';

const invoke = vi.fn();
let send: ((update: TagUpdate) => void) | null = null;
vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => invoke(...args),
  Channel: class {
    constructor(handler: (update: TagUpdate) => void) {
      send = handler;
    }
  },
}));

const { TagsPanel } = await import('./TagsPanel');

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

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

const FILES: TagFile[] = [
  {
    name: 'one.mp3',
    tags: song({ title: 'One', artist: 'Ana', album: 'Live', cover: { mime: 'image/jpeg', bytes: 10, width: 600, height: 600 } }),
    error: null,
  },
  { name: 'two.flac', tags: song({ format: 'flac', title: 'Two', artist: 'Bo', album: 'Live' }), error: null },
  { name: 'fake.mp3', tags: null, error: 'This file is not the type its name says.' },
];

const CURRENT = 'data:image/png;base64,Y3VycmVudA==';
const NEW = 'data:image/png;base64,bmV3';

let container: HTMLDivElement;
let root: Root;
/** Ends the pending `save_tagged_copies` call, as Rust does once the run is over. */
let finishRun: () => void = () => {};

beforeEach(() => {
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  send = null;
  invoke.mockReset();
  invoke.mockImplementation(async (command: string) => {
    switch (command) {
      case 'choose_tag_files':
        return { kind: 'chosen', files: FILES, skipped: '1 item skipped: 1 folder', version: 5 };
      case 'choose_cover_image':
        return { kind: 'chosen', id: 2, name: 'front.png', width: 800, height: 800, bytes: 1234, preview: NEW };
      case 'cover_preview':
        return CURRENT;
      case 'save_tagged_copies':
        return new Promise<void>((resolve) => {
          finishRun = resolve;
        });
      default:
        return undefined;
    }
  });
});

afterEach(async () => {
  try {
    // Whatever state a test ends in, axe-core finds nothing wrong with it.
    assert.deepEqual(await axeProblems(container), []);
  } finally {
    act(() => root.unmount());
    container.remove();
  }
});

/** The button whose accessible name is `name`: its label, or else its text. */
const button = (name: string) =>
  [...container.querySelectorAll('button')].find((item) => (item.getAttribute('aria-label') ?? item.textContent) === name);
const field = (label: string) => {
  const labelled = [...container.querySelectorAll('label')].find((item) => item.textContent === label)!;
  return container.querySelector<HTMLInputElement>(`#${CSS.escape(labelled.htmlFor)}`)!;
};
const boxes = () => [...container.querySelectorAll<HTMLInputElement>('input[type=checkbox]')];
const statuses = () => [...container.querySelectorAll('[role=status]')].map((item) => item.textContent);
const text = () => container.textContent ?? '';

/** Types `value` into `input` as React hears it. */
function typeInto(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  act(() => {
    setter.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function choose() {
  await act(async () => button('Choose music files')!.click());
}

function saveCall() {
  const call = invoke.mock.calls.find(([command]) => command === 'save_tagged_copies');
  return call?.[1] as { version: number; run: number; files: number[]; edit: unknown } | undefined;
}

test('nothing can be edited or saved until files are chosen', () => {
  act(() => root.render(<TagsPanel desktop />));
  assert.isTrue(field('Title').disabled);
  assert.isTrue(button('Save a tagged copy')!.disabled);
  assert.include(text(), 'Choose MP3, M4A, FLAC, OGG or OPUS files');
});

test('chosen files show their tags, and one that cannot be read says why and is left out', async () => {
  act(() => root.render(<TagsPanel desktop />));
  await choose();
  assert.include(statuses(), '3 music files chosen. 1 could not be read; each says why. 1 item skipped: 1 folder.');
  assert.include(text(), 'One · Ana · Live · JPEG cover, 600 × 600');
  assert.include(text(), 'This file is not the type its name says.');
  assert.deepEqual(
    boxes().map((box) => [box.checked, box.disabled]),
    [
      [true, false],
      [true, false],
      [false, true],
    ],
  );
});

test('a field changed for many files is set in each, and the rest are left alone', async () => {
  act(() => root.render(<TagsPanel desktop />));
  await choose();
  // The album is shared; the artists differ.
  assert.strictEqual(field('Album').value, 'Live');
  assert.strictEqual(field('Artist').value, '');
  assert.strictEqual(field('Artist').placeholder, 'Different in each file');
  assert.include(text(), 'The chosen files have different covers.');
  assert.isTrue(button('Save 2 tagged copies')!.disabled, 'nothing changed yet');
  typeInto(field('Album'), 'Live at Home');
  typeInto(field('Genre'), 'Jazz');
  assert.include(text(), 'Will be set.');
  await act(async () => button('Save 2 tagged copies')!.click());
  const { version, run, files, edit } = saveCall()!;
  assert.deepEqual(
    { version, files, edit },
    {
      version: 5,
      files: [0, 1],
      edit: { album: { change: 'set', value: 'Live at Home' }, genre: { change: 'set', value: 'Jazz' } },
    },
  );
  assert.isAbove(run, 0);
  await act(async () => {
    send!({ kind: 'started', count: 2 });
    send!({ kind: 'file', index: 0, saved: 'one tagged.mp3', error: null, cleaned: true });
    send!({ kind: 'file', index: 1, saved: null, error: 'The tags could not be written into the copy.', cleaned: true });
    send!({ kind: 'done' });
    finishRun();
  });
  assert.include(text(), 'Saved one tagged.mp3');
  assert.include(text(), 'The tags could not be written into the copy.');
  assert.include(statuses(), 'Saved 1 tagged copy next to the originals. 1 could not be saved; each says why.');
});

test("one file's fields show its own tags; emptying one removes it, and Keep undoes a change", async () => {
  act(() => root.render(<TagsPanel desktop />));
  await choose();
  act(() => boxes()[1].click());
  assert.strictEqual(field('Title').value, 'One');
  assert.include(text(), 'Now: JPEG cover, 600 × 600.');
  typeInto(field('Title'), '');
  assert.include(text(), 'Will be removed.');
  typeInto(field('Artist'), 'Someone');
  await act(async () => button('Keep artist as it is')!.click());
  assert.strictEqual(field('Artist').value, 'Ana');
  await act(async () => button('Save a tagged copy')!.click());
  assert.deepEqual(saveCall()!.files, [0]);
  assert.deepEqual(saveCall()!.edit, { title: { change: 'clear' } });
  await act(async () => {
    send!({ kind: 'done' });
    finishRun();
  });
});

test('Keep returns focus to the field it kept, and the cover buttons hand focus on', async () => {
  act(() => root.render(<TagsPanel desktop />));
  await choose();
  typeInto(field('Artist'), 'Someone');
  await act(async () => {
    button('Keep artist as it is')!.focus();
    button('Keep artist as it is')!.click();
  });
  assert.strictEqual(document.activeElement, field('Artist'));
  await act(async () => {
    button('Remove the cover')!.focus();
    button('Remove the cover')!.click();
  });
  assert.strictEqual(document.activeElement, button('Keep the cover as it is'));
  await act(async () => button('Keep the cover as it is')!.click());
  assert.strictEqual(document.activeElement, button('Choose a JPEG or PNG'));
});

test('a value the tags cannot hold is shown as a problem and blocks saving', async () => {
  act(() => root.render(<TagsPanel desktop />));
  await choose();
  typeInto(field('Track'), '0');
  assert.strictEqual(field('Track').getAttribute('aria-invalid'), 'true');
  assert.include(text(), 'Type a track number from 1 to 9999.');
  assert.isTrue(button('Save 2 tagged copies')!.disabled);
  assert.deepEqual(await axeProblems(container), []);
  typeInto(field('Track'), '3');
  assert.isFalse(button('Save 2 tagged copies')!.disabled);
});

test('a chosen cover is named by its number, and the cover can be removed instead', async () => {
  act(() => root.render(<TagsPanel desktop />));
  await choose();
  await act(async () => button('Choose a JPEG or PNG')!.click());
  assert.include(text(), 'New cover: front.png, 800 × 800.');
  await act(async () => button('Save 2 tagged copies')!.click());
  assert.deepEqual(saveCall()!.edit, { cover: { change: 'set', value: 2 } });
  await act(async () => {
    send!({ kind: 'done' });
    finishRun();
  });
  await act(async () => button('Remove the cover')!.click());
  assert.include(text(), 'The cover will be removed.');
  await act(async () => button('Keep the cover as it is')!.click());
  assert.isUndefined(button('Keep the cover as it is'));
  assert.isTrue(button('Save 2 tagged copies')!.disabled);
});

test('choosing other files drops a cover chosen or removed for the earlier ones', async () => {
  act(() => root.render(<TagsPanel desktop />));
  await choose();
  await act(async () => button('Choose a JPEG or PNG')!.click());
  assert.include(text(), 'New cover: front.png, 800 × 800.');
  assert.deepEqual(await axeProblems(container), []);
  await choose();
  assert.notInclude(text(), 'New cover');
  assert.isTrue(button('Save 2 tagged copies')!.disabled);
  await act(async () => button('Remove the cover')!.click());
  await choose();
  assert.notInclude(text(), 'The cover will be removed.');
  assert.isTrue(button('Save 2 tagged copies')!.disabled);
});

test('a temporary file that could not be removed is said, for a file and for a Stop', async () => {
  act(() => root.render(<TagsPanel desktop />));
  await choose();
  typeInto(field('Genre'), 'Jazz');
  await act(async () => button('Save 2 tagged copies')!.click());
  await act(async () => {
    send!({ kind: 'file', index: 0, saved: null, error: 'The drive is full.', cleaned: false });
    send!({ kind: 'file', index: 1, saved: 'two tagged.flac', error: null, cleaned: true });
    send!({ kind: 'done' });
    finishRun();
  });
  const leftover = 'A temporary file could not be removed; Convertit removes it when it next starts.';
  assert.include(text(), `The drive is full. ${leftover}`);
  assert.include(statuses(), `Saved 1 tagged copy next to the originals. 1 could not be saved; each says why. ${leftover}`);
  await act(async () => button('Save 2 tagged copies')!.click());
  await act(async () => {
    send!({ kind: 'cancelled', cleaned: false });
    finishRun();
  });
  assert.include(statuses(), `No copies were saved. Stopped before the rest. ${leftover}`);
});

test('the page stays busy until the last update arrives, even after the call returns', async () => {
  act(() => root.render(<TagsPanel desktop />));
  await choose();
  typeInto(field('Genre'), 'Jazz');
  await act(async () => button('Save 2 tagged copies')!.click());
  assert.deepEqual(await axeProblems(container), []);
  await act(async () => finishRun());
  assert.isTrue(button('Choose music files')!.disabled);
  assert.isDefined(button('Stop'));
  await act(async () => {
    send!({ kind: 'file', index: 0, saved: 'one tagged.mp3', error: null, cleaned: true });
    send!({ kind: 'file', index: 1, saved: 'two tagged.flac', error: null, cleaned: true });
  });
  assert.isTrue(button('Choose music files')!.disabled);
  await act(async () => send!({ kind: 'done' }));
  assert.isFalse(button('Choose music files')!.disabled);
  assert.isUndefined(button('Stop'));
  assert.include(statuses(), 'Saved 2 tagged copies next to the originals.');
});

test('a save that fails to start frees the page at once', async () => {
  act(() => root.render(<TagsPanel desktop />));
  await choose();
  typeInto(field('Genre'), 'Jazz');
  invoke.mockImplementationOnce(async () => {
    throw 'The chosen files changed. Choose them again.';
  });
  await act(async () => button('Save 2 tagged copies')!.click());
  assert.include(statuses(), 'The chosen files changed. Choose them again.');
  assert.isFalse(button('Choose music files')!.disabled);
});

test('Stop asks Rust to stop this run, and the summary says it stopped', async () => {
  act(() => root.render(<TagsPanel desktop />));
  await choose();
  typeInto(field('Year'), '2001');
  await act(async () => button('Save 2 tagged copies')!.click());
  await act(async () => button('Stop')!.click());
  const cancel = invoke.mock.calls.find(([command]) => command === 'cancel_tagging');
  assert.deepEqual(cancel?.[1], { run: saveCall()!.run });
  assert.strictEqual(button('Stopping…')?.disabled, true);
  await act(async () => {
    send!({ kind: 'file', index: 0, saved: 'one tagged.mp3', error: null, cleaned: true });
    send!({ kind: 'cancelled', cleaned: true });
    finishRun();
  });
  assert.include(statuses(), 'Saved 1 tagged copy next to the originals. Stopped before the rest.');
  assert.isUndefined(button('Stop'));
});

test('without the desktop app, nothing can be chosen', () => {
  act(() => root.render(<TagsPanel desktop={false} />));
  assert.isTrue(button('Choose music files')!.disabled);
});

test('one ticked file shows its cover, and a chosen cover shows in its place', async () => {
  act(() => root.render(<TagsPanel desktop />));
  await choose();
  const images = () => [...container.querySelectorAll('img')].map((image) => [image.alt, image.getAttribute('src')]);
  // Two files are ticked, so no one cover is shown.
  assert.deepEqual(images(), []);
  await act(async () => boxes()[1].click());
  assert.deepEqual(images(), [['The cover of one.mp3', CURRENT]]);
  assert.deepEqual(
    invoke.mock.calls.filter(([command]) => command === 'cover_preview').map(([, args]) => args),
    [{ version: 5, index: 0 }],
  );
  await act(async () => button('Choose a JPEG or PNG')!.click());
  assert.deepEqual(images(), [['The new cover, front.png', NEW]]);
  await act(async () => button('Remove the cover')!.click());
  assert.deepEqual(images(), []);
  // A file without a cover asks for none.
  await act(async () => button('Keep the cover as it is')!.click());
  await act(async () => {
    boxes()[0].click();
    boxes()[1].click();
  });
  assert.deepEqual(images(), []);
  assert.lengthOf(invoke.mock.calls.filter(([command]) => command === 'cover_preview'), 1);
});

test('a preview being read, or one that cannot be shown, says so', async () => {
  act(() => root.render(<TagsPanel desktop />));
  await choose();
  let answer: (preview: string | null) => void = () => {};
  let refuse: (error: string) => void = () => {};
  const asked = () =>
    new Promise<string | null>((resolve, reject) => {
      answer = resolve;
      refuse = reject;
    });
  const commands = invoke.getMockImplementation()!;
  invoke.mockImplementation((command: string, args: unknown) =>
    command === 'cover_preview' ? asked() : commands(command, args),
  );
  // Read: it says it is loading, then shows it.
  await act(async () => boxes()[1].click());
  assert.include(text(), 'Loading the cover preview…');
  assert.deepEqual(await axeProblems(container), []);
  await act(async () => answer(CURRENT));
  assert.notInclude(text(), 'Loading the cover preview…');
  assert.isNotNull(container.querySelector('img'));
  // Refused, or none can be made: it says no preview can be shown.
  // Ticking the second file and unticking it again asks anew, and says so until answered.
  await act(async () => boxes()[1].click());
  await act(async () => boxes()[1].click());
  assert.include(text(), 'Loading the cover preview…');
  assert.isNull(container.querySelector('img'));
  await act(async () => refuse('The cover could not be shown.'));
  assert.include(text(), 'No preview of this cover can be shown.');
  await act(async () => boxes()[1].click());
  await act(async () => boxes()[1].click());
  assert.include(text(), 'Loading the cover preview…');
  assert.notInclude(text(), 'No preview of this cover can be shown.');
  await act(async () => answer(null));
  assert.include(text(), 'No preview of this cover can be shown.');
  assert.isNull(container.querySelector('img'));
  // A chosen cover without a preview says so too.
  invoke.mockImplementation((command: string, args: unknown) =>
    command === 'choose_cover_image'
      ? Promise.resolve({ kind: 'chosen', id: 3, name: 'odd.png', width: 9, height: 9, bytes: 99, preview: null })
      : commands(command, args),
  );
  await act(async () => button('Choose a JPEG or PNG')!.click());
  assert.include(text(), 'No preview of the new cover can be shown.');
});
