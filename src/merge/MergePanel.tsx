import { Channel, invoke } from '@tauri-apps/api/core';
import { useId, useRef, useState } from 'react';
import { describeDetail, type FileDetail } from '../convert/inspection';
import type { ConvertEvent } from '../convert/job';
import { initialOrder, leaveOut, mergeAdvance, mergeText, move, type MergeState } from './model';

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
  const id = useId();
  const [order, setOrder] = useState(() => initialOrder(names.length));
  const [merge, setMerge] = useState<MergeState>({ stage: 'idle' });
  // The native ID of the running merge, once Rust has claimed it. Cancel names it.
  const [job, setJob] = useState<number | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [notice, setNotice] = useState('');
  // The files of the last merge started, its selection and, once claimed, its job ID.
  const [run, setRun] = useState<{ selection: number; names: string[]; job: number | null } | null>(null);
  const runs = useRef(0);
  const running = merge.stage === 'running';

  // A new selection is merged in the order chosen. A running merge keeps going.
  const [shownSelection, setShownSelection] = useState(selection);
  if (selection !== shownSelection) {
    setShownSelection(selection);
    setOrder(initialOrder(names.length));
    if (!running) setMerge({ stage: 'idle' });
  }

  function reorder(next: number[]) {
    setOrder(next);
    if (merge.stage === 'ended') setMerge({ stage: 'idle' });
  }

  async function start() {
    if (running || generation === null || order.length < 2) return;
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
      const claimed = await invoke<number>('start_merge', { generation, order, channel });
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
  const status =
    merge.stage === 'ended' && merge.ok && merge.saved && run
      ? `Saved ${merge.saved} next to ${run.names[0]}.`
      : mergeText(merge);

  return (
    <section className="convert-panel merge-panel" aria-labelledby={`${id}-title`}>
      <h3 id={`${id}-title`}>Merge</h3>
      <p className="hint">
        The files are joined in this order into one file next to the first, without re-encoding. MP4,
        M4A and WAV files can be merged when they share the same format and settings.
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
        <ol className="files merge-order" tabIndex={0} aria-label={`Merge order, ${order.length} files`}>
          {order.map((index, at) => {
            const name = names[index];
            const detail = detailOf(index);
            return (
              <li key={index}>
                <span className="file-name">{name}</span>
                {detail && (
                  <span className="file-detail" data-error={'error' in detail || undefined}>
                    {describeDetail(detail)}
                  </span>
                )}
                <span className="merge-moves">
                  <button
                    type="button"
                    className="btn btn-quiet"
                    disabled={running || at === 0}
                    aria-label={`Move ${name} up`}
                    onClick={() => reorder(move(order, at, at - 1))}
                  >
                    Up
                  </button>
                  <button
                    type="button"
                    className="btn btn-quiet"
                    disabled={running || at === order.length - 1}
                    aria-label={`Move ${name} down`}
                    onClick={() => reorder(move(order, at, at + 1))}
                  >
                    Down
                  </button>
                  <button
                    type="button"
                    className="btn btn-quiet"
                    disabled={running}
                    aria-label={`Leave ${name} out`}
                    onClick={() => reorder(leaveOut(order, at))}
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
            onClick={() => reorder(initialOrder(names.length))}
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
            disabled={!desktop || generation === null || order.length < 2 || !ready}
            onClick={() => void start()}
          >
            Merge
          </button>
        )}
        {!running && order.length < 2 && <p className="hint">Choose at least two files to merge.</p>}
      </div>

      {running && (
        <div className="job">
          <progress max={1} value={merge.fraction ?? undefined} aria-label="Merge progress" />
        </div>
      )}
      <p role="status" className="job-status" data-ok={merge.stage === 'ended' ? merge.ok : undefined}>
        {running && cancelling ? 'Cancelling…' : status}
      </p>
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
