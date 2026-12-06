/** Batch queue model (#19): one row per chosen file, and how a batch reads on the page. */
import { blocker, type ConvertEvent, type JobState, type Preset, advance, runningText } from './job';
import type { FileDetail } from './inspection';

/** Sent by Rust during a batch: each item's events, then one summary. */
export type BatchEvent =
  | { kind: 'item'; item: number; event: ConvertEvent }
  | { kind: 'done'; succeeded: number; failed: number; cancelled: number; skipped?: number };

/** How an item ended. `kept`: Rust left the file as it is on purpose, and made nothing. */
export type Outcome = 'converted' | 'failed' | 'cancelled' | 'kept';

export type RowState = { stage: 'waiting' } | { stage: 'skipped'; reason: string } | JobState;

export interface Row {
  name: string;
  /** The row's place in the batch Rust runs; `null` for a skipped file. */
  item: number | null;
  state: RowState;
  outcome: Outcome | null;
}

/** What the page sends Rust for one file. */
export interface BatchItem {
  index: number;
  track: number | null;
}

/**
 * The batch for the chosen files: every file gets a row, and those that can be converted
 * become items, in order. `trackOf` gives the audio track to use for a file.
 */
export function planBatch(
  names: string[],
  detailOf: (index: number) => FileDetail | undefined,
  preset: Preset,
  trackOf: (index: number) => number | null,
): { rows: Row[]; items: BatchItem[] } {
  const rows: Row[] = [];
  const items: BatchItem[] = [];
  names.forEach((name, index) => {
    const track = trackOf(index);
    const reason = blocker(detailOf(index), preset, track);
    if (reason) {
      rows.push({ name, item: null, state: { stage: 'skipped', reason }, outcome: null });
    } else {
      rows.push({ name, item: items.length, state: { stage: 'waiting' }, outcome: null });
      items.push({ index, track });
    }
  });
  return { rows, items };
}

const OUTCOMES: Partial<Record<ConvertEvent['kind'], Outcome>> = {
  finished: 'converted',
  failed: 'failed',
  cancelled: 'cancelled',
  skipped: 'kept',
};

/** The row after one of its item's events. */
export function applyEvent(row: Row, event: ConvertEvent): Row {
  if (row.state.stage === 'skipped' || row.outcome) return row;
  const from: JobState =
    row.state.stage === 'waiting' ? { stage: 'starting', name: row.name, fraction: null } : row.state;
  return { ...row, state: advance(from, event), outcome: OUTCOMES[event.kind] ?? null };
}

export function isActive(row: Row): boolean {
  return row.state.stage !== 'skipped' && row.outcome === null;
}

/** A row's status, without its file name, such as "Converting: 42%". */
export function rowStatus(row: Row): string {
  const { state } = row;
  switch (state.stage) {
    case 'waiting':
      return 'Waiting';
    case 'skipped':
      return `Skipped: ${state.reason}`;
    case 'starting':
      return 'Reading…';
    case 'converting':
      return state.fraction === null ? 'Converting…' : `Converting: ${Math.round(state.fraction * 100)}%`;
    case 'validating':
      return 'Checking the result…';
    case 'ended':
      return state.message;
    default:
      return '';
  }
}

export interface Tally {
  converted: number;
  failed: number;
  cancelled: number;
  kept: number;
  skipped: number;
  /** Rows still waiting or running. */
  active: number;
}

export function tally(rows: Row[]): Tally {
  const counts: Tally = { converted: 0, failed: 0, cancelled: 0, kept: 0, skipped: 0, active: 0 };
  for (const row of rows) {
    if (row.state.stage === 'skipped') counts.skipped += 1;
    else if (row.outcome) counts[row.outcome] += 1;
    else counts.active += 1;
  }
  return counts;
}

function plural(count: number, one: string, many = `${one}s`) {
  return `${count} ${count === 1 ? one : many}`;
}

/** The batch's status line: progress while it runs, then what happened. */
export function batchStatus(rows: Row[], done: boolean): string {
  // One file reads as before: its own progress and ending.
  if (rows.length === 1 && rows[0].state.stage !== 'skipped') {
    const [{ name, state }] = rows;
    if (state.stage === 'ended') return state.message;
    if (state.stage === 'waiting' || state.stage === 'idle') return runningText({ stage: 'starting', name, fraction: null });
    return runningText(state);
  }
  const counts = tally(rows);
  const items = rows.length - counts.skipped;
  if (!done) {
    const finished = items - counts.active;
    return `Converting ${plural(items, 'file')}: ${finished} done.`;
  }
  const parts = [`${counts.converted} converted`];
  if (counts.failed) parts.push(`${counts.failed} failed`);
  if (counts.cancelled) parts.push(`${counts.cancelled} cancelled`);
  if (counts.kept) parts.push(`${counts.kept} left as ${counts.kept === 1 ? 'it was' : 'they were'}`);
  if (counts.skipped) parts.push(`${counts.skipped} skipped`);
  return `Done: ${parts.join(', ')}.`;
}
