// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, assert, beforeEach, test, vi } from 'vitest';
import { axeProblems } from '../testing/axe';
import type { FileDetail } from '../convert/inspection';
import type { ConvertEvent } from '../convert/job';

const invoke = vi.fn();
let sent: ((event: ConvertEvent) => void) | null = null;
vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => invoke(...args),
  Channel: class {
    constructor(handler: (event: ConvertEvent) => void) {
      sent = handler;
    }
  },
}));

const { MergePanel } = await import('./MergePanel');

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  invoke.mockReset();
  invoke.mockResolvedValue(undefined);
  sent = null;
});

afterEach(async () => {
  try {
    // Whatever state a test ends in, axe-core finds nothing wrong with it.
    assert.deepEqual(await axeProblems(container), []);
  } finally {
    // Even after a failed check, so no React root is left for the next test.
    act(() => root.unmount());
    container.remove();
  }
});

const tone: FileDetail = {
  summary: {
    container: 'mov',
    durationSeconds: 2,
    hasVideo: false,
    subtitles: [],
    audio: [{ index: 0, codec: 'aac', channels: 2, language: null }],
  },
};

const NAMES = ['a.m4a', 'b.m4a', 'c.m4a'];

const button = (label: string) =>
  [...container.querySelectorAll('button')].find(
    (item) => item.textContent === label || item.getAttribute('aria-label') === label,
  );
const status = () => container.querySelector('.job-status')?.textContent;
const order = () => [...container.querySelectorAll('.merge-order .file-name')].map((item) => item.textContent);
const click = (label: string) => act(() => button(label)!.click());
const send = (event: ConvertEvent) => act(() => sent!(event));

function render(
  props: {
    names?: string[];
    details?: (FileDetail | undefined)[];
    selection?: number;
    generation?: number | null;
    onEnded?: () => void;
  } = {},
) {
  const names = props.names ?? NAMES;
  act(() =>
    root.render(
      <MergePanel
        desktop
        selection={props.selection ?? 1}
        generation={props.generation === undefined ? 7 : props.generation}
        names={names}
        details={props.details ?? names.map(() => tone)}
        onEnded={props.onEnded}
      />,
    ),
  );
}

test('merges the files in the order set, and can show the result', async () => {
  invoke.mockImplementation(async (command: string) => (command === 'start_merge' ? 41 : undefined));
  const ended = vi.fn();
  render({ onEnded: ended });
  assert.deepEqual(order(), NAMES);
  click('Move c.m4a up');
  click('Move a.m4a down');
  assert.deepEqual(order(), ['c.m4a', 'a.m4a', 'b.m4a']);
  assert.isTrue(button('Move c.m4a up')!.disabled);
  assert.isTrue(button('Move b.m4a down')!.disabled);

  await act(async () => button('Merge')!.click());
  const call = invoke.mock.calls.find((item) => item[0] === 'start_merge')!;
  assert.deepEqual({ ...call[1], channel: undefined }, {
    generation: 7,
    order: [2, 0, 1],
    pages: null,
    channel: undefined,
  });
  assert.equal(status(), 'Checking that the files can be merged…');
  assert.isTrue(button('Move a.m4a up')!.disabled);
  send({ kind: 'merging' });
  send({ kind: 'progress', outSeconds: 3, fraction: 0.5, done: false });
  assert.equal(status(), 'Merging: 50%');
  send({ kind: 'validating' });
  send({ kind: 'finished', name: 'c joined.m4a' });
  assert.equal(status(), 'Saved c joined.m4a next to c.m4a.');
  assert.equal(ended.mock.calls.length, 1);
  await act(async () => button('Show in folder')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['show_conversion_output', { job: 41 }]);

  // Changing the order starts again; a new selection is merged in the order chosen.
  click('Move a.m4a up');
  assert.isUndefined(button('Show in folder'));
  render({ selection: 2 });
  assert.deepEqual(order(), NAMES);
});

test('a merge can be cancelled once Rust has claimed it', async () => {
  invoke.mockImplementation(async (command: string) => (command === 'start_merge' ? 9 : true));
  render();
  await act(async () => button('Merge')!.click());
  await act(async () => button('Cancel')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['cancel_conversion', { job: 9 }]);
  assert.equal(status(), 'Cancelling…');
  send({ kind: 'cancelled', cleaned: true });
  assert.equal(status(), 'Merge cancelled. No merged file was kept.');
  assert.isDefined(button('Merge'));
});

