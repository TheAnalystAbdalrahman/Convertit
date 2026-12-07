/** Pages page model (#128): what a change to a PDF's pages makes, checked as Rust's
 * `pdf_edit` checks it, and how a running change reads. Rust checks the pages again before
 * it writes anything. */
import type { ConvertEvent } from '../convert/job';
import { isBlank, MAX_PAGES_TEXT, readPages, trim } from '../merge/pages';

export type PageAction = 'rotate' | 'delete' | 'extract';
/** A clockwise turn in degrees; 270 turns a quarter counterclockwise. */
export type Turn = 90 | 180 | 270;
/** What Rust is asked to do, as its `PageEdit` reads it. */
export type PageEdit = { rotate: Turn } | 'delete' | 'extract';

export const ACTIONS: { value: PageAction; label: string; button: string; hint: string }[] = [
  {
    value: 'rotate',
    label: 'Rotate',
    button: 'Rotate pages',
    hint: 'Turns the chosen pages. Leave Pages blank to turn every page.',
  },
  {
    value: 'delete',
    label: 'Delete pages',
    button: 'Delete pages',
    hint: 'Leaves the chosen pages out of the new PDF.',
  },
  {
    value: 'extract',
    label: 'Extract pages',
    button: 'Extract pages',
    hint: 'Copies the chosen pages into a new PDF, in the order typed. A page may be typed more than once.',
  },
];

export const TURNS: { value: Turn; label: string }[] = [
  { value: 90, label: '90° clockwise' },
  { value: 180, label: '180°' },
  { value: 270, label: '90° counterclockwise' },
];

export function editOf(action: PageAction, turn: Turn): PageEdit {
  return action === 'rotate' ? { rotate: turn } : action;
}

/** How many different pages `text` picks; `text` must already have been read as valid. */
function distinctPages(text: string): number {
  const spans = text.split(',').map((part) => {
    const dash = part.indexOf('-');
    const ends = (dash === -1 ? [part] : [part.slice(0, dash), part.slice(dash + 1)]).map((end) =>
      Number(trim(end)),
    );
    const [first, last = first] = ends;
    return [Math.min(first, last), Math.max(first, last)];
  });
  spans.sort((a, b) => a[0] - b[0]);
  let count = 0;
  let next = 1;
  for (const [first, last] of spans) {
    const from = Math.max(first, next);
    if (last >= from) count += last - from + 1;
    next = Math.max(next, last + 1);
  }
  return count;
}

/** How many pages the new PDF will hold, or why the pages typed cannot be used. */
export function planPages(action: PageAction, text: string, pages: number): { pages: number } | { error: string } {
  // In Rust's order: a list too long, blank pages to delete or extract, a PDF with no pages,
  // then the pages themselves.
  if (new TextEncoder().encode(text).length > MAX_PAGES_TEXT) return { error: 'This page list is too long.' };
  if (action !== 'rotate' && isBlank(text)) return { error: `Type the pages to ${action}.` };
  if (pages === 0) return { error: 'This PDF has no pages.' };
  const read = readPages(text, pages);
  if ('error' in read) return read;
  if (action === 'rotate') return { pages };
  if (action === 'extract') return { pages: read.count };
  const left = pages - distinctPages(text);
  return left === 0 ? { error: 'A PDF needs at least one page, so not every page can be deleted.' } : { pages: left };
}

/** Longest file-name component NTFS accepts, in UTF-16 code units, less the 8 Rust keeps
 * for anything its output planner adds, as in Rust's `named_part`. */
const NAME_BUDGET = 255 - 8;

/** The new PDF's name as Rust gives it, unless a file of that name is already there: a
 * long stem is shortened so the name fits, and dots and spaces that would end it go. */
export function outputName(name: string, action: PageAction): string {
  // Rust's `file_stem`: a leading dot does not start an extension.
  const dot = name.lastIndexOf('.');
  const stem = dot > 0 ? name.slice(0, dot) : name;
  const label = action === 'rotate' ? 'rotated' : action === 'delete' ? 'pages deleted' : 'pages extracted';
  const tail = ` ${label}.pdf`;
  let kept = '';
  for (const char of stem) {
    if (kept.length + char.length > NAME_BUDGET - tail.length) break;
    kept += char;
  }
  return `${kept.replace(/[. ]+$/, '')}${tail}`;
}

export type PagesState =
  | { stage: 'idle' }
  | { stage: 'running'; step: 'reading' | 'writing' | 'checking' }
  | { stage: 'ended'; ok: boolean; message: string; saved: string | null };

/** The state after `event`. Rust sends updates, then exactly one ending. */
export function pagesAdvance(state: PagesState, event: ConvertEvent): PagesState {
  if (state.stage !== 'running') return state;
  switch (event.kind) {
    case 'cutting':
      return { stage: 'running', step: 'writing' };
    case 'validating':
      return { stage: 'running', step: 'checking' };
    case 'finished':
      return { stage: 'ended', ok: true, saved: event.name, message: `Saved ${event.name} next to the original.` };
    case 'cancelled':
      return {
        stage: 'ended',
        ok: false,
        saved: null,
        message: event.cleaned ? 'Cancelled. No new PDF was kept.' : 'Cancelled, but a temporary file could not be removed.',
      };
    case 'failed':
    // A change to pages never ends this way; read as a failure if it did.
    case 'skipped':
      return {
        stage: 'ended',
        ok: false,
        saved: null,
        message: event.cleaned ? event.message : `${event.message} A temporary file could not be removed.`,
      };
    default:
      // Updates only other jobs send.
      return state;
  }
}

/** The status line: what is happening, then how it ended. */
export function pagesText(state: PagesState): string {
  switch (state.stage) {
    case 'idle':
      return '';
    case 'running':
      return state.step === 'reading'
        ? 'Reading the PDF…'
        : state.step === 'writing'
          ? 'Writing the new PDF…'
          : 'Checking the new PDF…';
    case 'ended':
      return state.message;
  }
}
