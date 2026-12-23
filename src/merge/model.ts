/** Merge page model: the order files are joined in, and how a running merge reads. */
import type { FileDetail, PdfSummary } from '../convert/inspection';
import type { ConvertEvent } from '../convert/job';
import { type Message, say, type Translate } from '../i18n/i18n';

/** The media types Convertit writes for a merge or a fast cut, as Rust's `media_join::muxer`. */
const KEPT_TYPES = ['mp4', 'm4a', 'wav'];

/** Whether a merge or a fast cut can keep the type of the file named `name`. */
export function keepsType(name: string): boolean {
  const dot = name.lastIndexOf('.');
  return dot > 0 && KEPT_TYPES.includes(name.slice(dot + 1).toLowerCase());
}

export type MergeState =
  | { stage: 'idle' }
  | { stage: 'running'; step: 'reading' | 'merging' | 'checking'; fraction: number | null }
  // The ending is Rust's words or a message, written in the language shown.
  // `sizes`: what the photos took and what the PDF made from them takes, when Rust read both.
  | {
      stage: 'ended';
      ok: boolean;
      message: string | Message;
      saved: string | null;
      sizes?: { before: number; after: number };
    };

/** The size limits offered for a PDF made from photos, in bytes, as Rust's
 * `photo_pdf::MIN_LIMIT` to `MAX_LIMIT` allow. Decimal units, as upload forms count them. */
export const PHOTO_LIMITS = [500_000, 1_000_000, 2_000_000, 5_000_000, 10_000_000, 25_000_000] as const;
export const DEFAULT_PHOTO_LIMIT = 1_000_000;

/** A size limit as it is offered: "500 KB", "1 MB". Units are written the same in every language,
 * as `sizeText` writes them. */
export function limitText(bytes: number): string {
  const units = ['KB', 'MB'];
  const mega = bytes >= 1_000_000;
  return `${bytes / (mega ? 1_000_000 : 1000)} ${units[mega ? 1 : 0]}`;
}

/** Every chosen file, in the order chosen. */
export function initialOrder(count: number): number[] {
  return Array.from({ length: count }, (_, index) => index);
}

/** `order` with the file at `from` moved to `to`; unchanged when either is out of range. */
export function move(order: readonly number[], from: number, to: number): number[] {
  if (from === to || from < 0 || to < 0 || from >= order.length || to >= order.length) return [...order];
  const next = [...order];
  const [item] = next.splice(from, 1);
  next.splice(to, 0, item);
  return next;
}

/** `order` without the file at `at`. */
export function leaveOut(order: readonly number[], at: number): number[] {
  return order.filter((_, index) => index !== at);
}

/**
 * What the files about to be merged are: PDFs; photos, which become one PDF; media; or a
 * mix, which cannot be merged (`photos`: a mix of photos and media, with no PDF in it).
 * Files not read yet, or that could not be read, do not decide it. The pages of PDFs are
 * counted only once every file has been read as a PDF; otherwise `pages` is null.
 */
export function mergeKind(
  details: readonly (FileDetail | undefined)[],
):
  | { kind: 'pdf'; pages: number | null }
  | { kind: 'photos' }
  | { kind: 'media' }
  | { kind: 'mixed'; photos: boolean }
  | null {
  const read = details.filter(
    (detail): detail is Exclude<FileDetail, { error: unknown }> => detail !== undefined && !('error' in detail),
  );
  if (read.length === 0) return null;
  const pdfs = read.filter((detail): detail is { pdf: PdfSummary } => 'pdf' in detail);
  const photos = read.filter((detail) => 'image' in detail).length;
  if (pdfs.length === 0) {
    if (photos === 0) return { kind: 'media' };
    return photos === read.length ? { kind: 'photos' } : { kind: 'mixed', photos: true };
  }
  if (pdfs.length < read.length) return { kind: 'mixed', photos: false };
  if (pdfs.length < details.length) return { kind: 'pdf', pages: null };
  return { kind: 'pdf', pages: pdfs.reduce((total, detail) => total + detail.pdf.pages, 0) };
}

/** The merge state after `event`. Rust sends updates, then exactly one ending. */
export function mergeAdvance(state: MergeState, event: ConvertEvent): MergeState {
  if (state.stage !== 'running') return state;
  switch (event.kind) {
    case 'started':
    case 'cutting':
    case 'cutAt':
    case 'optimizing':
      // A merge never reports these.
      return state;
    case 'merging':
      return { stage: 'running', step: 'merging', fraction: null };
    case 'progress':
      return { stage: 'running', step: 'merging', fraction: event.fraction };
    case 'validating':
      return { stage: 'running', step: 'checking', fraction: 1 };
    case 'finished':
      return {
        stage: 'ended',
        ok: true,
        saved: event.name,
        message: { key: 'merge.saved', params: { name: event.name } },
        ...(event.sizes && { sizes: event.sizes }),
      };
    case 'cancelled':
      return {
        stage: 'ended',
        ok: false,
        saved: null,
        message: { key: event.cleaned ? 'merge.cancelled' : 'merge.cancelledNotCleaned' },
      };
    case 'failed':
    // A merge never ends this way; read as a failure if it did.
    case 'skipped':
      return {
        stage: 'ended',
        ok: false,
        saved: null,
        message: event.cleaned
          ? event.message
          : { key: 'merge.failedNotCleaned', params: { message: event.message } },
      };
  }
}

/** Status text for a running merge, such as "Merging: 42%". */
export function mergeText(state: MergeState, t: Translate): string {
  if (state.stage !== 'running') return state.stage === 'ended' ? say(state.message, t) : '';
  switch (state.step) {
    case 'reading':
      return t('merge.reading');
    case 'merging':
      return state.fraction === null
        ? t('merge.mergingNow')
        : t('merge.mergingPercent', { percent: Math.round(state.fraction * 100) });
    case 'checking':
      return t('merge.checking');
  }
}