test('files left out are not merged, and fewer than two cannot be', async () => {
  render();
  click('Leave b.m4a out');
  assert.deepEqual(order(), ['a.m4a', 'c.m4a']);
  assert.include(container.textContent, '1 of 3 chosen files left out.');
  click('Leave a.m4a out');
  assert.isTrue(button('Merge')!.disabled);
  assert.include(container.textContent, 'Choose at least two files to merge, or one photo to make a PDF.');
  click('Use all files again');
  assert.deepEqual(order(), NAMES);
  assert.isFalse(button('Merge')!.disabled);
});

test('a refused merge shows the reason, and nothing starts before the files are read', async () => {
  render({ generation: null });
  assert.isTrue(button('Merge')!.disabled);
  invoke.mockImplementation(async (command: string) => {
    if (command === 'start_merge') throw 'Another conversion is running.';
  });
  render();
  await act(async () => button('Merge')!.click());
  assert.equal(status(), 'Another conversion is running.');
  invoke.mockResolvedValue(3);
  await act(async () => button('Merge')!.click());
  send({ kind: 'failed', message: 'b.m4a cannot be merged with a.m4a without re-encoding.', cleaned: true });
  assert.equal(status(), 'b.m4a cannot be merged with a.m4a without re-encoding.');
  assert.isUndefined(button('Show in folder'));
});

test('a running merge keeps showing its own files when new ones are chosen', async () => {
  invoke.mockImplementation(async (command: string) => (command === 'start_merge' ? 5 : undefined));
  render();
  click('Move c.m4a up');
  await act(async () => button('Merge')!.click());
  render({ selection: 2, names: ['x.mp4', 'y.mp4'] });
  assert.deepEqual(order(), ['a.m4a', 'c.m4a', 'b.m4a']);
  assert.isUndefined(button('Move x.mp4 up'));
  send({ kind: 'finished', name: 'a joined.m4a' });
  // Once it ends, the new files are listed; the ending still names the merge's files.
  assert.deepEqual(order(), ['x.mp4', 'y.mp4']);
  assert.equal(status(), 'Saved a joined.m4a next to a.m4a.');
  await act(async () => button('Show in folder')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['show_conversion_output', { job: 5 }]);
});

test('Merge waits until every file in the order has been read', () => {
  render({ details: [tone, undefined, tone] });
  assert.isTrue(button('Merge')!.disabled);
  click('Leave b.m4a out');
  assert.isFalse(button('Merge')!.disabled);
});

test('a type Convertit cannot write is named, and Merge waits until it is left out', () => {
  render({ names: ['a.m4a', 'b.mkv', 'c.m4a'] });
  assert.include(container.textContent, 'Convertit merges only MP4, M4A and WAV files. Leave out b.mkv.');
  assert.isTrue(button('Merge')!.disabled);
  click('Leave b.mkv out');
  assert.notInclude(container.textContent, 'Leave out b.mkv');
  assert.isFalse(button('Merge')!.disabled);
});

test('PDFs show how many pages the merged file will have, and cannot be mixed with media', async () => {
  const pdf = (pages: number): FileDetail => ({ pdf: { pages, repaired: false } });
  invoke.mockResolvedValue(4);
  render({ names: ['a.pdf', 'b.pdf', 'c.m4a'], details: [pdf(3), pdf(1_200), tone] });
  assert.include(container.textContent, 'PDF · 1,200 pages');
  assert.include(container.textContent, 'PDFs can only be merged with other PDFs.');
  assert.isTrue(button('Merge')!.disabled);
  click('Leave c.m4a out');
  assert.notInclude(container.textContent, 'PDFs can only be merged');
  assert.include(container.textContent, 'The merged PDF will have 1,203 pages.');
  click('Move b.pdf up');
  await act(async () => button('Merge')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1)?.slice(0, 1), ['start_merge']);
  assert.deepEqual((invoke.mock.calls.at(-1)?.[1] as { order: number[] }).order, [1, 0]);
  send({ kind: 'finished', name: 'b joined.pdf' });
  assert.equal(status(), 'Saved b joined.pdf next to b.pdf.');
});

