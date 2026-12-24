// @vitest-environment jsdom
import { act, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, assert, beforeEach, test, vi } from 'vitest';
import { axeProblems } from '../testing/axe';
import { marksText, NO_MARKS, type PageMarks } from './marks';

const invoke = vi.fn();
vi.mock('@tauri-apps/api/core', () => ({ invoke: (...args: unknown[]) => invoke(...args) }));

const { MarksEditor } = await import('./MarksEditor');

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;
let latest: PageMarks;
const closed = vi.fn();
const PIXEL = 'data:image/gif;base64,R0lGODlhAQABAAAAACwAAAAAAQABAAA=';

beforeEach(() => {
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  invoke.mockReset();
  invoke.mockResolvedValue({ url: PIXEL, width: 1000, height: 750 });
  closed.mockReset();
  latest = NO_MARKS;
});

afterEach(async () => {
  try {
    assert.deepEqual(await axeProblems(container), []);
  } finally {
    act(() => root.unmount());
    container.remove();
  }
});

function Held({ start, disabled }: { start: PageMarks; disabled?: boolean }) {
  const [marks, setMarks] = useState(start);
  latest = marks;
  return (
    <MarksEditor generation={7} index={2} name="scan.jpg" marks={marks} disabled={disabled} onChange={setMarks} onClose={closed} />
  );
}

async function render(start: PageMarks = NO_MARKS, disabled = false) {
  await act(async () => root.render(<Held start={start} disabled={disabled} />));
}

const button = (label: string) =>
  [...container.querySelectorAll('button')].find(
    (item) => item.textContent === label || item.getAttribute('aria-label') === label,
  )!;
const click = (label: string) => act(() => button(label).click());
/** What preview call `at` asked for, without its request number. */
const asked = (at: number) => {
  const [command, { request: _, ...rest }] = invoke.mock.calls.at(at) as [string, Record<string, unknown>];
  return [command, rest];
};
const areas = () => [...container.querySelectorAll<HTMLButtonElement>('button.area-mark')];
const status = () => container.querySelector('.job-status')?.textContent;
const key = (target: Element, name: string, shiftKey = false) =>
  act(() => {
    target.dispatchEvent(new KeyboardEvent('keydown', { key: name, shiftKey, bubbles: true, cancelable: true }));
  });

test('shows the page as turned, and turning asks for it again with its areas turned too', async () => {
  await render({ turns: 0, areas: [{ x: 500, y: 250, width: 3000, height: 800 }] });
  assert.deepEqual(asked(0), ['photo_preview', { generation: 7, index: 2, turns: 0 }]);
  const picture = container.querySelector('img')!;
  assert.equal(picture.getAttribute('alt'), 'The page made from scan.jpg');
  assert.equal(areas()[0].style.left, '5%');
  assert.equal(areas()[0].style.width, '30%');

  await act(async () => button('Turn right').click());
  assert.deepEqual(asked(-1), ['photo_preview', { generation: 7, index: 2, turns: 1 }]);
  // Each request is numbered higher than the last, so Rust knows the latest.
  const numbers = invoke.mock.calls.map((call) => (call[1] as { request: number }).request);
  assert.isTrue(numbers.every((number, at) => Number.isSafeInteger(number) && (at === 0 || number > numbers[at - 1])));
  assert.equal(marksText(latest), '1:8950,500,800,3000');
  await act(async () => button('Turn left').click());
  assert.equal(marksText(latest), '0:500,250,3000,800');
});

test('areas are added, moved, sized and removed with the keyboard alone', async () => {
  await render();
  assert.equal(status(), '0 areas marked.');
  assert.isTrue(button('Remove area').disabled);
  click('Add area');
  assert.lengthOf(areas(), 1);
  // The new area has keyboard focus and says where it is.
  assert.equal(document.activeElement, areas()[0]);
  assert.equal(areas()[0].getAttribute('aria-label'), 'Area 1 of 1');
  assert.equal(
    status(),
    'Area 1: 30% of the page wide and 15% tall, 35% from the left and 43% from the top.',
  );
  key(areas()[0], 'ArrowLeft');
  key(areas()[0], 'ArrowDown');
  assert.equal(marksText(latest), '0:3400,4350,3000,1500');
  key(areas()[0], 'ArrowRight', true);
  key(areas()[0], 'ArrowUp', true);
  assert.equal(marksText(latest), '0:3400,4350,3100,1400');
  key(areas()[0], 'a');
  assert.equal(marksText(latest), '0:3400,4350,3100,1400');

  click('Add area');
  assert.lengthOf(areas(), 2);
  assert.equal(document.activeElement, areas()[1]);
  key(areas()[1], 'Delete');
  // Focus stays with the areas while there is one.
  assert.lengthOf(areas(), 1);
  assert.equal(document.activeElement, areas()[0]);
  click('Remove area');
  assert.lengthOf(areas(), 0);
  assert.equal(document.activeElement, button('Add area'));
  assert.equal(marksText(latest), '');
  click('Done');
  assert.equal(closed.mock.calls.length, 1);
});

