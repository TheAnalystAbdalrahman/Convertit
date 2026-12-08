import { Channel, invoke } from '@tauri-apps/api/core';
import { useEffect, useId, useRef, useState } from 'react';
import { applyEvent, type BatchEvent, type BatchItem, isActive, type Row, rowStatus } from '../convert/queue';
import { VirtualList } from '../convert/VirtualList';
import { StatusLine } from '../StatusLine';
import { type Message, say, useI18n } from '../i18n/i18n';
import {
  describeFinding,
  type Finding,
  findingOf,
  metadataBlocker,
  metadataStatus,
  type MetadataUpdate,
  type Mode,
} from './model';

const ROW_HEIGHT = 64;
const LIST_HEIGHT = ROW_HEIGHT * 6;

/** One batch on the page: its rows, Rust's ID for it once it has answered, and the
 * selection it was started from. */
interface Run {
  rows: Row[];
  job: number | null;
  done: boolean;
  selection: number;
}

/** What Rust has read of the metadata of selection `generation`, by file. */
interface Reading {
  generation: number;
  findings: ReadonlyMap<number, Finding>;
  /** Why nothing could be read: Rust's words, or `''` for a failure without any. */
  failed: string | null;
}

function errorText(error: unknown, fallback: Message): string | Message {
  return typeof error === 'string' ? error : fallback;
}

/**
 * Removes the location, or all personal data, from the chosen JPEG, PNG and WebP images
 * without changing the picture. Shows what each file holds first; a new file is saved next
 * to each, and a file with nothing to remove is left as it is.
 */
