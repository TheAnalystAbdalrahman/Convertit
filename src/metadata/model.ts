/** Metadata page model (#129): what Rust reads in each chosen image's metadata, and how it
 * reads on the page. */
import { type Message, say, type Translate } from '../i18n/i18n';
import { endingText } from '../convert/job';
import { type Row, tally } from '../convert/queue';

/** What an image's metadata holds, as Rust reports it. */
export interface Found {
  /** It says, or may say, where the photo was taken. */
  location: boolean;
  /** The camera's make and model. */
  camera: string | null;
  /** When the photo was taken, as EXIF writes it: `YYYY:MM:DD HH:MM:SS`. */
  taken: string | null;
  /** It holds anything "All personal data" removes. */
  personal: boolean;
}

/** What Rust sends as it reads the chosen files' metadata, one file at a time. */
export type MetadataUpdate =
  | { kind: 'started'; count: number; generation: number }
  | { kind: 'file'; index: number; found: Found | null; error: string | null }
  | { kind: 'done' }
  | { kind: 'superseded' };

/** One file's metadata as read: what it holds, or why it could not be read. */
export type Finding = { found: Found } | { error: string | Message };

/** What removal takes away: only the location, or all personal data. */
export type Mode = 'location' | 'all';

/** The finding a `file` update carries. */
export function findingOf(update: { found: Found | null; error: string | null }): Finding {
  return update.found ? { found: update.found } : { error: update.error ?? '' };
}

/** An EXIF date as people read it, without its seconds: `2024:05:01 12:30:00` becomes
 * `2024-05-01 12:30`. Anything else is shown as it is. */
export function takenText(taken: string): string {
  const parts = /^(\d{4}):(\d{2}):(\d{2}) (\d{2}):(\d{2})/.exec(taken);
  return parts ? `${parts[1]}-${parts[2]}-${parts[3]} ${parts[4]}:${parts[5]}` : taken;
}

/** What a file holds, such as "Location · Canon EOS R5 · Taken 2024-05-01 12:30", "Other
 * personal data" or "Nothing personal", or why it could not be read. */
export function describeFinding(finding: Finding, t: Translate): string {
  if ('error' in finding) return say(finding.error, t);
  const { found } = finding;
  const parts: string[] = [];
  if (found.location) parts.push(t('metadata.location'));
  if (found.camera) parts.push(found.camera);
  if (found.taken) parts.push(t('metadata.taken', { date: takenText(found.taken) }));
  if (parts.length === 0) return found.personal ? t('metadata.otherPersonal') : t('metadata.nothing');
  return parts.join(t('metadata.separator'));
}

/** Why `mode` has nothing to remove from a file, or cannot read it, or `null` when it
 * can. Kept as a message, so it follows a change of language. */
export function metadataBlocker(finding: Finding | undefined, mode: Mode): string | Message | null {
  if (!finding) return { key: 'metadata.wait' };
  if ('error' in finding) return finding.error;
  if (mode === 'location' && !finding.found.location) return { key: 'metadata.noLocation' };
  if (mode === 'all' && !finding.found.personal) return { key: 'metadata.noPersonal' };
  return null;
}

/** The status line: progress while metadata is removed, then what happened, such as "Done:
 * 2 cleaned, 1 had nothing to remove." One file reads as its own ending. */
export function metadataStatus(rows: Row[], done: boolean, t: Translate): string {
  if (rows.length === 1 && rows[0].state.stage !== 'skipped') {
    const [{ name, state }] = rows;
    return state.stage === 'ended' ? endingText(state.ending, t) : t('metadata.removingFrom', { name });
  }
  const counts = tally(rows);
  const items = rows.length - counts.skipped;
  if (!done) return t('metadata.running', { count: items, done: items - counts.active });
  const parts = [t('metadata.cleaned', { count: counts.converted })];
  if (counts.kept) parts.push(t('metadata.nothingCount', { count: counts.kept }));
  if (counts.failed) parts.push(t('queue.failed', { count: counts.failed }));
  if (counts.cancelled) parts.push(t('queue.cancelled', { count: counts.cancelled }));
  if (counts.skipped) parts.push(t('queue.skippedCount', { count: counts.skipped }));
  return t('queue.done', { parts: parts.join(t('queue.separator')) });
}
