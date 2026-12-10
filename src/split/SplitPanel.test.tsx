// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, assert, beforeEach, test, vi } from 'vitest';
import { axeProblems } from '../testing/axe';
import type { FileDetail } from '../convert/inspection';
import type { BatchEvent } from '../convert/queue';

const invoke = vi.fn();
let sent: ((event: BatchEvent) => void) | null = null;
vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => invoke(...args),
  Channel: class {
    constructor(handler: (event: BatchEvent) => void) {
      sent = handler;
    }
  },
}));

const { SplitPanel } = await import('./SplitPanel');

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  invoke.mockReset();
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

const talk: FileDetail = {
  summary: {
    container: 'mov',
    durationSeconds: 10,
    hasVideo: true,
    subtitles: [],
    audio: [
      { index: 1, codec: 'aac', channels: 2, language: null },
      { index: 2, codec: 'aac', channels: 1, language: 'eng' },
    ],
  },
};

function respond(job: number | Promise<number>) {
  invoke.mockImplementation(async (command: string) => {
    if (command === 'conversion_limits') return { default: 2, max: 4 };
    if (command === 'start_split' || command === 'start_pdf_split') return job;
    return true;
  });
}

function render(
  props: { names?: string[]; details?: (FileDetail | undefined)[]; selection?: number; onEnded?: () => void } = {},
) {
  const names = props.names ?? ['talk.mp4'];
  act(() =>
    root.render(
      <SplitPanel
        desktop
        selection={props.selection ?? 1}
        generation={7}
        names={names}
        details={props.details ?? names.map(() => talk)}
        onEnded={props.onEnded}
      />,
    ),
  );
}

const button = (label: string) =>
  [...container.querySelectorAll('button')].find(
    (item) => item.textContent === label || item.getAttribute('aria-label') === label,
  );
const field = (label: string, at = 0) =>
  [...container.querySelectorAll('label')]
    .filter((item) => item.querySelector('span')?.textContent === label)
    [at].querySelector<HTMLInputElement | HTMLSelectElement>('input, select')!;
const hint = () => container.querySelector('.row .hint')?.textContent ?? null;
const status = () => container.querySelector('.job-status')?.textContent;
const results = () => [...container.querySelectorAll('.split-results li')].map((item) => item.textContent);
const send = (event: BatchEvent) => act(() => sent!(event));
const log = () => [...container.querySelectorAll('[role="log"] p')].map((item) => item.textContent);

function type(input: HTMLInputElement | HTMLSelectElement, value: string) {
  act(() => {
    const prototype = input instanceof HTMLSelectElement ? HTMLSelectElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event(input instanceof HTMLSelectElement ? 'change' : 'input', { bubbles: true }));
  });
}

test('cuts the parts typed, says where each fast cut runs, and can show each one', async () => {
  respond(5);
  const ended = vi.fn();
  render({ onEnded: ended });
  await settle();
  assert.equal(hint(), 'The part needs an end such as 2:10 or 2:10.25.');
  assert.isTrue(button('Split')!.disabled);
  type(field('End'), '2.5');
  click('Add part');
  // The next part starts where the last one ends.
  assert.equal(field('Start', 1).value, '2.5');
  type(field('End', 1), '0:04.5');
  assert.isNull(hint());

  await act(async () => button('Split')!.click());
  const call = invoke.mock.calls.find((item) => item[0] === 'start_split')!;
  assert.deepEqual(
    { ...call[1], channel: undefined },
    {
      generation: 7,
      index: 0,
      parts: [
        { startMs: 0, endMs: 2_500 },
        { startMs: 2_500, endMs: 4_500 },
      ],
      cut: 'fast',
      track: null,
      atOnce: 2,
      channel: undefined,
    },
  );
  assert.isTrue(field('Start').matches(':disabled'));
  assert.equal(status(), 'Cutting 2 parts: 0 done.');
  send({ kind: 'item', item: 1, event: { kind: 'cutting' } });
  send({ kind: 'item', item: 1, event: { kind: 'progress', outSeconds: 1, fraction: 0.5, done: false } });
  assert.deepEqual(results(), ['0:00 to 0:02.5WaitingCancel', '0:02.5 to 0:04.5Cutting: 50%Cancel']);
  send({ kind: 'item', item: 1, event: { kind: 'cutAt', startMs: 2_000, endMs: 4_550 } });
  send({ kind: 'item', item: 1, event: { kind: 'finished', name: 'talk 0m02.5s-0m04.5s.mp4' } });
  send({
    kind: 'item',
    item: 0,
    event: { kind: 'failed', message: 'The part did not come out as expected.', cleaned: true },
  });
  assert.deepEqual(results(), [
    '0:00 to 0:02.5The part did not come out as expected.',
    '0:02.5 to 0:04.5Saved talk 0m02.5s-0m04.5s.mp4. It runs from 0:02 to 0:04.55.Show in folder',
  ]);
  // Each ending is read out once, in the order the parts ended.
  assert.deepEqual(log(), [
    'Part 2, 0:02.5 to 0:04.5: Saved talk 0m02.5s-0m04.5s.mp4. It runs from 0:02 to 0:04.55.',
    'Part 1, 0:00 to 0:02.5: The part did not come out as expected.',
  ]);
  assert.equal(ended.mock.calls.length, 0);
  send({ kind: 'done', succeeded: 1, failed: 1, cancelled: 0 });
  assert.equal(status(), 'Done: 1 saved, 1 failed.');
  assert.equal(ended.mock.calls.length, 1);
  await act(async () => button('Show part 0:02.5 to 0:04.5 in folder')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['show_batch_output', { job: 5, item: 1 }]);

  // Changing a part clears the finished results.
  type(field('End'), '3');
  assert.isEmpty(results());
});