test('a mouse drags an area, and its corner sizes it', async () => {
  await render({ turns: 0, areas: [{ x: 1000, y: 1000, width: 2000, height: 2000 }] });
  const page = container.querySelector<HTMLDivElement>('.marks-page')!;
  page.getBoundingClientRect = () => ({ width: 500, height: 400, left: 0, top: 0 }) as DOMRect;
  const pointer = (target: Element, type: string, clientX: number, clientY: number) =>
    act(() => {
      const event = new MouseEvent(type, { clientX, clientY, button: 0, bubbles: true, cancelable: true });
      target.dispatchEvent(event);
    });
  // 50 of 500 pixels across is a tenth of the page; 40 of 400 down is another.
  pointer(areas()[0], 'pointerdown', 100, 100);
  pointer(page, 'pointermove', 150, 140);
  pointer(page, 'pointerup', 150, 140);
  assert.equal(marksText(latest), '0:2000,2000,2000,2000');
  // Moving with no button held changes nothing.
  pointer(page, 'pointermove', 300, 300);
  assert.equal(marksText(latest), '0:2000,2000,2000,2000');
  pointer(container.querySelector('.area-mark-size')!, 'pointerdown', 200, 200);
  pointer(page, 'pointermove', 250, 160);
  pointer(page, 'pointerup', 250, 160);
  assert.equal(marksText(latest), '0:2000,2000,3000,1000');

  // A drag whose pointer is lost, as when it is let go outside the window, is over.
  pointer(areas()[0], 'pointerdown', 100, 100);
  act(() => {
    areas()[0].dispatchEvent(new Event('lostpointercapture', { bubbles: true }));
  });
  pointer(page, 'pointermove', 300, 300);
  assert.equal(marksText(latest), '0:2000,2000,3000,1000');
  // The areas are the editor's own: the logo's class is not theirs.
  assert.isNull(container.querySelector('.mark'));
});

test('a drag follows only the pointer that began it, and ends when its area is removed', async () => {
  await render({
    turns: 0,
    areas: [
      { x: 1000, y: 1000, width: 2000, height: 2000 },
      { x: 6000, y: 6000, width: 1000, height: 1000 },
    ],
  });
  const page = container.querySelector<HTMLDivElement>('.marks-page')!;
  page.getBoundingClientRect = () => ({ width: 500, height: 400, left: 0, top: 0 }) as DOMRect;
  const pointer = (target: Element, type: string, pointerId: number, clientX: number, clientY: number) =>
    act(() => {
      const event = new MouseEvent(type, { clientX, clientY, button: 0, bubbles: true, cancelable: true });
      Object.defineProperty(event, 'pointerId', { value: pointerId });
      target.dispatchEvent(event);
    });
  const both = '0:1000,1000,2000,2000;6000,6000,1000,1000';
  pointer(areas()[0], 'pointerdown', 1, 100, 100);
  // Another finger neither moves the area, takes another area, nor ends the drag.
  pointer(page, 'pointermove', 2, 400, 300);
  pointer(areas()[1], 'pointerdown', 2, 320, 260);
  pointer(page, 'pointermove', 2, 400, 300);
  pointer(page, 'pointerup', 2, 400, 300);
  assert.equal(marksText(latest), both);
  pointer(page, 'pointermove', 1, 150, 140);
  assert.equal(marksText(latest), '0:2000,2000,2000,2000;6000,6000,1000,1000');
  // Removing the dragged area ends the drag: the other area does not take its place.
  key(areas()[0], 'Delete');
  pointer(page, 'pointermove', 1, 200, 180);
  assert.equal(marksText(latest), '0:6000,6000,1000,1000');
});

