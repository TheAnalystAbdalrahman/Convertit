import { Channel, invoke } from '@tauri-apps/api/core';
import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { describeDetail, trackLabel, type FileDetail } from '../convert/inspection';
import { clock, type AudioPreset, type CutMode } from '../convert/job';
import { applyEvent, type BatchEvent, isActive } from '../convert/queue';
import {
  ACCURATE_HINT,
  ACCURATE_PRESETS,
  checkDrafts,
  type Draft,
  FAST_HINT,
  lengthMs,
  MAX_PARTS,
  partStatus,
  type PartRow,
  rangeText,
  splitBlocker,
  splitStatus,
} from './model';
import { StatusLine } from '../StatusLine';

function errorText(error: unknown, fallback: string) {
  return typeof error === 'string' ? error : fallback;
}

/** One split on the page: the file it cuts, a row per part, and Rust's ID for it once
 * Split has answered. */
interface Run {
  name: string;
  rows: PartRow[];
  /** The parts that have ended, in the order they ended, for screen readers. */
  ended: number[];
  job: number | null;
  done: boolean;
}

/** A part as typed, with a key that stays with it when another part is removed. */
type Field = Draft & { key: number };

/**
 * Cuts parts out of one chosen file, each saved as a new file next to it. A fast cut copies
 * the streams; an accurate cut re-encodes the audio. Rust checks the parts again and says
 * why it refuses them; nothing is written until then.
 */
