import { Channel, invoke } from '@tauri-apps/api/core';
import { useEffect, useId, useRef, useState } from 'react';
import type { FileDetail } from '../convert/inspection';
import { applyEvent, type BatchEvent, type BatchItem, isActive, type Row } from '../convert/queue';
import { VirtualList } from '../convert/VirtualList';
import { StatusLine } from '../StatusLine';
import { compressBlocker, compressRowStatus, compressStatus, type Sizes } from './model';
import { say, useI18n } from '../i18n/i18n';

const ROW_HEIGHT = 64;
const LIST_HEIGHT = ROW_HEIGHT * 6;

/** One batch on the page: its rows, each finished file's sizes by row, Rust's ID for it
 * once Compress has answered, and the selection it was started from. */
interface Run {
  rows: Row[];
  sizes: ReadonlyMap<number, Sizes>;
  job: number | null;
  done: boolean;
  selection: number;
}

function errorText(error: unknown, fallback: string) {
  return typeof error === 'string' ? error : fallback;
}

/** A row for every chosen file; the PDFs become the batch's items, in order. */
function plan(names: string[], detailOf: (index: number) => FileDetail | undefined) {
  const rows: Row[] = [];
  const items: BatchItem[] = [];
  names.forEach((name, index) => {
    const reason = compressBlocker(detailOf(index));
    if (reason) {
      rows.push({ name, item: null, state: { stage: 'skipped', reason }, outcome: null });
    } else {
      rows.push({ name, item: items.length, state: { stage: 'waiting' }, outcome: null });
      items.push({ index, track: null });
    }
  });
  return { rows, items };
}

/**
 * Makes the chosen PDFs smaller as one batch, a few at a time, without changing what their
 * pages show. A smaller copy is saved next to each; signed, encrypted and damaged PDFs, and
 * any that would not get smaller, are left as they are, each with the reason.
 */
