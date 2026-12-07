/** Pure Rename workspace logic: rule drafts, preview rows, the visible row window and keys. */
import type { Message, TextKey, Translate } from '../i18n/i18n';

/** A rule as sent to Rust (`RuleInput` in rename_session.rs). */
export type RuleDraft =
  | { kind: 'replace'; find: string; replace: string; caseSensitive: boolean }
  | { kind: 'prefix'; text: string }
  | { kind: 'suffix'; text: string }
  | {
      kind: 'number';
      start: number;
      step: number;
      padWidth: number;
      atEnd: boolean;
      separator: string;
    }
  | { kind: 'case'; change: 'lower' | 'upper' | 'title' };

export type RuleKind = RuleDraft['kind'];

/** Each kind of rule's name in the catalogue. */
export const RULE_LABELS: Record<RuleKind, TextKey> = {
  replace: 'rename.rule.replace',
  prefix: 'rename.rule.prefix',
  suffix: 'rename.rule.suffix',
  number: 'rename.rule.number',
  case: 'rename.rule.case',
};

/** Limits mirrored from Rust, which enforces them again. */
export const MAX_RULES = 20;
export const MAX_RULE_TEXT = 255;
export const MAX_PAD_WIDTH = 9;

export function defaultRule(kind: RuleKind): RuleDraft {
  switch (kind) {
    case 'replace':
      return { kind, find: '', replace: '', caseSensitive: false };
    case 'prefix':
    case 'suffix':
      return { kind, text: '' };
    case 'number':
      return { kind, start: 1, step: 1, padWidth: 3, atEnd: false, separator: ' ' };
    case 'case':
      return { kind, change: 'lower' };
  }
}

/** Keeps a number field a whole number within `min..=max`; anything else becomes `min`. */
export function clampWhole(value: number, min: number, max: number) {
  if (!Number.isFinite(value)) return min;
  return Math.min(max, Math.max(min, Math.trunc(value)));
}

export type RowStatus = 'unchanged' | 'ready' | 'staged' | 'conflict' | 'invalid';

export interface PreviewRow {
  original: string;
  proposed: string;
  status: RowStatus;
  reason: string | null;
}

export interface Preview {
  rows: PreviewRow[];
  canApply: boolean;
  unlistedFolders: number;
  /** The version of the native selection this preview describes. */
  version: number;
}

/** Each row status's name in the catalogue. */
export const STATUS_LABELS: Record<RowStatus, TextKey> = {
  unchanged: 'rename.status.unchanged',
  ready: 'rename.status.ready',
  staged: 'rename.status.staged',
  conflict: 'rename.status.conflict',
  invalid: 'rename.status.invalid',
};

export function summarize(rows: readonly PreviewRow[]): Record<RowStatus, number> {
  const counts: Record<RowStatus, number> = {
    unchanged: 0,
    ready: 0,
    staged: 0,
    conflict: 0,
    invalid: 0,
  };
  for (const row of rows) counts[row.status] += 1;
  return counts;
}

/** A plain-language summary such as "12 files: 10 ready, 1 conflict, 1 invalid name". */
export function summaryText(rows: readonly PreviewRow[], t: Translate): string {
  const counts = summarize(rows);
  const parts: string[] = [];
  const ready = counts.ready + counts.staged;
  if (ready) parts.push(t('rename.readyCount', { count: ready }));
  if (counts.unchanged) parts.push(t('rename.unchangedCount', { count: counts.unchanged }));
  if (counts.conflict) parts.push(t('rename.conflictCount', { count: counts.conflict }));
  if (counts.invalid) parts.push(t('rename.invalidCount', { count: counts.invalid }));
  const files = t('rename.files', { count: rows.length });
  return parts.length ? t('rename.summary', { files, parts: parts.join(t('queue.separator')) }) : files;
}

/** The rows to render for a fixed-height list: `[start, end)`, with `overscan` extra rows. */
export function visibleWindow(
  scrollTop: number,
  viewportHeight: number,
  rowHeight: number,
  count: number,
  overscan = 4,
): { start: number; end: number } {
  if (count <= 0 || rowHeight <= 0) return { start: 0, end: 0 };
  const first = Math.floor(Math.max(0, scrollTop) / rowHeight);
  const visible = Math.ceil(Math.max(0, viewportHeight) / rowHeight) + 1;
  const start = Math.min(count, Math.max(0, first - overscan));
  const end = Math.min(count, first + visible + overscan);
  return { start, end };
}

/** The new active row for a navigation key, or `null` if the key is not a navigation key. */
export function moveActive(key: string, active: number, count: number, pageSize: number) {
  if (count <= 0) return null;
  const last = count - 1;
  const current = Math.min(Math.max(active, 0), last);
  const page = Math.max(1, pageSize);
  switch (key) {
    case 'ArrowDown':
      return Math.min(last, current + 1);
    case 'ArrowUp':
      return Math.max(0, current - 1);
    case 'PageDown':
      return Math.min(last, current + page);
    case 'PageUp':
      return Math.max(0, current - page);
    case 'Home':
      return 0;
    case 'End':
      return last;
    default:
      return null;
  }
}

/** The scroll position that brings row `index` fully into view, or `null` if it already is. */
export function scrollToShow(
  index: number,
  scrollTop: number,
  viewportHeight: number,
  rowHeight: number,
): number | null {
  const top = index * rowHeight;
  const bottom = top + rowHeight;
  if (top < scrollTop) return top;
  if (bottom > scrollTop + viewportHeight) return bottom - viewportHeight;
  return null;
}

/** The hint under the disabled Rename button: why renaming is blocked, or what comes next. */
export function applyHint(preview: Preview | null): Message {
  if (preview) {
    const counts = summarize(preview.rows);
    if (counts.conflict || counts.invalid) return { key: 'rename.fixFirst' };
    if (preview.unlistedFolders > 0) return { key: 'rename.foldersBlock' };
    if (preview.rows.length > 0 && counts.unchanged === preview.rows.length) {
      return { key: 'rename.noChanges' };
    }
  }
  return { key: 'rename.namesOnly' };
}