test('pages typed for each PDF set the total and go to Rust in merge order', async () => {
  const pdf = (pages: number): FileDetail => ({ pdf: { pages, repaired: false } });
  invoke.mockResolvedValue(4);
  render({ names: ['a.pdf', 'b.pdf', 'c.pdf'], details: [pdf(9), pdf(2), pdf(5)] });
  assert.include(container.textContent, 'The merged PDF will have 16 pages.');
  const input = (name: string) => container.querySelector<HTMLInputElement>(`input[aria-label="Pages of ${name}"]`)!;
  const type = (name: string, text: string) =>
    act(() => {
      const field = input(name);
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(field, text);
      field.dispatchEvent(new Event('input', { bubbles: true }));
    });
  type('a.pdf', '9-7, 1');
  type('c.pdf', '6');
  // c.pdf has no page 6: the merge waits, and the field says why.
  assert.include(container.textContent, 'There is no page 6: this PDF has 5 pages.');
  assert.equal(input('c.pdf').getAttribute('aria-invalid'), 'true');
  const describedBy = input('c.pdf').getAttribute('aria-describedby')!;
  assert.equal(document.getElementById(describedBy)?.textContent, 'There is no page 6: this PDF has 5 pages.');
  assert.isTrue(button('Merge')!.disabled);
  assert.include(container.textContent, 'Correct the pages marked above to merge.');
  assert.notInclude(container.textContent, 'The merged PDF will have');
  type('c.pdf', '5,5');
  assert.isNull(input('c.pdf').getAttribute('aria-invalid'));
  assert.include(container.textContent, 'The merged PDF will have 8 pages.');
  click('Move c.pdf up');
  click('Leave b.pdf out');
  assert.include(container.textContent, 'The merged PDF will have 6 pages.');
  await act(async () => button('Merge')!.click());
  const [, args] = invoke.mock.calls.at(-1)!;
  assert.deepEqual((args as { order: number[] }).order, [0, 2]);
  assert.deepEqual((args as { pages: string[] }).pages, ['9-7, 1', '5,5']);
  assert.isTrue(input('a.pdf').disabled);
});

test('typed pages are forgotten when new files are chosen', () => {
  const pdf: FileDetail = { pdf: { pages: 3, repaired: false } };
  render({ names: ['a.pdf', 'b.pdf'], details: [pdf, pdf] });
  const field = container.querySelector<HTMLInputElement>('input[aria-label="Pages of a.pdf"]')!;
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(field, '2');
    field.dispatchEvent(new Event('input', { bubbles: true }));
  });
  assert.include(container.textContent, 'The merged PDF will have 4 pages.');
  render({ selection: 2, names: ['a.pdf', 'b.pdf'], details: [pdf, pdf] });
  assert.equal(container.querySelector<HTMLInputElement>('input[aria-label="Pages of a.pdf"]')!.value, '');
  assert.include(container.textContent, 'The merged PDF will have 6 pages.');
});

test('no page total is shown until every PDF in the order has been read', () => {
  const pdf: FileDetail = { pdf: { pages: 3, repaired: false } };
  render({ names: ['a.pdf', 'b.pdf', 'c.pdf'], details: [pdf, { error: 'Damaged.' }, undefined] });
  assert.notInclude(container.textContent, 'The merged PDF will have');
  click('Leave b.pdf out');
  assert.notInclude(container.textContent, 'The merged PDF will have');
  render({ names: ['a.pdf', 'b.pdf', 'c.pdf'], details: [pdf, { error: 'Damaged.' }, pdf] });
  assert.include(container.textContent, 'The merged PDF will have 6 pages.');
});

test('keyboard focus stays in the list when rows move or are left out', () => {
  render({ names: ['a.m4a', 'b.m4a', 'c.m4a', 'd.m4a'] });
  const press = (label: string) => {
    button(label)!.focus();
    click(label);
    return document.activeElement?.getAttribute('aria-label') ?? document.activeElement?.textContent;
  };
  // Up and Down follow the moved file; at the end of the list, the other direction takes over.
  assert.equal(press('Move c.m4a up'), 'Move c.m4a up');
  assert.equal(press('Move c.m4a up'), 'Move c.m4a down');
  assert.equal(press('Move b.m4a down'), 'Move b.m4a up');
  // Leave out moves to the next row, or the previous one at the end.
  assert.equal(press('Leave a.m4a out'), 'Leave d.m4a out');
  assert.equal(press('Leave b.m4a out'), 'Leave d.m4a out');
  assert.deepEqual(order(), ['c.m4a', 'd.m4a']);
  // Using all files again returns focus to the list.
  assert.equal(press('Use all files again'), 'Merge order, 4 files');
});