export function SplitPanel({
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
  /** The native selection the details describe. Split names it, so Rust refuses to cut a
   * file chosen since. */
  generation?: number | null;
  names: string[];
  details: (FileDetail | undefined)[];
  /** Why no chosen file can be read, when that is known. */
  unreadable?: string | null;
  /** Called when a split has ended, however it ended. */
  onEnded?: () => void;
}) {
  const id = useId();
  const [fileIndex, setFileIndex] = useState(0);
  const [fields, setFields] = useState<Field[]>([{ key: 0, start: '0:00', end: '' }]);
  const keys = useRef(1);
  const partList = useRef<HTMLOListElement>(null);
  const addButton = useRef<HTMLButtonElement>(null);
  // The place of a part just removed: focus goes to the Remove button now there.
  const removed = useRef<number | null>(null);
  const [accurate, setAccurate] = useState(false);
  const [preset, setPreset] = useState<AudioPreset>('mp3');
  const [picked, setPicked] = useState<number | null>(null);
  const [atOnce, setAtOnce] = useState(1);
  const [batch, setBatch] = useState<Run | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [stopping, setStopping] = useState<ReadonlySet<number>>(new Set());
  const [notice, setNotice] = useState('');
  const run = useRef(0);
  // The run whose start_split has not answered yet. A Cancel then waits for it, because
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

  // A new selection starts again at its first file. A running split keeps going, and the
  // parts typed stay, so the same parts can be cut from another file.
  const [shownSelection, setShownSelection] = useState(selection);
  if (selection !== shownSelection) {
    setShownSelection(selection);
    setFileIndex(0);
    setPicked(null);
    if (batch?.done) setBatch(null);
  }

  const running = batch !== null && !batch.done;
  const index = fileIndex < names.length ? fileIndex : 0;
  const detail = details[index] ?? (unreadable ? { error: unreadable } : undefined);
  const length = lengthMs(detail);
  const tracks = detail && 'summary' in detail ? detail.summary.audio : [];
  const track = tracks.some((item) => item.index === picked) ? picked : (tracks[0]?.index ?? null);
  const checked = checkDrafts(fields, length);
  const reason = splitBlocker(detail, accurate) ?? (typeof checked === 'string' ? checked : null);

  /** Any change to what would be cut clears a finished split's results. */
  function changed() {
    if (batch?.done) setBatch(null);
  }

  function edit(at: number, change: Partial<Draft>) {
    setFields((current) => current.map((field, i) => (i === at ? { ...field, ...change } : field)));
    changed();
  }

  function addPart() {
    // The next part starts where the last one ends.
    setFields((current) => [...current, { key: keys.current++, start: current.at(-1)?.end ?? '', end: '' }]);
    changed();
  }

  function removePart(at: number) {
    removed.current = at;
    setFields((current) => current.filter((_, i) => i !== at));
    changed();
  }

  // Keyboard focus stays in the list after Remove: on the part now in that place, or the
  // last one, or Add part when the one part left cannot be removed.
  useLayoutEffect(() => {
    const at = removed.current;
    removed.current = null;
    if (at === null) return;
    const rows = partList.current?.querySelectorAll('li') ?? [];
    const remove = rows[Math.min(at, rows.length - 1)]?.querySelector('button');
    (remove && !remove.disabled ? remove : addButton.current)?.focus();
  }, [fields]);

  function update(current: number, change: (state: Run) => Run) {
    setBatch((state) => (state && current === run.current ? change(state) : state));
  }

  async function start() {
    if (running || generation === null || reason || typeof checked === 'string') return;
    const current = ++run.current;
    const name = names[index];
    const rows: PartRow[] = checked.map((part, item) => ({
      part,
      cutAt: null,
      row: { name, item, state: { stage: 'waiting' }, outcome: null },
    }));
    setNotice('');
    setCancelling(false);
    setStopping(new Set());
    setBatch({ name, rows, ended: [], job: null, done: false });
    const channel = new Channel<BatchEvent>((message) => {
      if (message.kind === 'done') {
        update(current, (state) => ({ ...state, done: true }));
        if (current === run.current) onEnded?.();
        return;
      }
      const { item, event } = message;
      update(current, (state) => {
        const was = state.rows[item];
        if (!was) return state;
        const now =
          event.kind === 'cutAt'
            ? { ...was, cutAt: { startMs: event.startMs, endMs: event.endMs } }
            : { ...was, row: applyEvent(was.row, event) };
        const ended = was.row.outcome === null && now.row.outcome !== null ? [...state.ended, item] : state.ended;
        return { ...state, rows: state.rows.map((row, at) => (at === item ? now : row)), ended };
      });
    });
    const cut: CutMode = accurate ? { accurate: preset } : 'fast';
    const mine = { run: current, cancel: false };
    pending.current = mine;
    let job: number;
    try {
      job = await invoke<number>('start_split', {
        generation,
        index,
        parts: checked,
        cut,
        track: accurate ? track : null,
        atOnce,
        channel,
      });
    } catch (error) {
      if (current !== run.current) return;
      setBatch(null);
      setNotice(errorText(error, 'The split could not start.'));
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
      setNotice(errorText(error, 'The split could not be cancelled.'));
    }
  }

  function cancelAll() {
    // Acknowledged at once; sent as soon as Rust has the batch.
    setCancelling(true);
    if (pending.current?.run === run.current) pending.current.cancel = true;
    else if (batch?.job != null) void sendCancel(run.current, batch.job);
  }

  async function cancelPart(item: number) {
    if (batch?.job == null) return;
    setStopping((items) => new Set(items).add(item));
    try {
      await invoke<boolean>('cancel_batch_item', { job: batch.job, item });
    } catch (error) {
      setNotice(errorText(error, 'The part could not be cancelled.'));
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

  return (
    <section className="convert-panel split-panel" aria-labelledby={`${id}-title`}>
      <h3 id={`${id}-title`}>Split</h3>
      <p className="hint">
        Each part is saved as a new file next to the original, named after its times, such as talk 1m05s-2m10s.mp4.
      </p>
      <div className="convert-fields">
        {names.length > 1 && (
          <label className="field">
            <span>File to split</span>
            <select
              value={index}
              disabled={running}
              onChange={(event) => {
                setFileIndex(Number(event.target.value));
                setPicked(null);
                changed();
              }}
            >
              {names.map((name, i) => (
                <option key={i} value={i}>
                  {name}
                </option>
              ))}
            </select>
          </label>
        )}
        <p className="split-file">
          <span className="file-name">{names[index]}</span>
          {detail && (
            <span className="file-detail" data-error={'error' in detail || undefined}>
              {describeDetail(detail)}
            </span>
          )}
        </p>
        <fieldset className="presets" disabled={running}>
          <legend>Cut</legend>
          {[
            { value: false, label: 'Fast', hint: FAST_HINT },
            { value: true, label: 'Accurate, audio only', hint: ACCURATE_HINT },
          ].map((item) => (
            <label key={item.label} className="preset">
              <input
                type="radio"
                name={`${id}-cut`}
                checked={accurate === item.value}
                onChange={() => {
                  setAccurate(item.value);
                  changed();
                }}
              />
              <span>
                {item.label}
                <small>{item.hint}</small>
              </span>
            </label>
          ))}
        </fieldset>
        {accurate && (
          <label className="field">
            <span>Format</span>
            <select
              value={preset}
              disabled={running}
              onChange={(event) => {
                setPreset(event.target.value as AudioPreset);
                changed();
              }}
            >
              {ACCURATE_PRESETS.map((item) => (
                <option key={item.value} value={item.value}>
                  {item.label}
                </option>
              ))}
            </select>
          </label>
        )}
        {accurate && tracks.length > 1 && (
          <label className="field">
            <span>Audio track</span>
            <select
              value={track ?? ''}
              disabled={running}
              onChange={(event) => {
                setPicked(Number(event.target.value));
                changed();
              }}
            >
              {tracks.map((item, i) => (
                <option key={item.index} value={item.index}>
                  {`Track ${i + 1}: ${trackLabel(item)}`}
                </option>
              ))}
            </select>
          </label>
        )}
        <fieldset className="split-parts" disabled={running}>
          <legend>Parts</legend>
          <p className="hint">
            {`Times are seconds, m:ss or h:mm:ss, such as 90, 1:05 or 1:05.5.${length === null ? '' : ` The file is ${clock(length)} long.`}`}
          </p>
          <ol ref={partList}>
            {fields.map((field, at) => (
              <li key={field.key}>
                <span className="part-number">{`Part ${at + 1}`}</span>
                <label className="field">
                  <span>Start</span>
                  <input
                    type="text"
                    inputMode="decimal"
                    spellCheck={false}
                    aria-label={`Part ${at + 1} start`}
                    value={field.start}
                    onChange={(event) => edit(at, { start: event.target.value })}
                  />
                </label>
                <label className="field">
                  <span>End</span>
                  <input
                    type="text"
                    inputMode="decimal"
                    spellCheck={false}
                    aria-label={`Part ${at + 1} end`}
                    placeholder={length === null ? undefined : clock(length)}
                    value={field.end}
                    onChange={(event) => edit(at, { end: event.target.value })}
                  />
                </label>
                <button
                  type="button"
                  className="btn btn-quiet"
                  disabled={fields.length === 1}
                  aria-label={`Remove part ${at + 1}`}
                  onClick={() => removePart(at)}
                >
                  Remove
                </button>
              </li>
            ))}
          </ol>
          <button
            type="button"
            className="btn btn-quiet"
            ref={addButton}
            disabled={fields.length >= MAX_PARTS}
            onClick={addPart}
          >
            Add part
          </button>
        </fieldset>
      </div>

      <div className="row">
        {running ? (
          <button type="button" className="btn" disabled={cancelling} onClick={cancelAll}>
            {cancelling ? 'Cancelling…' : 'Cancel all'}
          </button>
        ) : (
          <button
            type="button"
            className="btn"
            disabled={!desktop || generation === null || reason !== null}
            onClick={() => void start()}
          >
            Split
          </button>
        )}
        {!running && reason && <p className="hint">{reason}</p>}
      </div>

      {batch && (
        <ol className="files split-results" aria-label={`Parts of ${batch.name}`}>
          {batch.rows.map((partRow, at) => {
            const { row } = partRow;
            const range = rangeText(partRow.part);
            const text = stopping.has(at) && isActive(row) ? 'Cancelling…' : partStatus(partRow);
            return (
              <li key={at} className="queue-row" data-outcome={row.outcome ?? undefined}>
                <span className="file-name">{range}</span>
                <span className="file-detail">{text}</span>
                {isActive(row) && (
                  <button
                    type="button"
                    className="btn btn-quiet"
                    disabled={batch.job === null || stopping.has(at) || cancelling}
                    aria-label={`Cancel part ${range}`}
                    onClick={() => void cancelPart(at)}
                  >
                    Cancel
                  </button>
                )}
                {row.outcome === 'converted' && (
                  <button
                    type="button"
                    className="btn btn-quiet"
                    aria-label={`Show part ${range} in folder`}
                    onClick={() => void showOutput(at)}
                  >
                    Show in folder
                  </button>
                )}
              </li>
            );
          })}
        </ol>
      )}
      <StatusLine className="job-status" text={batch ? splitStatus(batch.rows, batch.done) : ''} urgent={!running} />
      {/* Each part's ending is read out once, with where a fast cut really runs. */}
      <div role="log" className="visually-hidden">
        {batch?.ended.map((item) => (
          <p key={item}>{`Part ${item + 1}, ${rangeText(batch.rows[item].part)}: ${partStatus(batch.rows[item])}`}</p>
        ))}
      </div>
      <p role="alert" className="warning" hidden={!notice}>
        {notice}
      </p>
    </section>
  );
}
