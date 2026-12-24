// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, assert, beforeEach, test, vi } from 'vitest';
import { axeProblems } from '../testing/axe';
import { en } from '../i18n/en';
import { createI18n, type I18n } from '../i18n/i18n';
import { describeJob, type HistoryJob, type HistoryView } from './history';
import type { ConvertEvent } from './job';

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

// The language the component reads; a test may change it, as the Language box does.
let language: I18n = createI18n('en', en);
vi.mock('../i18n/i18n', async (original) => ({
  ...(await original<typeof import('../i18n/i18n')>()),
  useI18n: () => language,
}));

const { JobHistory } = await import('./JobHistory');
const { t } = createI18n('en', en);

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  invoke.mockReset();
  sent = null;
  language = createI18n('en', en);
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

const job = (fields: Partial<HistoryJob>): HistoryJob => ({
  id: 'a',
  name: 'clip.mp4',
  preset: 'mp3',
  also: 0,
  state: 'succeeded',
  updatedMs: 1,
  message: null,
  output: null,
  canRetry: false,
  ...fields,
});

const button = (label: string) =>
  [...container.querySelectorAll('button')].find((item) => item.textContent === label);
const status = () => container.querySelector('.job-status')?.textContent;
const rows = () => [...container.querySelectorAll('li')].map((item) => item.textContent);

/** Answers list_jobs with `view` and every other command with `other`. */
function answer(view: HistoryView, other: (command: string) => unknown = () => undefined) {
  invoke.mockImplementation(async (command: string) => (command === 'list_jobs' ? view : other(command)));
}

async function render(desktop = true, refresh = 0) {
  await act(async () => root.render(<JobHistory desktop={desktop} refresh={refresh} />));
}

test('the list shows each job with its outcome and the notice', async () => {
  answer({
    notice: 'An earlier job history could not be read, so it was set aside.',
    jobs: [
      job({ id: 'b', name: 'talk.mp4', state: 'failed', message: 'FFmpeg stopped.', canRetry: true }),
      job({ output: 'clip.mp3' }),
    ],
  });
  await render();
  assert.deepEqual(rows(), ['talk.mp4MP3 · Failed. FFmpeg stopped.Retry', 'clip.mp4MP3 · Converted to clip.mp3']);
  assert.include(container.textContent, 'set aside');
  assert.notOk(button('Clear finished')?.disabled);
});

test('an empty history says so and has nothing to clear', async () => {
  answer({ notice: null, jobs: [] });
  await render();
  assert.include(container.textContent, 'No conversions yet.');
  assert.ok(button('Clear finished')?.disabled);
});

test('the browser preview shows no history', async () => {
  await render(false);
  assert.strictEqual(container.textContent, '');
  assert.strictEqual(invoke.mock.calls.length, 0);
});

test('a retry runs with progress and Cancel, then reloads the list', async () => {
  answer(
    { notice: null, jobs: [job({ state: 'interrupted', canRetry: true })] },
    (command) => (command === 'retry_conversion' ? 4 : true),
  );
  await render();
  await act(async () => button('Retry')!.click());
  const call = invoke.mock.calls.find(([command]) => command === 'retry_conversion')!;
  assert.deepEqual(call[1], { record: 'a', channel: call[1].channel });
  assert.ok(button('Retry')?.disabled);
  assert.ok(button('Clear finished')?.disabled);
  act(() => sent!({ kind: 'progress', outSeconds: 2, fraction: 0.25, done: false }));
  assert.strictEqual(status(), 'Converting clip.mp4: 25%');

  await act(async () => button('Cancel')!.click());
  assert.deepEqual(invoke.mock.calls.at(-1), ['cancel_conversion', { job: 4 }]);
  const loads = invoke.mock.calls.filter(([command]) => command === 'list_jobs').length;
  await act(async () => sent!({ kind: 'cancelled', cleaned: true }));
  assert.strictEqual(status(), 'Conversion cancelled. No output was kept.');
  assert.strictEqual(invoke.mock.calls.filter(([command]) => command === 'list_jobs').length, loads + 1);
  assert.notOk(button('Retry')?.disabled);
});

