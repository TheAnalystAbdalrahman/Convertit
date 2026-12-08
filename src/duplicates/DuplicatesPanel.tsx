import { Channel, invoke } from '@tauri-apps/api/core';
import { useEffect, useRef, useState } from 'react';
import { newRunId } from '../checksums/model';
import { sizeText } from '../compress/model';
import { type Message, say, useI18n } from '../i18n/i18n';
import {
  chosenByRule,
  chosenPlaces,
  freeable,
  type FolderPick,
  isMoved,
  type GroupView,
  type KeepRule,
  mayChoose,
  type Moved,
  placeKey,
  type ScanUpdate,
  type Skipped,
  skippedNotes,
} from './model';

/** Rust's own message when it sent one, else `fallback`. */
function errorText(error: unknown, fallback: Message): string | Message {
  return typeof error === 'string' ? error : fallback;
}

/** Folder names as a list in the language shown: each joined to the next by a message, so
 * the list follows a change of language. */
function nameList(names: string[]): string | Message {
  return names
    .slice(1)
    .reduce<string | Message>((first, next) => ({ key: 'duplicates.namesJoin', params: { first, next } }), names[0] ?? '');
}

type Progress = { phase: 'listing'; files: number } | { phase: 'comparing'; files: number; done: number; total: number };

const RULES: { rule: KeepRule; key: 'duplicates.keepNewest' | 'duplicates.keepOldest' | 'duplicates.keepShortest' }[] = [
  { rule: 'newest', key: 'duplicates.keepNewest' },
  { rule: 'oldest', key: 'duplicates.keepOldest' },
  { rule: 'shortest', key: 'duplicates.keepShortest' },
];

/**
 * The Duplicates tool: choose folders, scan them for files with the same content with progress
 * and Stop, pick which copy of each to keep, and move the others to the Recycle Bin after
 * confirming. Paths never leave Rust; nothing is ever deleted permanently.
 */