test('an accurate cut re-encodes the chosen track to the chosen format', async () => {
  respond(6);
  render({ names: ['a.mp4', 'talk.mp4'], details: [{ error: 'Unreadable.' }, talk] });
  await settle();
  assert.equal(hint(), 'Unreadable.');
  type(field('File to split'), '1');
  type(field('End'), '1:00');
  assert.equal(hint(), 'The part goes past the end of the file, which is 0:10 long.');
  type(field('End'), '10');
  assert.notInclude(container.textContent, 'Audio track');
  act(() => container.querySelectorAll<HTMLInputElement>('input[type="radio"]')[1].click());
  type(field('Format'), 'm4aSmall');
  type(field('Audio track'), '2');

  await act(async () => button('Split')!.click());
  const call = invoke.mock.calls.find((item) => item[0] === 'start_split')!;
  assert.deepEqual(
    { ...call[1], channel: undefined },
    {
      generation: 7,
      index: 1,
      parts: [{ startMs: 0, endMs: 10_000 }],
      cut: { accurate: 'm4aSmall' },
      track: 2,
      atOnce: 2,
      channel: undefined,
    },
  );
});

test('parts can be removed, and at most 20 added', () => {
  respond(1);
  render();
  assert.isTrue(button('Remove part 1')!.disabled);
  for (let i = 0; i < 19; i += 1) click('Add part');
  assert.isTrue(button('Add part')!.disabled);
  type(field('End', 19), 'x');
  click('Remove part 20');
  assert.isFalse(button('Add part')!.disabled);
  assert.equal(container.querySelectorAll('.split-parts li').length, 19);
  // Typed text stays with its part when an earlier part is removed.
  type(field('End', 1), '7');
  click('Remove part 1');
  assert.equal(field('End').value, '7');
});

test('keyboard focus stays in the parts after Remove', () => {
  respond(1);
  render();
  click('Add part');
  click('Add part');
  // The part now in that place, then the last part, then Add part once one part is left.
  act(() => button('Remove part 2')!.focus());
  click('Remove part 2');
  assert.equal(document.activeElement, button('Remove part 2'));
  click('Remove part 2');
  assert.equal(document.activeElement, button('Add part'));
  assert.equal(container.querySelectorAll('.split-parts li').length, 1);
});

test('a refused split says why, and a Cancel before Rust answers is sent once it does', async () => {
  invoke.mockImplementation(async (command: string) => {
    if (command === 'start_split') throw 'Splitting is only available in the main window.';
    return undefined;
  });
  render();
  type(field('End'), '5');
  await act(async () => button('Split')!.click());
  assert.equal(
    container.querySelector('[role="alert"]')?.textContent,
    'Splitting is only available in the main window.',
  );
  assert.isEmpty(results());

  let answer!: (job: number) => void;
  respond(new Promise<number>((resolve) => (answer = resolve)));
  await act(async () => button('Split')!.click());
  click('Cancel all');
  assert.equal(button('Cancelling…')?.disabled, true);
  assert.isUndefined(invoke.mock.calls.find((item) => item[0] === 'cancel_conversion'));
  await act(async () => answer(8));
  assert.deepEqual(invoke.mock.calls.at(-1), ['cancel_conversion', { job: 8 }]);
  send({ kind: 'item', item: 0, event: { kind: 'cancelled', cleaned: true } });
  send({ kind: 'done', succeeded: 0, failed: 0, cancelled: 1 });
  assert.deepEqual(results(), ['0:00 to 0:05Cancelled. No output was kept.']);
  assert.deepEqual(log(), ['Part 1, 0:00 to 0:05: Cancelled. No output was kept.']);
  assert.equal(status(), 'Done: 0 saved, 1 cancelled.');
});

test('images cannot be split', () => {
  respond(1);
  render({ names: ['photo.png'], details: [{ image: { format: 'png', width: 2, height: 2 } }] });
  type(field('End'), '1');
  assert.equal(hint(), 'This is an image. Choose an audio or video file to split.');
  assert.isTrue(button('Split')!.disabled);
});

