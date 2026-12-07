/** Split page model (#31): the parts typed in, checked as Rust checks them, and how each
 * part's cut reads while it runs. A PDF's page ranges (#26) are read in `ranges.ts` and run
 * as parts with no times. */
import { clock, endingText, type AudioPreset, type CutPart } from '../convert/job';
import { type Message, say, type Translate } from '../i18n/i18n';
import type { FileDetail } from '../convert/inspection';
import type { Row } from '../convert/queue';

/** At most this many parts are cut at once, as Rust allows. */
export const MAX_PARTS = 20;
/** The shortest part Rust cuts, in milliseconds. */
export const MIN_PART_MS = 100;

/** The audio formats an accurate cut can make. M4A original quality copies the audio, so it
 * cannot cut accurately. */
export const ACCURATE_PRESETS: { value: AudioPreset; label: string }[] = [
  { value: 'mp3', label: 'MP3' },
  { value: 'mp3Small', label: 'MP3, smaller' },
  { value: 'm4aSmall', label: 'M4A, 128 kbit/s' },
];

/** A part as typed: its start and end as text. */
export interface Draft {
  start: string;
  end: string;
}

const TIME = /^(?:(?:(\d+):)?(\d+):)?(\d+)(?:\.(\d{1,3}))?$/;

/**
 * A time typed as seconds (`90`, `5.25`), `m:ss` (`1:05`, `1:05.5`) or `h:mm:ss`, in
 * milliseconds; `null` when it is not one. Seconds after a colon, and minutes after an hour,
 * must be under 60. At most three decimals.
 */
export function parseTime(text: string): number | null {
  const match = TIME.exec(text.trim());
  if (!match) return null;
  const [, hours, minutes, seconds, fraction] = match;
  const s = Number(seconds);
  const m = minutes === undefined ? 0 : Number(minutes);
  if (minutes !== undefined && s >= 60) return null;
  if (hours !== undefined && m >= 60) return null;
  const ms = fraction === undefined ? 0 : Number(fraction.padEnd(3, '0'));
  const total = ((Number(hours ?? 0) * 60 + m) * 60 + s) * 1000 + ms;
  return Number.isSafeInteger(total) ? total : null;
}

/** The file's length in milliseconds, rounded up as Rust rounds it; `null` when unknown. */
export function lengthMs(detail: FileDetail | undefined): number | null {
  if (!detail || !('summary' in detail)) return null;
  const seconds = detail.summary.durationSeconds;
  return seconds !== null && Number.isFinite(seconds) && seconds > 0 ? Math.ceil(seconds * 1000) : null;
}

/** Why the file cannot be split as asked, or `null` when it can. */
export function splitBlocker(detail: FileDetail | undefined, accurate: boolean): string | Message | null {
  if (!detail) return 'Wait until this file has been read.';
  if ('error' in detail) return detail.error;
  if ('image' in detail) return 'This is an image. Choose an audio or video file to split.';
  // A PDF is split by its pages, which are checked on their own.
  if ('pdf' in detail) return null;
  if (lengthMs(detail) === null) return 'Convertit cannot tell how long this file is, so it cannot be split.';
  if (accurate && detail.summary.audio.length === 0) {
    return 'This file has no audio track to cut accurately. Choose a fast cut.';
  }
  return null;
}

/**
 * The parts to cut, or why not: the first problem found, naming its part when there are
 * several. Mirrors Rust's checks, which run again before anything is cut.
 */
