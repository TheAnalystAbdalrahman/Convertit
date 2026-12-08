// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, assert, beforeEach, test, vi } from 'vitest';
import { I18nProvider, isolate, type Locale } from '../i18n/i18n';
import { axeProblems } from '../testing/axe';
import type { GroupView, ScanUpdate, Skipped } from './model';

const invoke = vi.fn();
let send: ((update: ScanUpdate) => void) | null = null;
vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => invoke(...args),
  Channel: class {
    constructor(handler: (update: ScanUpdate) => void) {
      send = handler;
    }
  },
}));

const { DuplicatesPanel } = await import('./DuplicatesPanel');

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const NOTHING_SKIPPED: Skipped = {
  links: 0,
  system: 0,
  onlineOnly: 0,
  empty: 0,
  hardLinks: 0,
  changed: 0,
  unreadable: 0,
  tooMany: false,
};

const GROUPS: GroupView[] = [
  {
    size: 2048,
    sha256: 'a'.repeat(64),
    files: [
      { name: 'Photos/beach.jpg', pathLength: 30, modified: Date.UTC(2024, 0, 1) },
      { name: 'Backup/2024/beach.jpg', pathLength: 50, modified: Date.UTC(2024, 5, 1) },
      { name: 'Photos/beach (1).jpg', pathLength: 45, modified: Date.UTC(2023, 0, 1) },
    ],
  },
  {
    size: 1024,
    sha256: 'b'.repeat(64),
    files: [
      // Names of the same length, but the second copy's full path is shorter.
      { name: 'Photos/notes.txt', pathLength: 60, modified: null },
      { name: 'Backup/notes.txt', pathLength: 35, modified: Date.UTC(2022, 0, 1) },
    ],
  },
];

let container: HTMLDivElement;
let root: Root;
/** Ends the pending `scan_duplicates` call, as Rust does once the scan is over. */
let finishScan: () => void = () => {};