const report: FileDetail = { pdf: { pages: 9, repaired: false } };
const radio = (label: string) =>
  [...container.querySelectorAll<HTMLLabelElement>('label.preset')]
    .find((item) => item.querySelector('span')?.firstChild?.textContent === label)!
    .querySelector('input')!;

test('a PDF is split by the page ranges typed, each into its own PDF', async () => {
  respond(6);
  render({ names: ['report.pdf'], details: [report] });
  await settle();
  // A PDF has no times, cut or format to choose.
  assert.isNull(container.querySelector('.split-parts'));
  assert.notInclude(container.textContent!, 'Accurate, audio only');
  assert.include(container.textContent!, 'This PDF has 9 pages.');
  assert.equal(hint(), 'Type the pages to split out, such as 1-3, 5 or 8-.');
  assert.isTrue(button('Split')!.disabled);

  type(field('Ranges'), '9-7');
  assert.equal(hint(), 'The range 9-7 ends before it starts.');
  type(field('Ranges'), '1-3, 10');
  assert.equal(hint(), 'There is no page 10: this PDF has 9 pages.');
  type(field('Ranges'), '1-3, 3, 8-');
  assert.isNull(hint());
  assert.include(
    container.textContent!,
    'Makes report pages 1-3.pdf, report page 3.pdf and report pages 8-9.pdf. Some pages are in more than one file.',
  );

  await act(async () => button('Split')!.click());
  const call = invoke.mock.calls.find((item) => item[0] === 'start_pdf_split')!;
  assert.deepEqual(
    { ...call[1], channel: undefined },
    {
      generation: 7,
      index: 0,
      ranges: [
        { first: 1, last: 3 },
        { first: 3, last: 3 },
        { first: 8, last: null },
      ],
      atOnce: 2,
      channel: undefined,
    },
  );
  assert.isUndefined(invoke.mock.calls.find((item) => item[0] === 'start_split'));
  assert.isTrue(field('Ranges').matches(':disabled'));
  assert.equal(status(), 'Copying 3 parts: 0 done.');
  send({ kind: 'item', item: 0, event: { kind: 'cutting' } });
  assert.deepEqual(results()[0], 'Pages 1-3Copying the pages…Cancel');
  send({ kind: 'item', item: 0, event: { kind: 'validating' } });
  send({ kind: 'item', item: 0, event: { kind: 'finished', name: 'report pages 1-3.pdf' } });
  send({ kind: 'item', item: 1, event: { kind: 'failed', message: 'Disk full.', cleaned: true } });
  send({ kind: 'item', item: 2, event: { kind: 'finished', name: 'report pages 8-9.pdf' } });
  send({ kind: 'done', succeeded: 2, failed: 1, cancelled: 0 });
  assert.deepEqual(results(), [
    'Pages 1-3Saved report pages 1-3.pdf.Show in folder',
    'Page 3Disk full.',
    'Pages 8-9Saved report pages 8-9.pdf.Show in folder',
  ]);
  assert.deepEqual(log(), [
    'Part 1, Pages 1-3: Saved report pages 1-3.pdf.',
    'Part 2, Page 3: Disk full.',
    'Part 3, Pages 8-9: Saved report pages 8-9.pdf.',
  ]);
  assert.equal(status(), 'Done: 2 saved, 1 failed.');
});

test('every page of a PDF can be split into its own file', async () => {
  respond(3);
  render({ names: ['scan.final.pdf'], details: [{ pdf: { pages: 5, repaired: false } }] });
  await settle();
  act(() => radio('Every page').click());
  assert.isUndefined([...container.querySelectorAll('label')].find((item) => item.textContent === 'Ranges'));
  assert.include(container.textContent!, 'Each of the 5 pages becomes its own PDF.');
  assert.include(
    container.textContent!,
    'Makes scan.final page 1.pdf, scan.final page 2.pdf, scan.final page 3.pdf and 2 more.',
  );
  await act(async () => button('Split')!.click());
  const call = invoke.mock.calls.find((item) => item[0] === 'start_pdf_split')!;
  assert.deepEqual(
    call[1].ranges,
    [1, 2, 3, 4, 5].map((page) => ({ first: page, last: page })),
  );
});

test('a PDF too long to split page by page says so', async () => {
  respond(1);
  render({ names: ['big.pdf'], details: [{ pdf: { pages: 1001, repaired: false } }] });
  await settle();
  act(() => radio('Every page').click());
  assert.equal(hint(), 'A PDF can be split into at most 1,000 files at a time.');
  assert.isTrue(button('Split')!.disabled);
});

/** Lets the limits Rust sends on mount arrive. */
async function settle() {
  await act(async () => {});
}

function click(label: string) {
  act(() => button(label)!.click());
}
