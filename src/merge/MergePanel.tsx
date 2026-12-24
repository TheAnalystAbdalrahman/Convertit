import { Channel, invoke } from '@tauri-apps/api/core';
import { useId, useLayoutEffect, useRef, useState } from 'react';
import { describeDetail, type FileDetail } from '../convert/inspection';
import type { ConvertEvent } from '../convert/job';
import { sizeText } from '../compress/model';
import { MarksEditor } from './MarksEditor';
import { marksText, NO_MARKS, type PageMarks } from './marks';
import {
  DEFAULT_PHOTO_LIMIT,
  initialOrder,
  keepsType,
  leaveOut,
  limitText,
  mergeAdvance,
  mergeKind,
  mergeText,
  move,
  PHOTO_LIMITS,
  type MergeState,
} from './model';
import { StatusLine } from '../StatusLine';
import { readPages } from './pages';
import { type Message, say, useI18n } from '../i18n/i18n';

/** Rust's own words for a failure, or `fallback` when it gave none. */
function errorText(error: unknown, fallback: Message): string | Message {
  return typeof error === 'string' ? error : fallback;
}

/**
 * Joins the chosen files into one, in an order the user sets, without re-encoding. Rust
 * checks that the files can be joined and says why not; nothing is written until then.
 * Photos are made into one PDF, a page each, no larger than a size limit the user picks.
 */