test('a merge retried from the history reports merging, then its result', async () => {
  answer(
    { notice: null, jobs: [job({ preset: 'merge', also: 1, state: 'cancelled', canRetry: true })] },
    (command) => (command === 'retry_conversion' ? 5 : true),
  );
  await render();
  assert.deepEqual(rows(), ['clip.mp4Merge with 1 more file · CancelledRetry']);
  await act(async () => button('Retry')!.click());
  act(() => sent!({ kind: 'merging' }));
  assert.strictEqual(status(), 'Converting clip.mp4…');
  act(() => sent!({ kind: 'progress', outSeconds: 1, fraction: 0.5, done: false }));
  assert.strictEqual(status(), 'Converting clip.mp4: 50%');
  await act(async () => sent!({ kind: 'finished', name: 'clip joined.mp4' }));
  assert.strictEqual(status(), 'Saved clip joined.mp4 next to the original.');
});

test('a cut retried from the history reports cutting, then its result', async () => {
  const preset = { part: { startMs: 2_500, endMs: 4_500 }, cut: 'fast' as const };
  answer(
    { notice: null, jobs: [job({ preset, state: 'interrupted', output: null, canRetry: true })] },
    (command) => (command === 'retry_conversion' ? 6 : true),
  );
  await render();
  assert.deepEqual(rows(), ['clip.mp4Split 0:02.5 to 0:04.5, fast · InterruptedRetry']);
  await act(async () => button('Retry')!.click());
  act(() => sent!({ kind: 'cutting' }));
  act(() => sent!({ kind: 'progress', outSeconds: 1, fraction: 0.5, done: false }));
  assert.strictEqual(status(), 'Converting clip.mp4: 50%');
  act(() => sent!({ kind: 'validating' }));
  act(() => sent!({ kind: 'cutAt', startMs: 2_000, endMs: 4_550 }));
  await act(async () => sent!({ kind: 'finished', name: 'clip 0m02.5s-0m04.5s.mp4' }));
  assert.strictEqual(status(), 'Saved clip 0m02.5s-0m04.5s.mp4 next to the original.');
});

test('a retry Rust refuses shows its message', async () => {
  invoke.mockImplementation(async (command: string) => {
    if (command === 'list_jobs') return { notice: null, jobs: [job({ state: 'failed', canRetry: true })] };
    throw 'The original file has changed since this job was recorded.';
  });
  await render();
  await act(async () => button('Retry')!.click());
  assert.strictEqual(status(), 'The original file has changed since this job was recorded.');
});

test('a retry that fails to start without a message says so in the language shown', async () => {
  invoke.mockImplementation(async (command: string) => {
    if (command === 'list_jobs') return { notice: null, jobs: [job({ state: 'failed', canRetry: true })] };
    throw new Error('IPC closed');
  });
  await render();
  await act(async () => button('Retry')!.click());
  assert.strictEqual(status(), 'The conversion could not start.');
  const loads = invoke.mock.calls.filter(([command]) => command === 'list_jobs').length;
  // Another language, with its own words for the two fallbacks.
  language = createI18n('en', {
    history: { startFailed: 'Start failed (other language).', readFailed: 'Read failed (other language).' },
  });
  await render();
  assert.strictEqual(status(), 'Start failed (other language).');
  // Changing the language does not read the history again.
  assert.strictEqual(invoke.mock.calls.filter(([command]) => command === 'list_jobs').length, loads);
});

test('a history that cannot be read without a message says so in the language shown', async () => {
  invoke.mockRejectedValue(new Error('IPC closed'));
  await render();
  const alert = () => container.querySelector('[role="alert"]')?.textContent;
  assert.strictEqual(alert(), 'The job history could not be read.');
  language = createI18n('en', { history: { readFailed: 'Read failed (other language).' } });
  await render();
  assert.strictEqual(alert(), 'Read failed (other language).');
});

test('Clear finished clears and reloads, and a new ending reloads too', async () => {
  answer({ notice: null, jobs: [job({})] }, () => 1);
  await render();
  await act(async () => button('Clear finished')!.click());
  assert.ok(invoke.mock.calls.some(([command]) => command === 'clear_finished_jobs'));
  const loads = invoke.mock.calls.filter(([command]) => command === 'list_jobs').length;
  await render(true, 1);
  assert.strictEqual(invoke.mock.calls.filter(([command]) => command === 'list_jobs').length, loads + 1);
});

