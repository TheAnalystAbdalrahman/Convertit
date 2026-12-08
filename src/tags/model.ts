/** Tags page model (#133): chosen music files, their tags, and the edit the form makes. */
import type { Message } from '../i18n/i18n';

export type AudioFormat = 'mp3' | 'm4a' | 'flac' | 'oggVorbis' | 'opus';

/** The cover image a file carries, as Rust reads it. */
export interface Cover {
  mime: string | null;
  bytes: number;
  width: number | null;
  height: number | null;
}

/** What a file's tags say. A field the file leaves out or blank is `null`. */
export interface Tags {
  format: AudioFormat;
  title: string | null;
  artist: string | null;
  album: string | null;
  albumArtist: string | null;
  track: number | null;
  trackTotal: number | null;
  year: number | null;
  genre: string | null;
  cover: Cover | null;
  images: number;
}

/** One chosen file: its tags, or why they cannot be read. */
export interface TagFile {
  name: string;
  tags: Tags | null;
  error: string | null;
}

export type TagPick =
  | { kind: 'chosen'; files: TagFile[]; skipped: string | null; version: number }
  | { kind: 'cancelled' };

/** Sent by Rust while it saves. Carries indexes and file names, never paths. */
export type TagUpdate =
  | { kind: 'started'; count: number }
  | { kind: 'file'; index: number; saved: string | null; error: string | null; cleaned: boolean }
  | { kind: 'done' }
  | { kind: 'cancelled'; cleaned: boolean };

/** One field's change, as Rust takes it. */
export type Change<T> = { change: 'keep' } | { change: 'clear' } | { change: 'set'; value: T };

export const FIELDS = ['title', 'artist', 'album', 'albumArtist', 'track', 'year', 'genre'] as const;
export type Field = (typeof FIELDS)[number];

/** The edit Rust takes; a field left out is kept. The cover is named by its number. */
export type TagEdit = Partial<Record<Exclude<Field, 'track' | 'year'>, Change<string>>> &
  Partial<Record<'track' | 'year', Change<number>>> & { cover?: Change<number> };

/** The longest text a field may hold, in characters, as Rust allows. */
export const TEXT_LIMIT = 1000;

/** What the form holds for each field: the text typed, or `undefined` while it is left as it is. */
export type Draft = Partial<Record<Field, string>>;

/** A field's value in `files`: the one they share, `null` when none sets it, or `mixed`. */
export function shared(files: readonly Tags[], field: Field): string | null | { mixed: true } {
  const values = new Set(files.map((tags) => (tags[field] === null ? null : String(tags[field]))));
  if (values.size > 1) return { mixed: true };
  return values.values().next().value ?? null;
}

/** Why `text` cannot be saved in `field`, or `null` when it can. Empty text clears the field. */
export function fieldProblem(field: Field, text: string): Message | null {
  const value = text.trim();
  if (value === '') return null;
  if (field === 'track' || field === 'year') {
    const number = Number(value);
    if (!/^\d+$/.test(value) || number < 1 || number > 9999) {
      return { key: field === 'track' ? 'tags.trackRange' : 'tags.yearRange' };
    }
    return null;
  }
  // Counted as Rust counts them: by code point.
  if ([...value].length > TEXT_LIMIT) return { key: 'tags.tooLong', params: { limit: TEXT_LIMIT } };
  // Line breaks and other control characters, which a tag cannot hold.
  if (/\p{Cc}/u.test(value)) return { key: 'tags.controlCharacters' };
  return null;
}

/** The edit `draft` makes: each changed field set, or cleared when its text is empty. */
export function editOf(draft: Draft, cover: Change<number>): TagEdit {
  const edit: TagEdit = {};
  for (const field of FIELDS) {
    const text = draft[field];
    if (text === undefined) continue;
    const value = text.trim();
    if (value === '') {
      edit[field] = { change: 'clear' };
    } else if (field === 'track' || field === 'year') {
      edit[field] = { change: 'set', value: Number(value) };
    } else {
      edit[field] = { change: 'set', value };
    }
  }
  if (cover.change !== 'keep') edit.cover = cover;
  return edit;
}

/** Whether `edit` changes anything. */
export function changes(edit: TagEdit): boolean {
  return Object.keys(edit).length > 0;
}

/** Such as "Song · Artist · Album", from what the file's tags say, or that they say none. */
export function tagLine(tags: Tags): string | Message {
  const parts = [tags.title, tags.artist, tags.album].filter((part): part is string => part !== null);
  return parts.length > 0 ? parts.join(' · ') : { key: 'tags.noTags' };
}

/** Such as "JPEG cover, 600 × 600", or `null` without one. */
export function coverLine(cover: Cover | null): Message | null {
  if (!cover) return null;
  const type: string | Message =
    cover.mime === 'image/png' ? 'PNG' : cover.mime === 'image/jpeg' ? 'JPEG' : { key: 'tags.imageType' };
  // Sizes are written as Rust gives them, without grouping.
  return cover.width && cover.height
    ? { key: 'tags.coverSize', params: { type, width: String(cover.width), height: String(cover.height) } }
    : { key: 'tags.cover', params: { type } };
}

/** `parts` as one line, each after the one before. */
export function sentences(first: string | Message, ...rest: (string | Message)[]): string | Message {
  return rest.reduce<string | Message>((line, next) => ({ key: 'tags.then', params: { first: line, next } }), first);
}

/** The line after a save: what was saved, what could not be, and whether it was stopped. */
export function saveSummary(saved: number, failed: number, stopped: boolean, leftover = false): string | Message {
  const parts: Message[] = [
    saved > 0 ? { key: 'tags.savedCopies', params: { count: saved } } : { key: 'tags.noCopies' },
  ];
  if (failed > 0) parts.push({ key: 'tags.failed', params: { count: failed } });
  if (stopped) parts.push({ key: 'tags.stopped' });
  if (leftover) parts.push(LEFTOVER);
  return sentences(parts[0], ...parts.slice(1));
}

/** Said when a copy's temporary file could not be removed. It stays recorded, and Convertit
 * removes it when it next starts. */
export const LEFTOVER: Message = { key: 'tags.leftover' };
