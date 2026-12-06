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
  names,
  details,
}: {
  desktop: boolean;
  names: string[];
  details: (FileDetail | undefined)[];
}) {
  const id = useId();
  const [fileIndex, setFileIndex] = useState(0);
  const [preset, setPreset] = useState<Preset>('mp3');
  const [track, setTrack] = useState<number | null>(null);
  const [job, setJob] = useState<JobState>({ stage: 'idle' });
  const [cancelling, setCancelling] = useState(false);
  const [notice, setNotice] = useState('');
  const run = useRef(0);

  const index = fileIndex < names.length ? fileIndex : 0;
  const detail = details[index];
  const tracks = detail && 'summary' in detail ? detail.summary.audio : [];
  const chosenTrack = tracks.some((item) => item.index === track) ? track : (tracks[0]?.index ?? null);
  const reason = blocker(detail, preset, chosenTrack);
  const running = job.stage === 'starting' || job.stage === 'converting' || job.stage === 'validating';

  async function start() {
    if (running || reason) return;
    const current = ++run.current;
    const name = names[index];
    setNotice('');
    setCancelling(false);
    setJob({ stage: 'starting', name, fraction: null });
    const channel = new Channel<ConvertEvent>((event) => {
      if (current === run.current) setJob((state) => advance(state, event));
    });
    try {
      await invoke('start_conversion', { index, preset, track: chosenTrack, channel });
    } catch (error) {
      if (current !== run.current) return;
      setJob({
        stage: 'ended',
        name,
        ok: false,
        saved: null,
        message: errorText(error, 'The conversion could not start.'),
      });
    }
  }

  async function cancel() {
    setCancelling(true);
    try {
      await invoke<boolean>('cancel_conversion');
    } catch (error) {
      setCancelling(false);
      setNotice(errorText(error, 'The conversion could not be cancelled.'));
    }
  }

  async function showOutput() {
    try {
      await invoke('show_conversion_output');
    } catch (error) {
      setNotice(errorText(error, 'The folder could not be opened.'));
    }
  }

  if (names.length === 0) return null;

  return (
    <section className="convert-panel" aria-labelledby={`${id}-title`} aria-busy={running}>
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
          <button type="button" className="btn" disabled={cancelling} onClick={() => void cancel()}>
            {cancelling ? 'Cancelling…' : 'Cancel'}
          </button>
        ) : (
          <button
            type="button"
            className="btn"
            disabled={!desktop || reason !== null}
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
      {notice && <p className="warning">{notice}</p>}
    </section>
  );
}