export function MetadataPanel({
  desktop,
  selection = 0,
  generation = null,
  names,
  onEnded,
}: {
  desktop: boolean;
  /** Changes with every accepted pick or drop, even of files with the same names. */
  selection?: number;
  /** The native selection the names describe. The page reads and cleans that one only, so
   * Rust refuses files chosen since. */
  generation?: number | null;
  names: string[];
  /** Called when a batch has ended, however it ended. */
  onEnded?: () => void;
}) {
  const { t } = useI18n();
  const id = useId();
  const [mode, setMode] = useState<Mode>('location');
  const [reading, setReading] = useState<Reading | null>(null);
  const [atOnce, setAtOnce] = useState(1);
  const [batch, setBatch] = useState<Run | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [stopping, setStopping] = useState<ReadonlySet<number>>(new Set());
  const [notice, setNotice] = useState<string | Message>('');
  const run = useRef(0);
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

  // Reads what each chosen file's metadata holds whenever the selection changes. Results
  // for an earlier selection are dropped.
  useEffect(() => {
    if (!desktop || generation === null || names.length === 0) return;
    let live = true;
    setReading({ generation, findings: new Map(), failed: null });
    const channel = new Channel<MetadataUpdate>((update) => {
      if (!live || update.kind !== 'file') return;
      setReading((state) =>
        state?.generation === generation
          ? { ...state, findings: new Map(state.findings).set(update.index, findingOf(update)) }
          : state,
      );
    });
    invoke('inspect_image_metadata', { generation, channel }).catch((error: unknown) => {
      if (live) setReading({ generation, findings: new Map(), failed: typeof error === 'string' ? error : '' });
    });
    return () => {
      live = false;
    };
  }, [desktop, generation, names.length]);

  // A batch from an earlier selection is cleared once it has ended, so its results never
  // stand for the files chosen since. A running one keeps going and stays shown.
  if (batch?.done && batch.selection !== selection) setBatch(null);

  const current = reading?.generation === generation ? reading : null;
  const findingAt = (index: number): Finding | undefined =>
    current?.findings.get(index) ??
    (current?.failed != null ? { error: current.failed || { key: 'metadata.readFailed' } } : undefined);

  const rowsPlanned: Row[] = [];
  const items: BatchItem[] = [];
  names.forEach((name, index) => {
    const reason = metadataBlocker(findingAt(index), mode);
    if (reason) {
      rowsPlanned.push({ name, item: null, state: { stage: 'skipped', reason }, outcome: null });
    } else {
      rowsPlanned.push({ name, item: items.length, state: { stage: 'waiting' }, outcome: null });
      items.push({ index, track: null });
    }
  });
  const ready = items.length;
  const running = batch !== null && !batch.done;

  function update(currentRun: number, change: (state: Run) => Run) {
    if (currentRun === run.current) setBatch((state) => (state ? change(state) : state));
  }

  async function start() {
    if (running || ready === 0 || generation === null) return;
    const currentRun = ++run.current;
    const rows = rowsPlanned;
    const rowOf = new Map(rows.flatMap((row, at) => (row.item === null ? [] : [[row.item, at] as const])));
    setNotice('');
    setCancelling(false);
    setStopping(new Set());
    setBatch({ rows, job: null, done: false, selection });
    const channel = new Channel<BatchEvent>((message) => {
      if (message.kind === 'done') {
        update(currentRun, (state) => ({ ...state, done: true }));
        if (currentRun === run.current) onEnded?.();
        return;
      }
      const at = rowOf.get(message.item);
      if (at === undefined) return;
      update(currentRun, (state) => ({
        ...state,
        rows: state.rows.map((row, i) => (i === at ? applyEvent(row, message.event) : row)),
      }));
    });
    const mine = { run: currentRun, cancel: false };
    pending.current = mine;
    let job: number;
    try {
      job = await invoke<number>('start_batch', { generation, items, preset: { metadata: mode }, atOnce, channel });
    } catch (error) {
      if (currentRun !== run.current) return;
      setBatch(null);
      setNotice(errorText(error, { key: 'metadata.startFailed' }));
      return;
    } finally {
      // An older run answering late must not clear a newer run's pending start.
      if (pending.current === mine) pending.current = null;
    }
    update(currentRun, (state) => ({ ...state, job }));
    if (mine.cancel && currentRun === run.current) void sendCancel(currentRun, job);
  }

  async function sendCancel(currentRun: number, job: number) {
    try {
      await invoke<boolean>('cancel_conversion', { job });
    } catch (error) {
      if (currentRun !== run.current) return;
      setCancelling(false);
      setNotice(errorText(error, { key: 'metadata.cancelFailed' }));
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
    setStopping((stopped) => new Set(stopped).add(item));
    try {
      await invoke<boolean>('cancel_batch_item', { job: batch.job, item });
    } catch (error) {
      setNotice(errorText(error, { key: 'metadata.cancelFailed' }));
    }
  }

  async function showOutput(item: number) {
    if (batch?.job == null) return;
    setNotice('');
    try {
      await invoke('show_batch_output', { job: batch.job, item });
    } catch (error) {
      setNotice(errorText(error, { key: 'metadata.folderFailed' }));
    }
  }

  if (names.length === 0) return null;

  const rows = batch?.rows ?? rowsPlanned;
  const single = rows.length === 1 ? rows[0] : null;
  const skipped = names.length - ready;

  /** Before a batch: what the file at `index` holds, and whether this mode removes
   * anything from it. */
  function preview(index: number, row: Row): string {
    const finding = findingAt(index);
    if (!finding) return t('metadata.reading');
    if ('error' in finding) return say(finding.error, t);
    const holds = describeFinding(finding, t);
    const plan = row.state.stage === 'skipped' ? say(row.state.reason, t) : t('metadata.willRemove');
    return t('metadata.preview', { holds, plan });
  }

  function renderRow(at: number) {
    const row = rows[at];
    const item = batch ? row.item : null;
    const text =
      item !== null && stopping.has(item) && isActive(row)
        ? t('metadata.cancelling')
        : !batch
          ? preview(at, row)
          : row.state.stage === 'converting' || row.state.stage === 'starting'
            ? t('metadata.removing')
            : rowStatus(row, t);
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
            aria-label={t('metadata.cancelNamed', { name: row.name })}
            onClick={() => void cancelItem(item)}
          >
            {t('metadata.cancel')}
          </button>
        )}
        {item !== null && row.outcome === 'converted' && (
          <button
            type="button"
            className="btn btn-quiet"
            aria-label={t('metadata.showNamed', { name: row.name })}
            onClick={() => void showOutput(item)}
          >
            {t('metadata.showInFolder')}
          </button>
        )}
      </div>
    );
  }

  return (
    <section className="convert-panel" aria-labelledby={`${id}-title`}>
      <h3 id={`${id}-title`}>{t('metadata.title')}</h3>
      <p className="hint">{t('metadata.intro')}</p>
      <fieldset className="presets" disabled={running}>
        <legend>{t('metadata.remove')}</legend>
        {(['location', 'all'] as const).map((value) => (
          <label key={value} className="preset">
            <input type="radio" name={`${id}-mode`} checked={mode === value} onChange={() => {
                // A finished batch's results belong to the mode it ran in.
                setMode(value);
                if (batch?.done) setBatch(null);
              }}
            />
            <span>
              {value === 'location' ? t('metadata.modeLocation') : t('metadata.modeAll')}
              <small>{value === 'location' ? t('metadata.locationHint') : t('metadata.allHint')}</small>
            </span>
          </label>
        ))}
      </fieldset>
      {single && (
        <p className="split-file">
          <span className="file-name">{single.name}</span>
          {!batch && <span className="file-detail">{preview(0, single)}</span>}
        </p>
      )}

      <div className="row">
        {running ? (
          <button type="button" className="btn" disabled={cancelling} onClick={cancelAll}>
            {cancelling
              ? t('metadata.cancelling')
              : batch.rows.length > 1
                ? t('metadata.cancelAll')
                : t('metadata.cancel')}
          </button>
        ) : (
          <button
            type="button"
            className="btn"
            disabled={!desktop || ready === 0 || generation === null}
            onClick={() => void start()}
          >
            {mode === 'location' ? t('metadata.startLocation') : t('metadata.startAll')}
          </button>
        )}
        {!running && !batch && names.length > 1 && (
          <p className="hint">
            {ready === 0
              ? t('metadata.noneReady')
              : skipped > 0
                ? t('metadata.someReady', { ready, count: names.length })
                : t('metadata.allReady', { count: names.length })}
          </p>
        )}
      </div>

      <StatusLine
        className="job-status"
        ok={batch?.done && single?.outcome ? single.outcome !== 'failed' && single.outcome !== 'cancelled' : undefined}
        text={batch ? (running && cancelling ? t('metadata.cancelling') : metadataStatus(batch.rows, batch.done, t)) : ''}
        urgent={!running || cancelling}
      />
      {rows.length > 1 && (
        <VirtualList
          count={rows.length}
          rowHeight={ROW_HEIGHT}
          height={LIST_HEIGHT}
          label={batch ? t('metadata.queue') : t('metadata.files')}
          renderRow={renderRow}
        />
      )}
      {single?.outcome === 'converted' && single.item !== null && (
        <button type="button" className="btn btn-quiet" onClick={() => void showOutput(0)}>
          {t('metadata.showInFolder')}
        </button>
      )}
      <p role="alert" className="warning" hidden={!notice}>
        {say(notice, t)}
      </p>
    </section>
  );
}
