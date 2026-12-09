/** Split page model (#31): the parts typed in, checked as Rust checks them, and how each
 * part's cut reads while it runs. A PDF's page ranges (#26) are read in `ranges.ts` and run
 * as parts with no times. */
import { clock, endingText, presetLabel, type AudioPreset, type CutPart } from '../convert/job';
import { type Message, say, type Translate } from '../i18n/i18n';
import type { FileDetail } from '../convert/inspection';
import type { Row } from '../convert/queue';
import { keepsType } from '../merge/model';

/** At most this many parts are cut at once, as Rust allows. */
export const MAX_PARTS = 20;
/** The shortest part Rust cuts, in milliseconds. */
export const MIN_PART_MS = 100;

/** The audio formats an accurate cut can make, in the language of `t`. M4A original quality
 * copies the audio, so it cannot cut accurately. */
export function accuratePresets(t: Translate): { value: AudioPreset; label: string }[] {
  return (['mp3', 'mp3Small', 'm4aSmall'] as const).map((value) => ({ value, label: presetLabel(value, t) }));
}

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

/** Why the file named `name` cannot be split as asked, or `null` when it can. */
export function splitBlocker(
  detail: FileDetail | undefined,
  accurate: boolean,
  name: string,
): string | Message | null {
  if (!detail) return { key: 'split.notRead' };
  if ('error' in detail) return detail.error;
  if ('image' in detail) return { key: 'split.image' };
  // A PDF is split by its pages, which are checked on their own.
  if ('pdf' in detail) return null;
  if (lengthMs(detail) === null) return { key: 'split.noLength' };
  const silent = detail.summary.audio.length === 0;
  // A fast cut keeps the file's type, and Rust writes only MP4, M4A and WAV; an accurate
  // cut keeps only the audio. A file of another type with no audio has neither.
  if (!keepsType(name) && silent) return { key: 'split.cannotCut' };
  if (!accurate && !keepsType(name)) return { key: 'split.fastType' };
  if (accurate && silent) return { key: 'split.noAudio' };
  return null;
}

/**
 * The parts to cut, or why not: the first problem found, naming its part when there are
 * several. Mirrors Rust's checks, which run again before anything is cut.
 */
export function checkDrafts(drafts: readonly Draft[], length: number | null): CutPart[] | Message {
  if (drafts.length === 0) return { key: 'split.addOne' };
  if (drafts.length > MAX_PARTS) return { key: 'split.tooMany', params: { count: MAX_PARTS } };
  const parts: CutPart[] = [];
  for (const [at, draft] of drafts.entries()) {
    // One part is "the part"; among several, each is named by its number.
    const problem = (
      key: 'needsStart' | 'needsEnd' | 'backwards' | 'tooShort' | 'pastEnd',
      params: Record<string, string> = {},
    ): Message =>
      drafts.length === 1
        ? { key: `split.${key}`, params }
        : { key: `split.${key}Numbered`, params: { ...params, number: at + 1 } };
    const startMs = parseTime(draft.start);
    const endMs = parseTime(draft.end);
    if (startMs === null) return problem('needsStart');
    if (endMs === null) return problem('needsEnd');
    if (endMs <= startMs) return problem('backwards');
    if (endMs - startMs < MIN_PART_MS) return problem('tooShort');
    if (length !== null && endMs > length) return problem('pastEnd', { length: clock(length) });
    const twin = parts.findIndex((part) => part.startMs === startMs && part.endMs === endMs);
    if (twin !== -1) return { key: 'split.same', params: { number: at + 1, other: twin + 1 } };
    parts.push({ startMs, endMs });
  }
  return parts;
}

/** A part being cut: its times (`null` for a PDF's pages), how it is named on the page, its
 * batch row, and where a fast cut really starts and ends, once known. */
export interface PartRow {
  part: CutPart | null;
  /** Written in the language shown. */
  label: Message;
  row: Row;
  cutAt: CutPart | null;
}

/** Such as "0:02.5 to 0:04.5". */
export function rangeText(part: CutPart): Message {
  return { key: 'split.range', params: { start: clock(part.startMs), end: clock(part.endMs) } };
}

/** A part's status, such as "Cutting: 42%" or "Saved talk 0m02s-0m04.5s.mp4. It runs from 0:02 to 0:04.55." */
export function partStatus({ part, row, cutAt }: PartRow, t: Translate): string {
  const { state } = row;
  switch (state.stage) {
    case 'waiting':
      return t('queue.waiting');
    case 'skipped':
      return t('queue.skipped', { reason: say(state.reason, t) });
    case 'starting':
      return t('queue.reading');
    case 'converting':
      if (!part) return t('split.copying');
      return state.fraction === null
        ? t('split.cutting')
        : t('split.cuttingPercent', { percent: Math.round(state.fraction * 100) });
    case 'validating':
      return t(part ? 'split.checkingPart' : 'split.checkingPdf');
    case 'ended': {
      // A part says Cancelled, not Conversion cancelled.
      const { ending } = state;
      if (ending.kind === 'cancelled') return t(ending.cleaned ? 'split.cancelled' : 'split.cancelledNotCleaned');
      if (!state.ok || !state.saved) return endingText(ending, t);
      const moved = part && cutAt && (cutAt.startMs !== part.startMs || cutAt.endMs !== part.endMs);
      return moved
        ? t('split.savedRuns', { name: state.saved, range: say(rangeText(cutAt), t) })
        : t('split.saved', { name: state.saved });
    }
    default:
      return '';
  }
}

/** The status line for the parts being cut: progress, then what happened. */
export function splitStatus(rows: readonly PartRow[], done: boolean, t: Translate): string {
  const ended = rows.filter(({ row }) => row.outcome !== null);
  const count = (outcome: Row['outcome']) => ended.filter(({ row }) => row.outcome === outcome).length;
  if (!done) {
    return t(rows[0]?.part === null ? 'split.copyingParts' : 'split.cuttingParts', {
      count: rows.length,
      done: ended.length,
    });
  }
  const said = [t('split.savedCount', { count: count('converted') })];
  if (count('failed')) said.push(t('queue.failed', { count: count('failed') }));
  if (count('cancelled')) said.push(t('queue.cancelled', { count: count('cancelled') }));
  return t('queue.done', { parts: said.join(t('queue.separator')) });
}