test('a Clear that fails keeps its message after the list reloads', async () => {
  invoke.mockImplementation(async (command: string) => {
    if (command === 'list_jobs') return { notice: null, jobs: [job({})] };
    throw 'The job history could not be saved (StorageFull).';
  });
  await render();
  await act(async () => button('Clear finished')!.click());
  assert.include(container.querySelector('[role="alert"]')?.textContent, 'could not be saved');
  assert.strictEqual(rows().length, 1);
});

test('a notice alone can be cleared', async () => {
  answer({ notice: 'An earlier job history could not be read, so it was set aside.', jobs: [] }, () => 0);
  await render();
  assert.notOk(button('Clear finished')?.disabled);
});

test('a history that cannot be read reports it', async () => {
  invoke.mockRejectedValue('Another Convertit window is converting files. Close it to convert here.');
  await render();
  assert.include(container.querySelector('[role="alert"]')?.textContent, 'Another Convertit window');
});

test('image jobs name their format and quality', () => {
  const picture = job({ name: 'photo.png', preset: { format: 'webp', quality: 'small' }, output: 'photo.webp' });
  assert.strictEqual(describeJob(picture, t), 'WebP, small size · Converted to photo.webp');
  assert.strictEqual(describeJob(job({ preset: 'mp3Small', state: 'failed', message: 'Damaged.' }), t), 'MP3, smaller · Failed. Damaged.');
  const merged = job({ preset: 'merge', also: 2, output: 'clip joined.mp4' });
  assert.strictEqual(describeJob(merged, t), 'Merge with 2 more files · Merged to clip joined.mp4');
  const photos = job({ name: '1.jpg', preset: { photosPdf: 1_000_000 }, also: 25, output: '1 joined.pdf' });
  assert.strictEqual(describeJob(photos, t), 'Photos to PDF, up to 1 MB · Saved to 1 joined.pdf');
  assert.strictEqual(
    describeJob(job({ preset: 'merge', also: 1, state: 'failed', output: null, message: 'Different sizes.' }), t),
    'Merge with 1 more file · Failed. Different sizes.',
  );
  const cut = job({
    preset: { part: { startMs: 0, endMs: 1_000 }, cut: { accurate: 'mp3' } },
    output: 'clip 0m00s-0m01s.mp3',
  });
  assert.strictEqual(describeJob(cut, t), 'Split 0:00 to 0:01, accurate, MP3 · Saved to clip 0m00s-0m01s.mp3');
  const pages = job({ name: 'report.pdf', preset: { pdfPages: { first: 2, last: 3 } }, output: 'report pages 2-3.pdf' });
  assert.strictEqual(describeJob(pages, t), 'Pages 2-3 · Saved to report pages 2-3.pdf');
  const rotated = job({ name: 'report.pdf', preset: { pdfEdit: { rotate: 90 } }, output: 'report rotated.pdf' });
  assert.strictEqual(describeJob(rotated, t), 'Rotate pages 90° · Saved to report rotated.pdf');
  const deleted = job({ name: 'report.pdf', preset: { pdfEdit: 'delete' }, output: 'report pages deleted.pdf' });
  assert.strictEqual(describeJob(deleted, t), 'Delete pages · Saved to report pages deleted.pdf');
  const cleaned = job({ name: 'photo.jpg', preset: { metadata: 'location' }, output: 'photo no location.jpg' });
  assert.strictEqual(describeJob(cleaned, t), 'Remove location · Saved to photo no location.jpg');
  const locked = job({
    name: 'report.pdf',
    preset: { pdfProtect: { print: true, copy: true, edit: true } },
    output: 'report protected.pdf',
  });
  assert.strictEqual(describeJob(locked, t), 'Protect with a password · Saved to report protected.pdf');
  const unlocked = job({ name: 'report protected.pdf', preset: 'pdfUnlock', output: 'report protected unlocked.pdf' });
  assert.strictEqual(
    describeJob(unlocked, t),
    'Remove the password · Saved to report protected unlocked.pdf',
  );
  const subtitles = job({ name: 'film.mkv', preset: { extractSubtitles: 2 }, output: 'film.ar.srt' });
  assert.strictEqual(describeJob(subtitles, t), 'Save subtitles as text · Saved to film.ar.srt');
});