test('leaving every file out moves focus to Use all files again, and other updates leave focus alone', async () => {
  invoke.mockImplementation(async (command: string) => (command === 'start_merge' ? 6 : undefined));
  render({ names: ['a.m4a', 'b.m4a'] });
  button('Leave a.m4a out')!.focus();
  click('Leave a.m4a out');
  assert.equal(document.activeElement?.getAttribute('aria-label'), 'Leave b.m4a out');
  click('Leave b.m4a out');
  assert.equal(document.activeElement?.textContent, 'Use all files again');
  click('Use all files again');
  assert.equal(document.activeElement?.getAttribute('aria-label'), 'Merge order, 2 files');

  // A control outside the panel keeps focus through a merge and a new selection.
  const outside = document.createElement('button');
  document.body.append(outside);
  outside.focus();
  await act(async () => button('Merge')!.click());
  send({ kind: 'finished', name: 'a joined.m4a' });
  render({ selection: 2, names: ['x.mp4', 'y.mp4'] });
  assert.equal(document.activeElement, outside);
  outside.remove();
});

const photo: FileDetail = { image: { format: 'jpeg', width: 4000, height: 3000 } };
const startMerge = () => invoke.mock.calls.find((item) => item[0] === 'start_merge')?.[1] as Record<string, unknown>;

test('photos become one PDF within the size limit picked, and the result says the sizes', async () => {
  invoke.mockImplementation(async (command: string) => (command === 'start_merge' ? 9 : undefined));
  render({ names: ['1.jpg', '2.jpg'], details: [photo, photo] });
  assert.isUndefined(button('Merge'));
  assert.include(container.textContent, 'The PDF will have 2 pages, one for each photo.');
  const limit = container.querySelector('select')!;
  assert.deepEqual([...limit.options].map((option) => option.textContent), ['500 KB', '1 MB', '2 MB', '5 MB', '10 MB', '25 MB']);
  assert.equal(limit.value, '1000000');
  act(() => {
    limit.value = '2000000';
    limit.dispatchEvent(new Event('change', { bubbles: true }));
  });
  click('Move 2.jpg up');

  await act(async () => button('Make PDF')!.click());
  assert.deepEqual({ ...startMerge(), channel: undefined }, {
    generation: 7,
    order: [1, 0],
    pages: null,
    sizeLimit: 2_000_000,
    channel: undefined,
  });
  // The limit cannot change under a running job.
  assert.isNull(container.querySelector('select:not([disabled])'));
  send({ kind: 'finished', name: '2 joined.pdf', sizes: { before: 9 * 1024 * 1024, after: 1900 * 1024 } });
  assert.equal(status(), 'Saved 2 joined.pdf next to 2.jpg. The photos take 9.0 MB; the PDF takes 1.9 MB.');
});

test('one photo is enough for a PDF, and photos cannot be mixed with media', async () => {
  invoke.mockResolvedValue(3);
  render({ names: ['1.jpg', 'a.m4a'], details: [photo, tone] });
  assert.include(container.textContent, 'Photos can only be made into a PDF with other photos.');
  assert.isNull(container.querySelector('select'));
  assert.isTrue(button('Merge')!.disabled);
  click('Leave a.m4a out');
  assert.include(container.textContent, 'The PDF will have 1 page.');
  assert.notInclude(container.textContent, 'Choose at least two files');
  await act(async () => button('Make PDF')!.click());
  assert.deepEqual({ ...startMerge(), channel: undefined }, {
    generation: 7,
    order: [0],
    pages: null,
    sizeLimit: 1_000_000,
    channel: undefined,
  });
  send({ kind: 'failed', message: 'The size limit is too small for these 1 photos.', cleaned: true });
  assert.equal(status(), 'The size limit is too small for these 1 photos.');
});

test('media and PDF merges send no size limit, and Make PDF waits for every photo to be read', async () => {
  invoke.mockResolvedValue(5);
  render();
  await act(async () => button('Merge')!.click());
  assert.notProperty(startMerge(), 'sizeLimit');
  render({ names: ['1.jpg', '2.jpg'], details: [photo, undefined], selection: 2 });
  send({ kind: 'cancelled', cleaned: true });
  assert.isTrue(button('Make PDF')!.disabled);
  assert.notInclude(container.textContent, 'The PDF will have');
});

