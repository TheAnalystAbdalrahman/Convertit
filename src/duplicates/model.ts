/** Duplicates page model (#136): scan updates, groups of copies, and which copy to keep. */
import type { Message } from '../i18n/i18n';

/** Why files were left out of a scan, as counts. Sent by Rust; the page phrases them. */
export interface Skipped {
  links: number;
  system: number;
  onlineOnly: number;
  empty: number;
  hardLinks: number;
  changed: number;
  unreadable: number;
  tooMany: boolean;
}

/** One copy, as Rust shows it: its chosen folder's name and the path below it, never a full path. */
export interface FileView {
  name: string;
  /** How many characters its full path has: the name leaves out the folders above the chosen one. */
  pathLength: number;
  /** Last modified, in milliseconds since 1970. */
  modified: number | null;
}

/** Files with the same content and size. */
export interface GroupView {
  size: number;
  sha256: string;
  files: FileView[];
}

/** Sent by Rust while it scans. */
export type ScanUpdate =
  | { kind: 'listing'; files: number }
  | { kind: 'comparing'; files: number; toCompare: number; totalBytes: number }
  | { kind: 'progress'; doneBytes: number }
  | { kind: 'done'; groups: GroupView[]; skipped: Skipped }
  | { kind: 'cancelled' };

export type FolderPick = { kind: 'chosen'; names: string[]; skipped: number; version: number } | { kind: 'cancelled' };

/** What happened to one copy asked to be moved to the Recycle Bin. */
export type Moved = 'recycled' | 'changed' | 'noCopyLeft' | 'noRecycleBin' | 'failed' | 'unchecked' | 'putBackFailed';

/** Whether a copy is no longer where it was: it is in the Recycle Bin, checked there or not. */
export const isMoved = (outcome: Moved) => outcome === 'recycled' || outcome === 'unchecked' || outcome === 'putBackFailed';

export type KeepRule = 'newest' | 'oldest' | 'shortest';

/** The most files and folders one scan lists, as Rust's `MAX_LISTED`. */
export const MAX_LISTED = 200_000;

/** A copy by its place in the results, as Rust takes it. */
export interface Place {
  group: number;
  file: number;
}

/** The key of a copy in sets of copies. */
export const placeKey = ({ group, file }: Place) => `${group}:${file}`;

/**
 * Which copy of `group` `rule` keeps, of those `gone` doesn't name: the newest or oldest by date
 * (a copy with no date comes last), or the shortest full path. Ties keep the first.
 */
export function keptCopy(group: GroupView, rule: KeepRule, gone: (file: number) => boolean): number | null {
  const score = (file: FileView): number => {
    switch (rule) {
      case 'newest':
        return file.modified === null ? Infinity : -file.modified;
      case 'oldest':
        return file.modified === null ? Infinity : file.modified;
      case 'shortest':
        return file.pathLength;
    }
  };
  let best: number | null = null;
  group.files.forEach((file, index) => {
    if (gone(index)) return;
    if (best === null || score(file) < score(group.files[best])) best = index;
  });
  return best;
}

/** The copies `rule` moves to the Recycle Bin: in each group, every copy left but the one it keeps. */
export function chosenByRule(groups: GroupView[], rule: KeepRule, gone: ReadonlySet<string>): Set<string> {
  const chosen = new Set<string>();
  groups.forEach((group, index) => {
    const isGone = (file: number) => gone.has(placeKey({ group: index, file }));
    const kept = keptCopy(group, rule, isGone);
    group.files.forEach((_, file) => {
      if (file !== kept && !isGone(file)) chosen.add(placeKey({ group: index, file }));
    });
  });
  return chosen;
}

/**
 * Whether the copy at `place` may be ticked: always when it is ticked already, otherwise only if
 * another copy of its group stays unticked and in place, so every file keeps a copy.
 */
export function mayChoose(
  groups: GroupView[],
  place: Place,
  chosen: ReadonlySet<string>,
  gone: ReadonlySet<string>,
): boolean {
  const key = placeKey(place);
  if (chosen.has(key)) return true;
  if (gone.has(key)) return false;
  return groups[place.group].files.some((_, file) => {
    const other = placeKey({ group: place.group, file });
    return file !== place.file && !chosen.has(other) && !gone.has(other);
  });
}

/** The ticked copies, in the order of the results, as Rust takes them. */
export function chosenPlaces(groups: GroupView[], chosen: ReadonlySet<string>): Place[] {
  return groups.flatMap((group, index) =>
    group.files.map((_, file) => ({ group: index, file })).filter((place) => chosen.has(placeKey(place))),
  );
}

/** The space moving every copy but one of each group would free. */
export function freeable(groups: GroupView[]): number {
  return groups.reduce((total, group) => total + group.size * (group.files.length - 1), 0);
}

/** The notes on what a scan left out, OneDrive's first, as messages. */
export function skippedNotes(skipped: Skipped): Message[] {
  const counted = [
    ['onlineOnly', skipped.onlineOnly],
    ['links', skipped.links],
    ['system', skipped.system],
    ['empty', skipped.empty],
    ['hardLinks', skipped.hardLinks],
    ['changed', skipped.changed],
    ['unreadable', skipped.unreadable],
  ] as const;
  const notes: Message[] = counted
    .filter(([, count]) => count > 0)
    .map(([kind, count]) => ({ key: `duplicates.skipped.${kind}`, params: { count } }));
  if (skipped.tooMany) notes.push({ key: 'duplicates.skipped.tooMany', params: { limit: MAX_LISTED } });
  return notes;
}