export function DuplicatesPanel({ desktop }: { desktop: boolean }) {
  const { t, locale } = useI18n();
  const [version, setVersion] = useState<number | null>(null);
  const [picking, setPicking] = useState(false);
  const [pickStatus, setPickStatus] = useState<string | Message>('');
  const [running, setRunning] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [progress, setProgress] = useState<Progress | null>(null);
  const [scanStatus, setScanStatus] = useState<string | Message>('');
  const [groups, setGroups] = useState<GroupView[] | null>(null);
  const [skipped, setSkipped] = useState<Skipped | null>(null);
  // The scan the results come from; moving copies names it, so Rust acts on those results only.
  const [resultsRun, setResultsRun] = useState(0);
  const [chosen, setChosen] = useState<ReadonlySet<string>>(new Set());
  const [gone, setGone] = useState<ReadonlySet<string>>(new Set());
  const [outcomes, setOutcomes] = useState<ReadonlyMap<string, Moved>>(new Map());
  const [confirming, setConfirming] = useState(false);
  const [moving, setMoving] = useState(false);
  const [moveStatus, setMoveStatus] = useState<string | Message>('');
  const run = useRef(0);
  const confirmButton = useRef<HTMLButtonElement>(null);
  const moveButton = useRef<HTMLButtonElement>(null);
  const moveResult = useRef<HTMLParagraphElement>(null);
  // Set when a move ends, so focus goes to what happened rather than staying on a button gone.
  const [moved, setMoved] = useState(0);
  const busy = picking || running || moving;

  useEffect(() => {
    if (confirming) confirmButton.current?.focus();
  }, [confirming]);

  useEffect(() => {
    if (moved) moveResult.current?.focus();
  }, [moved]);

  function clearResults() {
    setGroups(null);
    setSkipped(null);
    setResultsRun(0);
    setChosen(new Set());
    setGone(new Set());
    setOutcomes(new Map());
    setConfirming(false);
    setMoveStatus('');
  }

  async function choose() {
    if (busy) return;
    setPicking(true);
    setPickStatus({ key: 'duplicates.waiting' });
    try {
      const pick = await invoke<FolderPick>('choose_duplicate_folders');
      if (pick.kind === 'cancelled') {
        setPickStatus({ key: version === null ? 'duplicates.dialogCancelled' : 'duplicates.dialogCancelledKept' });
        return;
      }
      setVersion(pick.version);
      clearResults();
      setScanStatus('');
      const chosenText: Message = { key: 'duplicates.chosen', params: { count: pick.names.length, names: nameList(pick.names) } };
      setPickStatus(
        pick.skipped
          ? { key: 'duplicates.then', params: { first: chosenText, next: { key: 'duplicates.leftOut', params: { count: pick.skipped } } } }
          : chosenText,
      );
    } catch (error) {
      const message = errorText(error, { key: 'duplicates.chooseFailed' });
      setPickStatus(
        version === null ? message : { key: 'duplicates.previousKept', params: { message } },
      );
    } finally {
      setPicking(false);
    }
  }

  async function scan() {
    if (version === null || busy) return;
    const id = newRunId();
    run.current = id;
    setRunning(true);
    setCancelling(false);
    setProgress({ phase: 'listing', files: 0 });
    setScanStatus('');
    clearResults();
    const channel = new Channel<ScanUpdate>((update) => {
      if (id !== run.current) return;
      switch (update.kind) {
        case 'listing':
          setProgress({ phase: 'listing', files: update.files });
          break;
        case 'comparing':
          setProgress({ phase: 'comparing', files: update.toCompare, done: 0, total: update.totalBytes });
          break;
        case 'progress':
          setProgress((value) => (value?.phase === 'comparing' ? { ...value, done: update.doneBytes } : value));
          break;
        case 'done':
          setGroups(update.groups);
          setSkipped(update.skipped);
          setResultsRun(id);
          setScanStatus(
            update.groups.length === 0
              ? { key: 'duplicates.none' }
              : {
                  key: 'duplicates.found',
                  params: { count: update.groups.length, size: sizeText(freeable(update.groups)) },
                },
          );
          break;
        case 'cancelled':
          setScanStatus({ key: 'duplicates.stopped' });
          break;
      }
    });
    try {
      await invoke('scan_duplicates', { version, run: id, channel });
    } catch (error) {
      if (id === run.current) setScanStatus(errorText(error, { key: 'duplicates.scanFailed' }));
    } finally {
      if (id === run.current) {
        setRunning(false);
        setCancelling(false);
        setProgress(null);
      }
    }
  }

  async function stop() {
    if (!running || cancelling) return;
    setCancelling(true);
    try {
      await invoke('cancel_duplicates', { run: run.current });
    } catch {
      setCancelling(false);
    }
  }

  function keep(rule: KeepRule) {
    if (!groups || busy) return;
    setChosen(chosenByRule(groups, rule, gone));
    setConfirming(false);
  }

  function toggle(group: number, file: number) {
    if (!groups || busy) return;
    const key = placeKey({ group, file });
    if (!mayChoose(groups, { group, file }, chosen, gone)) return;
    const next = new Set(chosen);
    if (next.has(key)) next.delete(key);
    else next.add(key);
    setChosen(next);
    setConfirming(false);
  }

  async function move() {
    if (!groups || busy || chosen.size === 0) return;
    const places = chosenPlaces(groups, chosen);
    setMoving(true);
    setConfirming(false);
    setMoveStatus({ key: 'duplicates.moving' });
    try {
      const moved = await invoke<Moved[]>('recycle_duplicates', { run: resultsRun, files: places });
      const nextGone = new Set(gone);
      const nextOutcomes = new Map(outcomes);
      places.forEach((place, index) => {
        const key = placeKey(place);
        nextOutcomes.set(key, moved[index] ?? 'failed');
        if (isMoved(moved[index] ?? 'failed')) nextGone.add(key);
      });
      setGone(nextGone);
      setOutcomes(nextOutcomes);
      setChosen(new Set());
      const recycled = moved.filter((outcome) => outcome === 'recycled' || outcome === 'unchecked').length;
      const left = moved.filter((outcome) => !isMoved(outcome)).length;
      // A file that turned out not to be a copy is in the Recycle Bin and must be restored.
      const notCopies = moved.filter((outcome) => outcome === 'putBackFailed').length;
      const parts: Message[] = [{ key: 'duplicates.moved', params: { count: recycled } }];
      if (left > 0) parts.push({ key: 'duplicates.leftInPlace', params: { count: left } });
      if (notCopies > 0) parts.push({ key: 'duplicates.needsRestoring', params: { count: notCopies } });
      setMoveStatus(parts.reduce((first, next) => ({ key: 'duplicates.then', params: { first, next } })));
    } catch (error) {
      setMoveStatus(errorText(error, { key: 'duplicates.moveFailed' }));
    } finally {
      setMoving(false);
      setMoved((count) => count + 1);
    }
  }

  const chosenSize = groups
    ? chosenPlaces(groups, chosen).reduce((total, place) => total + groups[place.group].size, 0)
    : 0;
  const date = new Intl.DateTimeFormat(locale, { dateStyle: 'medium', timeStyle: 'short' });
  const notes = skipped ? skippedNotes(skipped) : [];

  return (
    <div className="duplicates">
      <section className="panel" aria-labelledby="duplicates-folders-title" aria-busy={picking}>
        <h3 id="duplicates-folders-title">{t('duplicates.foldersTitle')}</h3>
        <div className="row">
          <button type="button" className="btn" disabled={!desktop || busy} onClick={() => void choose()}>
            {picking ? t('duplicates.choosing') : t('duplicates.choose')}
          </button>
          <p role="status">{say(pickStatus, t)}</p>
        </div>
      </section>

      <section className="panel" aria-labelledby="duplicates-results-title" aria-busy={running || moving}>
        <h3 id="duplicates-results-title">{t('duplicates.resultsTitle')}</h3>
        <div className="row">
          <button
            type="button"
            className="btn"
            disabled={!desktop || version === null || busy}
            onClick={() => void scan()}
          >
            {running ? t('duplicates.scanning') : t('duplicates.scan')}
          </button>
          {running && (
            <button type="button" className="btn btn-quiet" disabled={cancelling} onClick={() => void stop()}>
              {cancelling ? t('duplicates.stopping') : t('duplicates.stop')}
            </button>
          )}
        </div>
        {running && progress && (
          <div className="job">
            <progress
              max={progress.phase === 'comparing' ? progress.total || 1 : 1}
              value={progress.phase === 'comparing' && progress.total ? Math.min(progress.done, progress.total) : undefined}
              aria-label={t('duplicates.progress')}
            />
            <p className="hint">
              {progress.phase === 'listing'
                ? t('duplicates.listing', { count: progress.files })
                : t('duplicates.comparing', {
                    count: progress.files,
                    read: t('duplicates.read', {
                      done: sizeText(Math.min(progress.done, progress.total)),
                      total: sizeText(progress.total),
                    }),
                  })}
            </p>
          </div>
        )}
        <p role="status">{say(scanStatus, t)}</p>
        {notes.length > 0 && (
          <ul className="duplicates-notes">
            {notes.map((note) => (
              <li key={note.key}>{say(note, t)}</li>
            ))}
          </ul>
        )}
        {groups && groups.length > 0 && (
          <>
            <div className="row" role="group" aria-labelledby="duplicates-keep-title">
              <span id="duplicates-keep-title">{t('duplicates.keepTitle')}</span>
              {RULES.map(({ rule, key }) => (
                <button key={rule} type="button" className="btn btn-quiet" disabled={busy} onClick={() => keep(rule)}>
                  {t(key)}
                </button>
              ))}
            </div>
            <p className="hint">{t('duplicates.keepHint')}</p>
            <ol className="duplicate-groups">
              {groups.map((group, groupIndex) => (
                <li key={group.sha256}>
                  <fieldset>
                    <legend>
                      {t('duplicates.group', { size: sizeText(group.size), count: group.files.length })}
                    </legend>
                    <ul>
                      {group.files.map((file, fileIndex) => {
                        const key = placeKey({ group: groupIndex, file: fileIndex });
                        const outcome = outcomes.get(key);
                        const when = file.modified === null ? t('duplicates.dateUnknown') : t('duplicates.modified', { date: date.format(file.modified) });
                        return (
                          <li key={key} data-gone={gone.has(key) || undefined}>
                            {gone.has(key) ? (
                              <span className="checksum-name">{file.name}</span>
                            ) : (
                              <label className="duplicate-copy">
                                <input
                                  type="checkbox"
                                  checked={chosen.has(key)}
                                  disabled={busy || !mayChoose(groups, { group: groupIndex, file: fileIndex }, chosen, gone)}
                                  onChange={() => toggle(groupIndex, fileIndex)}
                                />
                                <span className="checksum-name">{file.name}</span>
                              </label>
                            )}
                            <span className="hint">{when}</span>
                            {outcome && <strong className="duplicate-outcome">{t(`duplicates.outcome.${outcome}`)}</strong>}
                          </li>
                        );
                      })}
                    </ul>
                  </fieldset>
                </li>
              ))}
            </ol>
            <div className="row">
              <button
                ref={moveButton}
                type="button"
                className="btn"
                disabled={!desktop || busy || chosen.size === 0}
                onClick={() => setConfirming(true)}
              >
                {moving ? t('duplicates.moving') : t('duplicates.move', { count: chosen.size })}
              </button>
            </div>
            {confirming && (
              <div className="duplicates-confirm" role="group" aria-labelledby="duplicates-confirm-text">
                <p id="duplicates-confirm-text">
                  {t('duplicates.confirm', { count: chosen.size, size: sizeText(chosenSize) })}
                </p>
                <div className="row">
                  <button ref={confirmButton} type="button" className="btn" onClick={() => void move()}>
                    {t('duplicates.confirmMove')}
                  </button>
                  <button
                    type="button"
                    className="btn btn-quiet"
                    onClick={() => {
                      setConfirming(false);
                      moveButton.current?.focus();
                    }}
                  >
                    {t('duplicates.cancel')}
                  </button>
                </div>
              </div>
            )}
            <p role="status" ref={moveResult} tabIndex={-1}>
              {say(moveStatus, t)}
            </p>
          </>
        )}
        {groups === null && !running && <p className="hint">{t('duplicates.intro')}</p>}
      </section>
    </div>
  );
}