export function CompressPanel({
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
  /** The native selection the details describe. Compress names it, so Rust refuses to
   * compress files chosen since. */
  generation?: number | null;
  names: string[];
  details: (FileDetail | undefined)[];
  /** Why no chosen file can be read, when that is known. */
  unreadable?: string | null;
  /** Called when a batch has ended, however it ended. */
  onEnded?: () => void;
}) {
  const { t } = useI18n();
  const id = useId();
  const [atOnce, setAtOnce] = useState(1);
  const [batch, setBatch] = useState<Run | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [stopping, setStopping] = useState<ReadonlySet<number>>(new Set());
  const [notice, setNotice] = useState('');
  const run = useRef(0);
  // The run whose start_batch has not answered yet. A Cancel then waits for it, because
  // Rust claims the batch only when that call runs.
  const pending = useRef<{ run: number; cancel: boolean } | null>(null);

  useEffect(() => {
    if (!desktop) return;
    let live = true;
    invoke<{ default: number }>('conversion_limits')
      .then((found) => {
        if (live) setAtOnce(found.default);
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [desktop]);

  // A batch from an earlier selection is cleared once it has ended, so its results never
  // stand for the files chosen since. A running one keeps going and stays shown.
  if (batch?.done && batch.selection !== selection) setBatch(null);

  const detailOf = (index: number) => details[index] ?? (unreadable ? { error: unreadable } : undefined);
  const planned = plan(names, detailOf);
  const ready = planned.items.length;
  const running = batch !== null && !batch.done;

  function update(current: number, change: (state: Run) => Run) {
    if (current === run.current) setBatch((state) => (state ? change(state) : state));
  }

  async function start() {
    if (running || ready === 0 || generation === null) return;
    const current = ++run.current;
    const { rows, items } = planned;
    const rowOf = new Map(rows.flatMap((row, at) => (row.item === null ? [] : [[row.item, at] as const])));
    setNotice('');
    setCancelling(false);
    setStopping(new Set());
    setBatch({ rows, sizes: new Map(), job: null, done: false, selection });
    const channel = new Channel<BatchEvent>((message) => {
      if (message.kind === 'done') {
        update(current, (state) => ({ ...state, done: true }));
        if (current === run.current) onEnded?.();
        return;
      }
      const { item, event } = message;
      const at = rowOf.get(item);
      if (at === undefined) return;
      update(current, (state) => ({
        ...state,
        rows: state.rows.map((row, i) => (i === at ? applyEvent(row, event) : row)),
        sizes:
          event.kind === 'finished' && event.sizes ? new Map(state.sizes).set(at, event.sizes) : state.sizes,
      }));
    });
    const mine = { run: current, cancel: false };
    pending.current = mine;
    let job: number;
    try {
      job = await invoke<number>('start_batch', { generation, items, preset: 'pdfOptimize', atOnce, channel });
    } catch (error) {
      if (current !== run.current) return;
      setBatch(null);
      setNotice(errorText(error, 'Compressing could not start.'));
      return;
    } finally {
      // An older run answering late must not clear a newer run's pending start.
      if (pending.current === mine) pending.current = null;
    }
    update(current, (state) => ({ ...state, job }));
    if (mine.cancel && current === run.current) void sendCancel(current, job);
  }

  async function sendCancel(current: number, job: number) {
    try {
      await invoke<boolean>('cancel_conversion', { job });
    } catch (error) {
      if (current !== run.current) return;
      setCancelling(false);
      setNotice(errorText(error, 'Compressing could not be cancelled.'));
    }
  }

  function cancelAll() {
    // Acknowledged at once; sent as soon as Rust has the batch.
    setCancelling(true);
    if (pending.current?.run === run.current) pending.current.cancel = true;
    else if (batch?.job != null) void sendCancel(run.current, batch.job);
  }

  async function cancelItem(item: number) {
    if (batch?.job == null) return;
    setStopping((items) => new Set(items).add(item));
    try {
      await invoke<boolean>('cancel_batch_item', { job: batch.job, item });
    } catch (error) {
      setNotice(errorText(error, 'The file could not be cancelled.'));
    }
  }

  async function showOutput(item: number) {
    if (batch?.job == null) return;
    setNotice('');
    try {
      await invoke('show_batch_output', { job: batch.job, item });
    } catch (error) {
      setNotice(errorText(error, 'The folder could not be opened.'));
    }
  }

  if (names.length === 0) return null;

  const rows = batch?.rows ?? planned.rows;
  const sizes = batch?.sizes ?? new Map<number, Sizes>();
  const single = rows.length === 1 ? rows[0] : null;
  const skipped = names.length - ready;

  function renderRow(at: number) {
    const row = rows[at];
    const item = batch ? row.item : null;
    const text =
      item !== null && stopping.has(item) && isActive(row)
        ? 'Cancelling…'
        : !batch && row.state.stage === 'waiting'
          ? 'Will be compressed'
          : compressRowStatus(row, sizes.get(at), t);
    return (
      <div className="queue-row" data-outcome={row.outcome ?? undefined}>
        <span className="file-name" title={row.name}>
          {row.name}
        </span>
        <span className="file-detail" title={text}>
          {text}
        </span>
        {item !== null && isActive(row) && (
          <button
            type="button"
            className="btn btn-quiet"
            disabled={batch?.job == null || stopping.has(item) || cancelling}
            aria-label={`Cancel ${row.name}`}
            onClick={() => void cancelItem(item)}
          >
            Cancel
          </button>
        )}
        {item !== null && row.outcome === 'converted' && (
          <button
            type="button"
            className="btn btn-quiet"
            aria-label={`Show ${row.name} in folder`}
            onClick={() => void showOutput(item)}
          >
            Show in folder
          </button>
        )}
      </div>
    );
  }

  return (
    <section className="convert-panel" aria-labelledby={`${id}-title`}>
      <h3 id={`${id}-title`}>Compress</h3>
      <p className="hint">
        PDFs are made smaller without changing what their pages show: images and fonts are kept as they are, and the
        file around them is packed tighter. A smaller copy is saved next to each PDF, such as report optimized.pdf.
        Signed, encrypted and damaged PDFs, and any that would not get smaller, are left as they are.
      </p>
      {single && (
        <p className="split-file">
          <span className="file-name">{single.name}</span>
        </p>
      )}

      <div className="row">
        {running ? (
          <button type="button" className="btn" disabled={cancelling} onClick={cancelAll}>
            {cancelling ? 'Cancelling…' : batch.rows.length > 1 ? 'Cancel all' : 'Cancel'}
          </button>
        ) : (
          <button
            type="button"
            className="btn"
            disabled={!desktop || ready === 0 || generation === null}
            onClick={() => void start()}
          >
            Compress
          </button>
        )}
        {!running && !batch && single?.state.stage === 'skipped' && <p className="hint">{say(single.state.reason, t)}</p>}
        {!running && !batch && names.length > 1 && (
          <p className="hint">
            {ready === 0
              ? 'None of these files can be compressed.'
              : skipped > 0
                ? `${ready} of ${names.length} files will be compressed. The rest are skipped, with the reason shown.`
                : `All ${names.length} files will be compressed.`}
          </p>
        )}
      </div>

      <StatusLine
        className="job-status"
        ok={batch?.done && single?.outcome ? single.outcome !== 'failed' && single.outcome !== 'cancelled' : undefined}
        text={batch ? (running && cancelling ? 'Cancelling…' : compressStatus(batch.rows, batch.done, sizes, t)) : ''}
        urgent={!running || cancelling}
      />
      {rows.length > 1 && (
        <VirtualList
          count={rows.length}
          rowHeight={ROW_HEIGHT}
          height={LIST_HEIGHT}
          label={batch ? 'Compress queue' : 'Files to compress'}
          renderRow={renderRow}
        />
      )}
      {single?.outcome === 'converted' && single.item !== null && (
        <button type="button" className="btn btn-quiet" onClick={() => void showOutput(0)}>
          Show in folder
        </button>
      )}
      <p role="alert" className="warning" hidden={!notice}>
        {notice}
      </p>
    </section>
  );
}
