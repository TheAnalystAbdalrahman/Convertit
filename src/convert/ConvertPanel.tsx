import { Channel, invoke } from '@tauri-apps/api/core';
import { useId, useRef, useState } from 'react';
import type { FileDetail } from './inspection';
import { trackLabel } from './inspection';
import {
  advance,
  blocker,
  type ConvertEvent,
  type JobState,
  PRESETS,
  type Preset,
  runningText,
} from './job';

function errorText(error: unknown, fallback: string) {
  return typeof error === 'string' ? error : fallback;
}

/** Converts one chosen file at a time, with progress, Cancel and Show in folder. */
export function ConvertPanel({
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
  /** The native selection the details describe. Start names it, so Rust refuses to apply
   * these choices to files chosen since. */
  generation?: number | null;
  names: string[];
  details: (FileDetail | undefined)[];
  /** Why no chosen file can be read, when that is known. */
  unreadable?: string | null;
  /** Called when a job ends, once Rust has recorded how. */
  onEnded?: () => void;
}) {
  const id = useId();
  const [fileIndex, setFileIndex] = useState(0);
  const [preset, setPreset] = useState<Preset>('mp3');
  const [track, setTrack] = useState<number | null>(null);
  const [job, setJob] = useState<JobState>({ stage: 'idle' });
  const [cancelling, setCancelling] = useState(false);
  const [notice, setNotice] = useState('');
  const run = useRef(0);
  // The run whose start_conversion has not answered yet. A Cancel then waits for it,
  // because Rust claims the job only when that call runs.
  const pending = useRef<{ run: number; cancel: boolean } | null>(null);
  // The native ID of each run's job. Cancel names it, so a late Cancel cannot stop a
  // newer job.
  const jobs = useRef(new Map<number, number>());

  // A new selection starts again at its first file and that file's first track. A running
  // job keeps going: the panel is not remounted.
  const [shownSelection, setShownSelection] = useState(selection);
  if (selection !== shownSelection) {
    setShownSelection(selection);
    setFileIndex(0);
    setTrack(null);
  }

  const index = fileIndex < names.length ? fileIndex : 0;
  const detail = details[index] ?? (unreadable ? { error: unreadable } : undefined);
  const tracks = detail && 'summary' in detail ? detail.summary.audio : [];
  const chosenTrack = tracks.some((item) => item.index === track) ? track : (tracks[0]?.index ?? null);
  const reason = blocker(detail, preset, chosenTrack);
  const running = job.stage === 'starting' || job.stage === 'converting' || job.stage === 'validating';

  async function start() {
    if (running || reason || generation === null) return;
    const current = ++run.current;
    // Only the newest run can be cancelled.
    jobs.current.clear();
    const name = names[index];
    setNotice('');
    setCancelling(false);
    setJob({ stage: 'starting', name, fraction: null });
    const channel = new Channel<ConvertEvent>((event) => {
      if (event.kind === 'finished' || event.kind === 'cancelled' || event.kind === 'failed') onEnded?.();
      if (current === run.current) setJob((state) => advance(state, event));
    });
    const mine = { run: current, cancel: false };
    pending.current = mine;
    try {
      const job = await invoke<number>('start_conversion', {
        index,
        generation,
        preset,
        track: chosenTrack,
        channel,
      });
      jobs.current.set(current, job);
    } catch (error) {
      if (current !== run.current) return;
      setJob({
        stage: 'ended',
        name,
        ok: false,
        saved: null,
        message: errorText(error, 'The conversion could not start.'),
      });
      return;
    } finally {
      // An older run answering late must not clear a newer run's pending start.
      if (pending.current === mine) pending.current = null;
    }
    if (mine.cancel && current === run.current) void sendCancel(current);
  }

  async function sendCancel(current: number) {
    const job = jobs.current.get(current);
    if (job === undefined) return;
    try {
      await invoke<boolean>('cancel_conversion', { job });
    } catch (error) {
      if (current !== run.current) return;
      setCancelling(false);
      setNotice(errorText(error, 'The conversion could not be cancelled.'));
    }
  }

  function cancel() {
    // Acknowledged at once; sent as soon as Rust has the job.
    setCancelling(true);
    if (pending.current?.run === run.current) pending.current.cancel = true;
    else void sendCancel(run.current);
  }

  async function showOutput() {
    setNotice('');
    try {
      await invoke('show_conversion_output');
    } catch (error) {
      setNotice(errorText(error, 'The folder could not be opened.'));
    }
  }

  if (names.length === 0) return null;

  return (
    <section className="convert-panel" aria-labelledby={`${id}-title`}>
      <h3 id={`${id}-title`}>Convert</h3>
      <div className="convert-fields">
        {names.length > 1 && (
          <label className="field">
            <span>File</span>
            <select
              value={index}
              disabled={running}
              onChange={(event) => {
                setFileIndex(Number(event.target.value));
                setTrack(null);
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
        <fieldset className="presets" disabled={running}>
          <legend>Format</legend>
          {PRESETS.map((item) => (
            <label key={item.value} className="preset">
              <input
                type="radio"
                name={`${id}-preset`}
                value={item.value}
                checked={preset === item.value}
                onChange={() => setPreset(item.value)}
              />
              <span>
                {item.label}
                <small>{item.hint}</small>
              </span>
            </label>
          ))}
        </fieldset>
        {tracks.length > 1 && (
          <label className="field">
            <span>Audio track</span>
            <select
              value={chosenTrack ?? ''}
              disabled={running}
              onChange={(event) => setTrack(Number(event.target.value))}
            >
              {tracks.map((item, i) => (
                <option key={item.index} value={item.index}>
                  {`Track ${i + 1}: ${trackLabel(item)}`}
                </option>
              ))}
            </select>
          </label>
        )}
      </div>

      <div className="row">
        {running ? (
          <button type="button" className="btn" disabled={cancelling} onClick={cancel}>
            {cancelling ? 'Cancelling…' : 'Cancel'}
          </button>
        ) : (
          <button
            type="button"
            className="btn"
            disabled={!desktop || reason !== null || generation === null}
            onClick={() => void start()}
          >
            Convert
          </button>
        )}
        {!running && reason && <p className="hint">{reason}</p>}
      </div>

      {running && (
        <div className="job">
          <progress
            max={1}
            value={job.fraction ?? undefined}
            aria-label={`Conversion progress for ${job.name}`}
          />
        </div>
      )}
      <p role="status" className="job-status" data-ok={job.stage === 'ended' ? job.ok : undefined}>
        {running ? (cancelling ? 'Cancelling…' : runningText(job)) : job.stage === 'ended' ? job.message : ''}
      </p>
      {job.stage === 'ended' && job.saved && (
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