test('a drag does not go on over the page once it is turned', async () => {
  await render({ turns: 0, areas: [{ x: 1000, y: 1000, width: 2000, height: 2000 }] });
  const box = () => ({ width: 500, height: 400, left: 0, top: 0 }) as DOMRect;
  const pointer = (target: Element, type: string, clientX: number, clientY: number) =>
    act(() => {
      const event = new MouseEvent(type, { clientX, clientY, button: 0, bubbles: true, cancelable: true });
      Object.defineProperty(event, 'pointerId', { value: 1 });
      target.dispatchEvent(event);
    });
  container.querySelector<HTMLDivElement>('.marks-page')!.getBoundingClientRect = box;
  pointer(areas()[0], 'pointerdown', 100, 100);
  await act(async () => button('Turn right').click());
  assert.equal(marksText(latest), '1:7000,1000,2000,2000');
  // The page was drawn again, and the pointer's capture went with the old one.
  const page = container.querySelector<HTMLDivElement>('.marks-page')!;
  page.getBoundingClientRect = box;
  act(() => {
    document.dispatchEvent(new Event('lostpointercapture'));
  });
  pointer(page, 'pointermove', 150, 140);
  assert.equal(marksText(latest), '1:7000,1000,2000,2000');
});

test('a job that starts during a drag stops the drag', async () => {
  const start: PageMarks = { turns: 0, areas: [{ x: 1000, y: 1000, width: 2000, height: 2000 }] };
  function Locking() {
    const [marks, setMarks] = useState(start);
    const [locked, setLocked] = useState(false);
    latest = marks;
    return (
      <>
        <button type="button" onClick={() => setLocked(true)}>
          lock
        </button>
        <MarksEditor generation={7} index={0} name="scan.jpg" marks={marks} disabled={locked} onChange={setMarks} onClose={closed} />
      </>
    );
  }
  await act(async () => root.render(<Locking />));
  const page = container.querySelector<HTMLDivElement>('.marks-page')!;
  page.getBoundingClientRect = () => ({ width: 500, height: 400, left: 0, top: 0 }) as DOMRect;
  const pointer = (target: Element, type: string, clientX: number, clientY: number) =>
    act(() => {
      target.dispatchEvent(new MouseEvent(type, { clientX, clientY, button: 0, bubbles: true, cancelable: true }));
    });
  pointer(areas()[0], 'pointerdown', 100, 100);
  click('lock');
  pointer(page, 'pointermove', 150, 140);
  assert.equal(marksText(latest), '0:1000,1000,2000,2000');
});

test('an area added while the page loads is focused once the page is shown', async () => {
  let show: (preview: { url: string; width: number; height: number }) => void = () => {};
  invoke.mockReturnValue(new Promise((resolve) => (show = resolve)));
  await render();
  assert.include(container.textContent, 'Loading the page…');
  click('Add area');
  assert.lengthOf(areas(), 0);
  assert.equal(marksText(latest), '0:3500,4250,3000,1500');
  await act(async () => show({ url: PIXEL, width: 1000, height: 750 }));
  assert.lengthOf(areas(), 1);
  assert.equal(document.activeElement, areas()[0]);
});

test('a page that cannot be shown says why, and a running job locks the areas', async () => {
  invoke.mockRejectedValue('scan.jpg: This file is not a photo Convertit can read.');
  await render();
  assert.include(container.textContent, 'This file is not a photo Convertit can read.');
  assert.isNull(container.querySelector('.marks-page'));
  act(() => root.unmount());
  root = createRoot(container);

  invoke.mockResolvedValue({ url: PIXEL, width: 750, height: 1000 });
  const twelve: PageMarks = {
    turns: 0,
    areas: Array.from({ length: 12 }, (_, at) => ({ x: at * 500, y: at * 500, width: 500, height: 500 })),
  };
  await render(twelve);
  assert.isTrue(button('Add area').disabled);
  assert.include(container.textContent, 'A page can hold up to 12 areas.');
  act(() => root.unmount());
  root = createRoot(container);

  await render({ turns: 0, areas: [{ x: 0, y: 0, width: 500, height: 500 }] }, true);
  assert.isTrue(areas()[0].disabled);
  for (const label of ['Turn left', 'Turn right', 'Add area', 'Remove area']) assert.isTrue(button(label).disabled, label);
  assert.isFalse(button('Done').disabled);
});
