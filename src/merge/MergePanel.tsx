import { Channel, invoke } from '@tauri-apps/api/core';
import { useId, useLayoutEffect, useRef, useState } from 'react';
import { describeDetail, type FileDetail } from '../convert/inspection';
import type { ConvertEvent } from '../convert/job';
import { initialOrder, leaveOut, mergeAdvance, mergeKind, mergeText, move, type MergeState } from './model';
import { StatusLine } from '../StatusLine';
import { readPages } from './pages';
import { useI18n } from '../i18n/i18n';

function errorText(error: unknown, fallback: string) {
  return typeof error === 'string' ? error : fallback;
}

/**
 * Joins the chosen files into one, in an order the user sets, without re-encoding. Rust
 * checks that the files can be joined and says why not; nothing is written until then.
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
  unreadable?: string | null;
  /** Called when a merge has ended, however it ended. */
  onEnded?: () => void;
}) {
  const { t } = useI18n();
  const id = useId();
  const [order, setOrder] = useState(() => initialOrder(names.length));
  // The pages typed for each chosen PDF, by its place in the selection. Blank is every page.
  const [pages, setPages] = useState<Record<number, string>>({});
  const [merge, setMerge] = useState<MergeState>({ stage: 'idle' });
  // The native ID of the running merge, once Rust has claimed it. Cancel names it.
  const [job, setJob] = useState<number | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [notice, setNotice] = useState('');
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
    if (!running) setMerge({ stage: 'idle' });
  }

  function reorder(next: number[], focus: typeof focusNext.current = null) {
    focusNext.current = focus;
    setOrder(next);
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
    if (running || generation === null || order.length < 2 || !pagesReady) return;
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
      const chosen = kind?.kind === 'pdf' ? order.map((index) => pages[index] ?? '') : null;
      const claimed = await invoke<number>('start_merge', { generation, order, pages: chosen, channel });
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
        message: errorText(error, 'The merge could not start.'),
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
      setNotice(errorText(error, 'The merge could not be cancelled.'));
    }
  }

  async function showOutput() {
    if (run?.job == null) return;
    setNotice('');
    try {
      await invoke('show_conversion_output', { job: run.job });
    } catch (error) {
      setNotice(errorText(error, 'The folder could not be opened.'));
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
  const status =
    merge.stage === 'ended' && merge.ok && merge.saved && run
      ? `Saved ${merge.saved} next to ${run.names[0]}.`
      : mergeText(merge);

  return (
    <section className="convert-panel merge-panel" aria-labelledby={`${id}-title`}>
      <h3 id={`${id}-title`}>Merge</h3>
      <p className="hint">
        The files are joined in this order into one file next to the first. MP4, M4A and WAV files are
        joined without re-encoding when they share the same format and settings. PDFs are joined page
        by page: leave Pages blank for every page, or type pages and ranges such as 1-3, 5 or 9-7 for
        backwards.
      </p>
      {shownRun ? (
        <ol className="files merge-order" tabIndex={0} aria-label={`Merging ${shownRun.names.length} files`}>
          {shownRun.names.map((name, at) => (
            <li key={at}>
              <span className="file-name">{name}</span>
            </li>
          ))}
        </ol>
      ) : (
        <ol ref={list} className="files merge-order" tabIndex={0} aria-label={`Merge order, ${order.length} files`}>
          {order.map((index, at) => {
            const name = names[index];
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
                      <span>Pages</span>
                      <input
                        type="text"
                        spellCheck={false}
                        autoComplete="off"
                        placeholder="All"
                        aria-label={`Pages of ${name}`}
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
                          {read.error}
                        </span>
                      ) : null;
                    })()}
                  </span>
                )}
                <span className="merge-moves">
                  <button
                    type="button"
                    className="btn btn-quiet"
                    disabled={running || at === 0}
                    data-action="up"
                    aria-label={`Move ${name} up`}
                    onClick={() => reorder(move(order, at, at - 1), { row: at - 1, action: 'up' })}
                  >
                    Up
                  </button>
                  <button
                    type="button"
                    className="btn btn-quiet"
                    disabled={running || at === order.length - 1}
                    data-action="down"
                    aria-label={`Move ${name} down`}
                    onClick={() => reorder(move(order, at, at + 1), { row: at + 1, action: 'down' })}
                  >
                    Down
                  </button>
                  <button
                    type="button"
                    className="btn btn-quiet"
                    disabled={running}
                    data-action="out"
                    aria-label={`Leave ${name} out`}
                    onClick={() => reorder(leaveOut(order, at), { row: at, action: 'out' })}
                  >
                    Leave out
                  </button>
                </span>
              </li>
            );
          })}
        </ol>
      )}
      {!shownRun && left > 0 && (
        <div className="row">
          <p className="hint">{`${left} of ${names.length} chosen files left out.`}</p>
          <button
            type="button"
            className="btn btn-quiet"
            disabled={running}
            ref={restore}
            onClick={() => reorder(initialOrder(names.length), 'list')}
          >
            Use all files again
          </button>
        </div>
      )}

      <div className="row">
        {running ? (
          <button type="button" className="btn" disabled={job === null || cancelling} onClick={() => void cancel()}>
            {cancelling ? 'Cancelling…' : 'Cancel'}
          </button>
        ) : (
          <button
            type="button"
            className="btn"
            disabled={!desktop || generation === null || order.length < 2 || !ready || mixed || !pagesReady}
            onClick={() => void start()}
          >
            Merge
          </button>
        )}
        {!running && order.length < 2 && <p className="hint">Choose at least two files to merge.</p>}
        {!running && order.length >= 2 && mixed && (
          <p className="hint">PDFs can only be merged with other PDFs. Leave out the other files.</p>
        )}
        {!running && order.length >= 2 && !pagesReady && (
          <p className="hint">Correct the pages marked above to merge.</p>
        )}
        {!running && order.length >= 2 && total !== null && (
          <p className="hint">
            {total === 1
              ? 'The merged PDF will have 1 page.'
              : `The merged PDF will have ${total.toLocaleString('en-US')} pages.`}
          </p>
        )}
      </div>

      {running && (
        <div className="job">
          <progress max={1} value={merge.fraction ?? undefined} aria-label="Merge progress" />
        </div>
      )}
      <StatusLine
        className="job-status"
        ok={merge.stage === 'ended' ? merge.ok : undefined}
        text={running && cancelling ? 'Cancelling…' : status}
        urgent={!running || cancelling}
      />
      {merge.stage === 'ended' && merge.saved && run?.job != null && (
        <button type="button" className="btn btn-quiet" onClick={() => void showOutput()}>
          Show in folder
        </button>
      )}
      <p role="alert" className="warning" hidden={!notice}>
        {notice}
      </p>
    </section>
  );
}