export function MergePanel({
  desktop,
  selection = 0,
  generation = null,
  names,
  details,
  unreadable = null,
  onEnded,
}: {
  desktop: boolean;
  /** Changes with every accepted pick or drop, even of files with the same names. */
  selection?: number;
  /** The native selection the details describe. Merge names it, so Rust refuses to merge
   * files chosen since. */
  generation?: number | null;
  names: string[];
  details: (FileDetail | undefined)[];
  /** Why no chosen file can be read, when that is known. */
  unreadable?: string | Message | null;
  /** Called when a merge has ended, however it ended. */
  onEnded?: () => void;
}) {
  const { t } = useI18n();
  const id = useId();
  const [order, setOrder] = useState(() => initialOrder(names.length));
  // The pages typed for each chosen PDF, by its place in the selection. Blank is every page.
  const [pages, setPages] = useState<Record<number, string>>({});
  // The most a PDF made from photos may take, in bytes. Kept when new files are chosen.
  const [limit, setLimit] = useState<number>(DEFAULT_PHOTO_LIMIT);
  // The turns and marked areas of each chosen photo, by its place in the selection, and the
  // photo whose page is being marked.
  const [marks, setMarks] = useState<Record<number, PageMarks>>({});
  const [marking, setMarking] = useState<number | null>(null);
  const [merge, setMerge] = useState<MergeState>({ stage: 'idle' });
  // The native ID of the running merge, once Rust has claimed it. Cancel names it.
  const [job, setJob] = useState<number | null>(null);
  const [cancelling, setCancelling] = useState(false);
  // Rust's words, or a message written in the language shown.
  const [notice, setNotice] = useState<string | Message>('');
  // The files of the last merge started, its selection and, once claimed, its job ID.
  const [run, setRun] = useState<{ selection: number; names: string[]; job: number | null } | null>(null);
  const runs = useRef(0);
  const list = useRef<HTMLOListElement>(null);
  const restore = useRef<HTMLButtonElement>(null);
  // Where keyboard focus goes after a button that moved or removed a row: that row's
  // button, the next or previous row's Leave out, or "Use all files again".
  const focusNext = useRef<{ row: number; action: 'up' | 'down' | 'out' } | 'list' | null>(null);
  const running = merge.stage === 'running';

  // A new selection is merged in the order chosen. A running merge keeps going.
  const [shownSelection, setShownSelection] = useState(selection);
  if (selection !== shownSelection) {
    setShownSelection(selection);
    setOrder(initialOrder(names.length));
    setPages({});
    setMarks({});
    setMarking(null);
    if (!running) setMerge({ stage: 'idle' });
  }

  function reorder(next: number[], focus: typeof focusNext.current = null) {
    focusNext.current = focus;
    setOrder(next);
    // A photo left out is no longer being marked, also if it is brought back.
    if (marking !== null && !next.includes(marking)) setMarking(null);
    if (merge.stage === 'ended') setMerge({ stage: 'idle' });
  }

  useLayoutEffect(() => {
    const focus = focusNext.current;
    focusNext.current = null;
    if (focus === null) return;
    if (focus === 'list') {
      list.current?.focus();
      return;
    }
    const rows = list.current?.querySelectorAll('li') ?? [];
    const row = rows[Math.min(focus.row, rows.length - 1)];
    const pick = (action: string) => row?.querySelector<HTMLButtonElement>(`button[data-action="${action}"]`);
    const other = focus.action === 'up' ? 'down' : focus.action === 'down' ? 'up' : 'out';
    const target = [pick(focus.action), pick(other), pick('out')].find((button) => button && !button.disabled);
    (target ?? restore.current)?.focus();
  }, [order]);

  function typePages(index: number, text: string) {
    setPages((current) => ({ ...current, [index]: text }));
    if (merge.stage === 'ended') setMerge({ stage: 'idle' });
  }

  async function start() {
    if (running || generation === null || order.length < least || !pagesReady || unread) return;
    const current = ++runs.current;
    setRun({ selection, names: order.map((index) => names[index]), job: null });
    setNotice('');
    setJob(null);
    setCancelling(false);
    setMerge({ stage: 'running', step: 'reading', fraction: null });
    const channel = new Channel<ConvertEvent>((event) => {
      if (current !== runs.current) return;
      setMerge((state) => mergeAdvance(state, event));
      if (event.kind === 'finished' || event.kind === 'cancelled' || event.kind === 'failed') {
        setJob(null);
        onEnded?.();
      }
    });
    try {
      // For photos, each one's turns and marked areas go where a PDF's pages do.
      const marked = order.map((index) => marksText(marks[index]));
      const chosen =
        kind?.kind === 'pdf'
          ? order.map((index) => pages[index] ?? '')
          : photos && marked.some((text) => text !== '')
            ? marked
            : null;
      const claimed = await invoke<number>('start_merge', {
        generation,
        order,
        pages: chosen,
        ...(photos && { sizeLimit: limit }),
        channel,
      });
      // Cancel shows only while the merge runs, so one that already ended ignores this.
      if (current === runs.current) {
        setJob(claimed);
        setRun((last) => last && { ...last, job: claimed });
      }
    } catch (error) {
      if (current !== runs.current) return;
      setMerge({
        stage: 'ended',
        ok: false,
        saved: null,
        message: errorText(error, { key: 'merge.startFailed' }),
      });
    }
  }

  async function cancel() {
    if (job === null) return;
    setCancelling(true);
    try {
      await invoke<boolean>('cancel_conversion', { job });
    } catch (error) {
      setCancelling(false);
      setNotice(errorText(error, { key: 'merge.cancelFailed' }));
    }
  }

  async function showOutput() {
    if (run?.job == null) return;
    setNotice('');
    try {
      await invoke('show_conversion_output', { job: run.job });
    } catch (error) {
      setNotice(errorText(error, { key: 'convert.folderFailed' }));
    }
  }

  if (names.length === 0) return null;

  const detailOf = (index: number) => details[index] ?? (unreadable ? { error: unreadable } : undefined);
  const left = names.length - order.length;
  // A running merge shows its own files, even after new files are chosen.
  const shownRun = running && run !== null && run.selection !== selection ? run : null;
  const ready = order.every((index) => detailOf(index) !== undefined);
  const kind = mergeKind(order.map(detailOf));
  const mixed = kind?.kind === 'mixed';
  const photos = kind?.kind === 'photos';
  // One photo is enough for a PDF; anything else is joined to another file.
  const least = photos ? 1 : 2;
  // A file that could not be read is not known to be a photo, so it cannot go into the PDF.
  const unread = photos
    ? order.map((index) => ({ index, detail: detailOf(index) })).find(({ detail }) => detail && 'error' in detail)
    : undefined;
  // Rust writes a joined file only as MP4, M4A or WAV, keeping the files' type.
  const unjoinable =
    kind?.kind === 'media' ? order.map((index) => names[index] ?? '').find((name) => !keepsType(name)) : undefined;
  // What each PDF's typed pages pick, by its place in the selection.
  const picked = new Map<number, ReturnType<typeof readPages>>();
  for (const index of order) {
    const detail = detailOf(index);
    if (detail && 'pdf' in detail) picked.set(index, readPages(pages[index] ?? '', detail.pdf.pages));
  }
  const pagesReady = [...picked.values()].every((read) => 'count' in read);
  const total =
    kind?.kind === 'pdf' && kind.pages !== null && pagesReady
      ? order.reduce((sum, index) => {
          const read = picked.get(index);
          return sum + (read && 'count' in read ? read.count : 0);
        }, 0)
      : null;
  const saved =
    merge.stage === 'ended' && merge.ok && merge.saved && run
      ? t('merge.savedNextTo', { name: merge.saved, first: run.names[0] })
      : null;
  // What a photo's row says of its marks: "Turned", "2 areas marked" or both.
  const rowMarks = (set: PageMarks) => {
    const areas = t('marks.rowAreas', { count: set.areas.length });
    if (set.areas.length === 0) return t('marks.rowTurned');
    return set.turns === 0 ? areas : t('marks.rowBoth', { areas });
  };
  const status =
    saved === null
      ? mergeText(merge, t)
      : merge.stage === 'ended' && merge.sizes
        ? t('merge.savedSizes', {
            saved,
            before: sizeText(merge.sizes.before),
            after: sizeText(merge.sizes.after),
          })
        : saved;

  return (
    <section className="convert-panel merge-panel" aria-labelledby={`${id}-title`}>
      <h3 id={`${id}-title`}>{t('merge.title')}</h3>
      <p className="hint">{t('merge.about')}</p>
      {shownRun ? (
        <ol className="files merge-order" tabIndex={0} aria-label={t('merge.merging', { count: shownRun.names.length })}>
          {shownRun.names.map((name, at) => (
            <li key={at}>
              <span className="file-name">{name}</span>
            </li>
          ))}
        </ol>
      ) : (
        <ol ref={list} className="files merge-order" tabIndex={0} aria-label={t('merge.order', { count: order.length })}>
          {order.map((index, at) => {
            // While new files replace the old, the order can still name a file that is gone.
            const name = names[index] ?? '';
            const detail = detailOf(index);
            return (
              <li key={index}>
                <span className="file-name">{name}</span>
                {detail && (
                  <span className="file-detail" data-error={'error' in detail || undefined}>
                    {describeDetail(detail, t)}
                  </span>
                )}
                {detail && 'pdf' in detail && (
                  <span className="merge-pages">
                    <label className="field">
                      <span>{t('merge.pages')}</span>
                      <input
                        type="text"
                        spellCheck={false}
                        autoComplete="off"
                        placeholder={t('merge.allPages')}
                        aria-label={t('merge.pagesOf', { name })}
                        aria-invalid={'error' in (picked.get(index) ?? {}) || undefined}
                        aria-describedby={'error' in (picked.get(index) ?? {}) ? `${id}-pages-${index}` : undefined}
                        disabled={running}
                        value={pages[index] ?? ''}
                        onChange={(event) => typePages(index, event.target.value)}
                      />
                    </label>
                    {(() => {
                      const read = picked.get(index);
                      return read && 'error' in read ? (
                        <span className="file-detail" data-error id={`${id}-pages-${index}`}>
                          {say(read.error, t)}
                        </span>
                      ) : null;
                    })()}
                  </span>
                )}
                {photos && marksText(marks[index]) !== '' && (
                  <span className="file-detail">{rowMarks(marks[index] ?? NO_MARKS)}</span>
                )}
                <span className="merge-moves">
                  {photos && (
                    <button
                      type="button"
                      className="btn btn-quiet"
                      disabled={running || generation === null}
                      data-action="mark"
                      aria-label={t('marks.openNamed', { name })}
                      aria-expanded={marking === index}
                      onClick={() => setMarking(marking === index ? null : index)}
                    >
                      {t('marks.open')}
                    </button>
                  )}
                  <button
                    type="button"
                    className="btn btn-quiet"
                    disabled={running || at === 0}
                    data-action="up"
                    aria-label={t('merge.upNamed', { name })}
                    onClick={() => reorder(move(order, at, at - 1), { row: at - 1, action: 'up' })}
                  >
                    {t('merge.up')}
                  </button>
                  <button
                    type="button"
                    className="btn btn-quiet"
                    disabled={running || at === order.length - 1}
                    data-action="down"
                    aria-label={t('merge.downNamed', { name })}
                    onClick={() => reorder(move(order, at, at + 1), { row: at + 1, action: 'down' })}
                  >
                    {t('merge.down')}
                  </button>
                  <button
                    type="button"
                    className="btn btn-quiet"
                    disabled={running}
                    data-action="out"
                    aria-label={t('merge.leaveOutNamed', { name })}
                    onClick={() => reorder(leaveOut(order, at), { row: at, action: 'out' })}
                  >
                    {t('merge.leaveOut')}
                  </button>
                </span>
              </li>
            );
          })}
        </ol>
      )}
      {!shownRun && photos && generation !== null && marking !== null && order.includes(marking) && (
        <MarksEditor
          key={marking}
          generation={generation}
          index={marking}
          name={names[marking] ?? ''}
          marks={marks[marking] ?? NO_MARKS}
          disabled={running}
          onChange={(next) => {
            setMarks((current) => ({ ...current, [marking]: next }));
            if (merge.stage === 'ended') setMerge({ stage: 'idle' });
          }}
          onClose={() => setMarking(null)}
        />
      )}
      {!shownRun && left > 0 && (
        <div className="row">
          <p className="hint">{t('merge.leftOut', { left, count: names.length })}</p>
          <button
            type="button"
            className="btn btn-quiet"
            disabled={running}
            ref={restore}
            onClick={() => reorder(initialOrder(names.length), 'list')}
          >
            {t('merge.useAll')}
          </button>
        </div>
      )}

      {!shownRun && photos && (
        <div className="row">
          <label className="field">
            <span>{t('merge.sizeLimit')}</span>
            <select
              value={limit}
              disabled={running}
              aria-describedby={`${id}-limit`}
              onChange={(event) => {
                setLimit(Number(event.target.value));
                if (merge.stage === 'ended') setMerge({ stage: 'idle' });
              }}
            >
              {PHOTO_LIMITS.map((bytes) => (
                <option key={bytes} value={bytes}>
                  {limitText(bytes)}
                </option>
              ))}
            </select>
          </label>
          <p className="hint" id={`${id}-limit`}>
            {t('merge.sizeLimitHint')}
          </p>
        </div>
      )}

      <div className="row">
        {running ? (
          <button type="button" className="btn" disabled={job === null || cancelling} onClick={() => void cancel()}>
            {t(cancelling ? 'convert.cancelling' : 'convert.cancel')}
          </button>
        ) : (
          <button
            type="button"
            className="btn"
            disabled={
              !desktop ||
              generation === null ||
              order.length < least ||
              !ready ||
              mixed ||
              unjoinable !== undefined ||
              unread !== undefined ||
              !pagesReady
            }
            onClick={() => void start()}
          >
            {t(photos ? 'merge.startPhotos' : 'merge.start')}
          </button>
        )}
        {!running && order.length < least && <p className="hint">{t('merge.chooseTwo')}</p>}
        {!running && order.length >= 2 && mixed && (
          <p className="hint">{t(kind.photos ? 'merge.mixedPhotos' : 'merge.mixed')}</p>
        )}
        {!running && unread !== undefined && (
          <p className="hint">{t('merge.notAPhoto', { name: names[unread.index] ?? '' })}</p>
        )}
        {!running && photos && ready && unread === undefined && (
          <p className="hint">{t('merge.photoPages', { count: order.length })}</p>
        )}
        {!running && order.length >= 2 && unjoinable !== undefined && (
          <p className="hint">{t('merge.notJoinable', { name: unjoinable })}</p>
        )}
        {!running && order.length >= 2 && !pagesReady && (
          <p className="hint">{t('merge.fixPages')}</p>
        )}
        {!running && order.length >= 2 && total !== null && (
          <p className="hint">{t('merge.total', { count: total })}</p>
        )}
      </div>

      {running && (
        <div className="job">
          <progress max={1} value={merge.fraction ?? undefined} aria-label={t('merge.progress')} />
        </div>
      )}
      <StatusLine
        className="job-status"
        ok={merge.stage === 'ended' ? merge.ok : undefined}
        text={running && cancelling ? t('convert.cancelling') : status}
        urgent={!running || cancelling}
      />
      {merge.stage === 'ended' && merge.saved && run?.job != null && (
        <button type="button" className="btn btn-quiet" onClick={() => void showOutput()}>
          {t('convert.showInFolder')}
        </button>
      )}
      <p role="alert" className="warning" hidden={!notice}>
        {say(notice, t)}
      </p>
    </section>
  );
}
