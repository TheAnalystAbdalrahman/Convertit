/** Compress page model (#22): which chosen files can be compressed, and how each result
 * reads. PDFs only so far: Rust rewrites them losslessly and keeps only a smaller copy. */
import type { FileDetail } from '../convert/inspection';
import type { Message, Translate } from '../i18n/i18n';
import { type Row, rowStatus } from '../convert/queue';

/** A file's size in bytes before and after, as Rust reports it for a finished file. */
export interface Sizes {
  before: number;
  after: number;
}

/** A size as Windows Explorer shows it, as Rust writes it: "512 KB", "12.5 MB", "1.2 GB". */
export function sizeText(bytes: number): string {
  const units = ['KB', 'MB', 'GB', 'TB'];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return value < 10 && unit > 0
    ? `${value.toFixed(1)} ${units[unit]}`
    : `${Math.round(Math.max(value, 1))} ${units[unit]}`;
}

/** Such as "1.2 MB to 900 KB, 27% smaller". */
export function savingText({ before, after }: Sizes, t: Translate): string {
  const percent = before > 0 ? Math.floor(((before - after) * 100) / before) : 0;
  const smaller = percent >= 1 ? t('compress.percentSmaller', { percent }) : t('compress.slightlySmaller');
  return t('compress.saving', { before: sizeText(before), after: sizeText(after), smaller });
}

/** Why a chosen file cannot be compressed, or `null` when it can. */
export function compressBlocker(detail: FileDetail | undefined): string | Message | null {
  if (!detail) return { key: 'compress.notRead' };
  if ('error' in detail) return detail.error;
  if ('pdf' in detail) return null;
  return { key: 'compress.onlyPdf' };
}

/** A row's status. A smaller copy says how much it saved, such as "Saved report
 * optimized.pdf: 1.2 MB to 900 KB, 27% smaller." */
export function compressRowStatus(row: Row, sizes: Sizes | undefined, t: Translate): string {
  const { state } = row;
  switch (state.stage) {
    case 'converting':
      return t('compress.compressing');
    case 'ended':
      if (row.outcome === 'converted' && state.saved && sizes) {
        return t('compress.saved', { name: state.saved, saving: savingText(sizes, t) });
      }
      return rowStatus(row, t);
    default:
      return rowStatus(row, t);
  }
}

/** The status line: progress while files are compressed, then what happened to them. */
export function compressStatus(
  rows: Row[],
  done: boolean,
  sizes: ReadonlyMap<number, Sizes>,
  t: Translate,
): string {
  if (rows.length === 1 && rows[0].state.stage !== 'skipped') {
    const [row] = rows;
    if (row.state.stage === 'ended') return compressRowStatus(row, sizes.get(0), t);
    return t('compress.compressingNamed', { name: row.name });
  }
  const items = rows.filter((row) => row.state.stage !== 'skipped');
  const count = (outcome: Row['outcome']) => items.filter((row) => row.outcome === outcome).length;
  if (!done) return t('compress.running', { count: items.length, done: items.length - count(null) });
  const parts = [t('compress.smaller', { count: count('converted') })];
  if (count('kept')) parts.push(t('queue.kept', { count: count('kept') }));
  if (count('failed')) parts.push(t('queue.failed', { count: count('failed') }));
  if (count('cancelled')) parts.push(t('queue.cancelled', { count: count('cancelled') }));
  const skipped = rows.length - items.length;
  if (skipped) parts.push(t('queue.skippedCount', { count: skipped }));
  const saved = [...sizes.values()].reduce((total, size) => total + Math.max(size.before - size.after, 0), 0);
  const joined = parts.join(t('queue.separator'));
  return saved > 0 ? t('compress.doneSaved', { parts: joined, size: sizeText(saved) }) : t('queue.done', { parts: joined });
}