test('a file that could not be read keeps photos from becoming a PDF until it is left out', async () => {
  invoke.mockResolvedValue(6);
  render({ names: ['1.jpg', 'bad.mp4'], details: [photo, { error: 'The media engine is missing.' }] });
  assert.isTrue(button('Make PDF')!.disabled);
  assert.include(container.textContent, 'bad.mp4 could not be read, so it cannot go into the PDF. Leave it out.');
  assert.notInclude(container.textContent, 'The PDF will have');
  await act(async () => button('Make PDF')!.click());
  assert.isUndefined(startMerge());
  click('Leave bad.mp4 out');
  assert.isFalse(button('Make PDF')!.disabled);
  assert.include(container.textContent, 'The PDF will have 1 page.');
  // With the only photo left out too, the hint still allows one photo.
  click('Leave 1.jpg out');
  assert.include(container.textContent, 'Choose at least two files to merge, or one photo to make a PDF.');
});

test('a photo can be turned and marked, and its marks go to Rust in the order set', async () => {
  invoke.mockImplementation(async (command: string) =>
    command === 'start_merge'
      ? 9
      : command === 'photo_preview'
        ? { url: 'data:image/gif;base64,R0lGODlhAQABAAAAACwAAAAAAQABAAA=', width: 1000, height: 750 }
        : undefined,
  );
  render({ names: ['1.jpg', '2.jpg'], details: [photo, photo] });
  assert.isNull(container.querySelector('.marks-editor'));
  await act(async () => button('Turn 2.jpg or mark areas of it')!.click());
  const [command, { request, ...asked }] = invoke.mock.calls.at(-1) as [string, Record<string, unknown>];
  assert.deepEqual([command, asked], ['photo_preview', { generation: 7, index: 1, turns: 0 }]);
  assert.isNumber(request);
  assert.equal(button('Turn 2.jpg or mark areas of it')!.getAttribute('aria-expanded'), 'true');
  await act(async () => button('Turn right')!.click());
  click('Add area');
  assert.include(container.textContent, 'Turned · 1 area marked');
  click('Done');
  assert.isNull(container.querySelector('.marks-editor'));
  assert.include(container.textContent, 'Turned · 1 area marked');

  click('Move 2.jpg up');
  await act(async () => button('Make PDF')!.click());
  assert.deepEqual({ ...startMerge(), channel: undefined }, {
    generation: 7,
    order: [1, 0],
    pages: ['1:3500,4250,3000,1500', ''],
    sizeLimit: 1_000_000,
    channel: undefined,
  });
  // New files start with no marks.
  send({ kind: 'cancelled', cleaned: true });
  render({ names: ['3.jpg'], details: [photo], selection: 2 });
  assert.notInclude(container.textContent, 'area marked');
});

test('the page being marked closes when its photo is left out, and media rows have no marks', async () => {
  invoke.mockResolvedValue({ url: 'data:image/gif;base64,R0lGODlhAQABAAAAACwAAAAAAQABAAA=', width: 10, height: 10 });
  render({ names: ['1.jpg', '2.jpg'], details: [photo, photo] });
  await act(async () => button('Turn 1.jpg or mark areas of it')!.click());
  assert.isNotNull(container.querySelector('.marks-editor'));
  // Another photo's page takes the editor's place whole, with nothing of the first's.
  await act(async () => button('Turn 2.jpg or mark areas of it')!.click());
  assert.equal(container.querySelector('.marks-editor')!.getAttribute('aria-label'), 'Areas to keep sharp on 2.jpg');
  assert.equal(button('Turn 1.jpg or mark areas of it')!.getAttribute('aria-expanded'), 'false');
  await act(async () => button('Turn 1.jpg or mark areas of it')!.click());
  click('Leave 1.jpg out');
  assert.isNull(container.querySelector('.marks-editor'));
  // Bringing the photo back does not bring its editor back.
  click('Use all files again');
  assert.isNull(container.querySelector('.marks-editor'));
  assert.equal(button('Turn 1.jpg or mark areas of it')!.getAttribute('aria-expanded'), 'false');
  render({ selection: 3 });
  assert.isUndefined(button('Mark areas'));
});