beforeEach(() => {
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  send = null;
  invoke.mockReset();
  invoke.mockImplementation(async (command: string) => {
    switch (command) {
      case 'choose_duplicate_folders':
        return { kind: 'chosen', names: ['Photos', 'Backup'], skipped: 1, version: 7 };
      case 'scan_duplicates':
        return new Promise<void>((resolve) => {
          finishScan = resolve;
        });
      case 'recycle_duplicates':
        return ['recycled', 'noRecycleBin'];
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

const button = (name: string) =>
  [...container.querySelectorAll('button')].find((item) => item.textContent === name)!;
const statuses = () => [...container.querySelectorAll('[role="status"]')].map((item) => item.textContent);
const boxes = () => [...container.querySelectorAll<HTMLInputElement>('.duplicate-groups input[type="checkbox"]')];
const ticked = () => boxes().map((box) => box.checked);

async function click(target: string | HTMLElement) {
  await act(async () => (typeof target === 'string' ? button(target) : target).click());
}

function emit(...updates: ScanUpdate[]) {
  act(() => {
    for (const update of updates) send!(update);
  });
}

async function scanned(groups = GROUPS, skipped = NOTHING_SKIPPED) {
  act(() => root.render(<DuplicatesPanel desktop />));
  await click('Choose folders');
  await click('Find duplicates');
  emit({ kind: 'listing', files: 40 }, { kind: 'comparing', files: 40, toCompare: 5, totalBytes: 8192 });
  emit({ kind: 'done', groups, skipped });
  await act(async () => finishScan());
}

test('chosen folders are named, and those left out are counted', async () => {
  act(() => root.render(<DuplicatesPanel desktop />));
  assert.isTrue(button('Find duplicates').disabled);
  await click('Choose folders');
  assert.include(
    statuses()[0],
    '2 folders chosen: Photos, Backup. 1 folder was left out: it is not on a local drive, is reached through a link, or is a system folder.',
  );
  assert.isFalse(button('Find duplicates').disabled);
});

test('a scan shows its progress, can be stopped, and moves nothing', async () => {
  act(() => root.render(<DuplicatesPanel desktop />));
  await click('Choose folders');
  await click('Find duplicates');
  const scan = invoke.mock.calls.find(([command]) => command === 'scan_duplicates')![1];
  assert.strictEqual(scan.version, 7);
  emit({ kind: 'listing', files: 1200 });
  assert.include(container.textContent, 'Listed 1,200 files…');
  emit({ kind: 'comparing', files: 1200, toCompare: 4, totalBytes: 4 * 1024 * 1024 }, { kind: 'progress', doneBytes: 1024 * 1024 });
  assert.include(container.textContent, 'Reading 4 files that share their size with another: 1.0 MB of 4.0 MB.');
  await click('Stop');
  assert.deepEqual(invoke.mock.calls.at(-1), ['cancel_duplicates', { run: scan.run }]);
  emit({ kind: 'cancelled' });
  await act(async () => finishScan());
  assert.include(statuses(), 'Stopped. Nothing was moved.');
  assert.isUndefined(invoke.mock.calls.find(([command]) => command === 'recycle_duplicates'));
});

test('groups are shown with nothing ticked, and notes say what was left out', async () => {
  await scanned(GROUPS, { ...NOTHING_SKIPPED, onlineOnly: 3, hardLinks: 1 });
  assert.include(statuses(), 'Found 2 files with copies. Up to 5 KB can be freed.');
  assert.deepEqual(
    [...container.querySelectorAll('.duplicates-notes li')].map((item) => item.textContent),
    [
      '3 OneDrive items that are only online were skipped, not downloaded.',
      '1 more hard link to a file was counted as the same file.',
    ],
  );
  assert.deepEqual(
    [...container.querySelectorAll('legend')].map((item) => item.textContent),
    ['2 KB · 3 copies', '1 KB · 2 copies'],
  );
  assert.deepEqual(ticked(), [false, false, false, false, false]);
  assert.isTrue(button('Move 0 copies to the Recycle Bin').disabled);
  assert.include(container.textContent, 'Date unknown');
});

test('keep-helpers tick every copy but the newest, the oldest or the shortest path', async () => {
  await scanned();
  await click('Keep newest');
  assert.deepEqual(ticked(), [true, false, true, true, false]);
  await click('Keep oldest');
  assert.deepEqual(ticked(), [true, true, false, true, false]);
  await click('Keep shortest path');
  assert.deepEqual(ticked(), [false, true, true, true, false]);
});

test('the last copy of a file left unticked cannot be ticked', async () => {
  await scanned();
  await click('Keep newest');
  // The second group's kept copy is its only one left unticked.
  assert.isTrue(boxes()[4].disabled);
  await click(boxes()[3]);
  assert.deepEqual(ticked(), [true, false, true, false, false]);
  assert.isFalse(boxes()[4].disabled);
});

test('copies move only after confirming, and each says what happened', async () => {
  await scanned();
  await click(boxes()[2]);
  await click(boxes()[4]);
  await click('Move 2 copies to the Recycle Bin');
  assert.isUndefined(invoke.mock.calls.find(([command]) => command === 'recycle_duplicates'));
  assert.include(
    container.textContent,
    'Move 2 copies (3 KB) to the Recycle Bin? They can be restored from there. Every file keeps at least one copy where it is.',
  );
  assert.strictEqual(document.activeElement, button('Move to the Recycle Bin'));
  // Cancel moves nothing.
  await click('Cancel');
  assert.notInclude(container.textContent, 'They can be restored from there.');
  assert.isUndefined(invoke.mock.calls.find(([command]) => command === 'recycle_duplicates'));

  await click('Move 2 copies to the Recycle Bin');
  await click('Move to the Recycle Bin');
  const scan = invoke.mock.calls.find(([command]) => command === 'scan_duplicates')![1];
  assert.deepEqual(invoke.mock.calls.at(-1), [
    'recycle_duplicates',
    {
      run: scan.run,
      files: [
        { group: 0, file: 2 },
        { group: 1, file: 1 },
      ],
    },
  ]);
  assert.include(statuses(), 'Moved 1 copy to the Recycle Bin. 1 was left in place.');
  assert.include(container.textContent, 'Moved to the Recycle Bin');
  assert.include(container.textContent, 'Left in place: its drive has no Recycle Bin, and nothing is deleted permanently');
  // The moved copy has no box any more; the one left in place can be ticked again.
  assert.strictEqual(boxes().length, 4);
  assert.deepEqual(ticked(), [false, false, false, false]);
  assert.strictEqual(document.activeElement, container.querySelectorAll('[role="status"]')[2]);
});

test('the chosen folders and the move summary follow a change of language', async () => {
  const page = (locale: Locale) => (
    <I18nProvider locale={locale}>
      <DuplicatesPanel desktop />
    </I18nProvider>
  );
  act(() => root.render(page('en')));
  await click('Choose folders');
  await click('Find duplicates');
  emit({ kind: 'done', groups: GROUPS, skipped: NOTHING_SKIPPED });
  await act(async () => finishScan());
  await click(boxes()[2]);
  await click(boxes()[4]);
  await click('Move 2 copies to the Recycle Bin');
  await click('Move to the Recycle Bin');
  assert.include(statuses(), 'Moved 1 copy to the Recycle Bin. 1 was left in place.');

  act(() => root.render(page('ar')));
  assert.include(
    statuses(),
    `اختير مجلدان: ${isolate('Photos')}، ${isolate('Backup')}. استُبعد مجلد واحد: ليس على قرص محلي، أو يُوصل إليه عبر رابط، أو هو مجلد نظام.`,
  );
  assert.include(statuses(), 'نُقلت نسخة واحدة إلى سلة المحذوفات. بقيت نسخة واحدة في مكانها.');
});

test('the summary says when a file that is not a copy needs restoring from the Recycle Bin', async () => {
  await scanned();
  invoke.mockImplementation(async (command: string) =>
    command === 'recycle_duplicates' ? ['putBackFailed', 'unchecked'] : undefined,
  );
  await click(boxes()[2]);
  await click(boxes()[4]);
  await click('Move 2 copies to the Recycle Bin');
  await click('Move to the Recycle Bin');
  const summary = 'Moved 1 copy to the Recycle Bin. 1 file that is not a copy went there too and needs restoring.';
  assert.include(statuses(), summary);
  assert.strictEqual(document.activeElement?.textContent, summary);
});

test('a refusal from Rust is shown and nothing is marked moved', async () => {
  await scanned();
  invoke.mockImplementation(async (command: string) => {
    if (command === 'recycle_duplicates') throw 'Keep at least one copy in each group.';
    return undefined;
  });
  await click(boxes()[0]);
  await click('Move 1 copy to the Recycle Bin');
  await click('Move to the Recycle Bin');
  assert.include(statuses(), 'Keep at least one copy in each group.');
  assert.strictEqual(boxes().length, 5);
});

test('a scan that finds nothing says so', async () => {
  await scanned([]);
  assert.include(statuses(), 'No files with the same content were found.');
  assert.isNull(container.querySelector('.duplicate-groups'));
});