export function checkDrafts(drafts: readonly Draft[], length: number | null): CutPart[] | string {
  if (drafts.length === 0) return 'Add at least one part to cut.';
  if (drafts.length > MAX_PARTS) return `Cut at most ${MAX_PARTS} parts at a time.`;
  const parts: CutPart[] = [];
  for (const [at, draft] of drafts.entries()) {
    const which = drafts.length === 1 ? 'The part' : `Part ${at + 1}`;
    const startMs = parseTime(draft.start);
    const endMs = parseTime(draft.end);
    if (startMs === null) return `${which} needs a start such as 1:05 or 1:05.5.`;
    if (endMs === null) return `${which} needs an end such as 2:10 or 2:10.25.`;
    if (endMs <= startMs) return `${which} must end after it starts.`;
    if (endMs - startMs < MIN_PART_MS) return `${which} is shorter than 0.1 seconds.`;
    if (length !== null && endMs > length) {
      return `${which} goes past the end of the file, which is ${clock(length)} long.`;
    }
    const twin = parts.findIndex((part) => part.startMs === startMs && part.endMs === endMs);
    if (twin !== -1) return `Part ${at + 1} is the same as part ${twin + 1}.`;
    parts.push({ startMs, endMs });
  }
  return parts;
}

/** A part being cut: its times (`null` for a PDF's pages), how it is named on the page, its
 * batch row, and where a fast cut really starts and ends, once known. */
export interface PartRow {
  part: CutPart | null;
  label: string;
  row: Row;
  cutAt: CutPart | null;
}

/** Such as "0:02.5 to 0:04.5". */
export function rangeText(part: CutPart): string {
  return `${clock(part.startMs)} to ${clock(part.endMs)}`;
}

/** A part's status, such as "Cutting: 42%" or "Saved talk 0m02s-0m04.5s.mp4. It runs from 0:02 to 0:04.55." */
export function partStatus({ part, row, cutAt }: PartRow, t: Translate): string {
  const { state } = row;
  switch (state.stage) {
    case 'waiting':
      return 'Waiting';
    case 'skipped':
      return `Skipped: ${say(state.reason, t)}`;
    case 'starting':
      return 'Reading…';
    case 'converting':
      if (!part) return 'Copying the pages…';
      return state.fraction === null ? 'Cutting…' : `Cutting: ${Math.round(state.fraction * 100)}%`;
    case 'validating':
      return part ? 'Checking the part…' : 'Checking the new PDF…';
    case 'ended': {
      // A part says Cancelled, not Conversion cancelled. Split's own text moves to the catalogue later.
      const { ending } = state;
      if (ending.kind === 'cancelled') {
        return ending.cleaned ? 'Cancelled. No output was kept.' : 'Cancelled, but a temporary file could not be removed.';
      }
      if (!state.ok || !state.saved) return endingText(ending, t);
      const moved = part && cutAt && (cutAt.startMs !== part.startMs || cutAt.endMs !== part.endMs);
      return moved ? `Saved ${state.saved}. It runs from ${rangeText(cutAt)}.` : `Saved ${state.saved}.`;
    }
    default:
      return '';
  }
}

/** The status line for the parts being cut: progress, then what happened. */
export function splitStatus(rows: readonly PartRow[], done: boolean): string {
  const ended = rows.filter(({ row }) => row.outcome !== null);
  const count = (outcome: Row['outcome']) => ended.filter(({ row }) => row.outcome === outcome).length;
  const parts = rows.length === 1 ? '1 part' : `${rows.length} parts`;
  const doing = rows[0]?.part === null ? 'Copying' : 'Cutting';
  if (!done) return `${doing} ${parts}: ${ended.length} done.`;
  const said = [`${count('converted')} saved`];
  if (count('failed')) said.push(`${count('failed')} failed`);
  if (count('cancelled')) said.push(`${count('cancelled')} cancelled`);
  return `Done: ${said.join(', ')}.`;
}

/** A fast cut starts at the keyframe at or before the start, which can be seconds earlier. */
export const FAST_HINT =
  'Copies the audio and video without re-encoding, so it is quick and keeps the quality. A part may start earlier than asked, and video may end a few frames later; each part says where it really runs.';
export const ACCURATE_HINT = 'Starts and ends where asked, and keeps only the audio, re-encoded to the format chosen.';
