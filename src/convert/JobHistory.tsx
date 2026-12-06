import { Channel, invoke } from '@tauri-apps/api/core';
import { useCallback, useEffect, useId, useRef, useState } from 'react';
import { describeJob, hasFinished, type HistoryJob, type HistoryView } from './history';
import { advance, type ConvertEvent, type JobState, runningText } from './job';
import { StatusLine } from '../StatusLine';

function errorText(error: unknown, fallback: string) {
  return typeof error === 'string' ? error : fallback;
}

/** Recent conversions, kept across launches, with Retry and Clear. */
export function JobHistory({
  desktop,
  refresh = 0,
}: {
  desktop: boolean;
  /** Changes whenever a conversion elsewhere on the page ends, so the list reloads. */
  refresh?: number;
}) {
  const id = useId();
  const [view, setView] = useState<HistoryView | null>(null);
  const [error, setError] = useState('');
  const [retry, setRetry] = useState<JobState>({ stage: 'idle' });
  // The native ID of the running retry, once Rust has claimed it. Cancel names it.
  const [job, setJob] = useState<number | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const loads = useRef(0);
  const runs = useRef(0);

  const load = useCallback(async () => {
    if (!desktop) return;
    const current = ++loads.current;
    try {
      const next = await invoke<HistoryView>('list_jobs');
      if (current !== loads.current) return;
      setView(next);
      setError('');
    } catch (failure) {
      if (current === loads.current) setError(errorText(failure, 'The job history could not be read.'));
    }
  }, [desktop]);

  useEffect(() => {
    void load();
  }, [load, refresh]);

  const running = retry.stage === 'starting' || retry.stage === 'converting' || retry.stage === 'validating';

  async function retryJob(item: HistoryJob) {
    if (running) return;
    const current = ++runs.current;
    setJob(null);
    setCancelling(false);
    setError('');
    setRetry({ stage: 'starting', name: item.name, fraction: null });
    const channel = new Channel<ConvertEvent>((event) => {
      if (current !== runs.current) return;
      setRetry((state) => advance(state, event));
      if (event.kind === 'finished' || event.kind === 'cancelled' || event.kind === 'failed') {
        setJob(null);
        void load();
      }
    });
    try {
      const claimed = await invoke<number>('retry_conversion', { record: item.id, channel });
      // Cancel shows only while the job runs, so a job that already ended ignores this.
      if (current === runs.current) setJob(claimed);
    } catch (failure) {
      if (current !== runs.current) return;
      setRetry({
        stage: 'ended',
        name: item.name,
        ok: false,
        saved: null,
        message: errorText(failure, 'The conversion could not start.'),
      });
      void load();
    }
  }

  async function cancel() {
    if (job === null) return;
    setCancelling(true);
    try {
      await invoke<boolean>('cancel_conversion', { job });
    } catch (failure) {
      setCancelling(false);
      setError(errorText(failure, 'The conversion could not be cancelled.'));
    }
  }

  async function clear() {
    setError('');
    let failed = '';
    try {
      await invoke<number>('clear_finished_jobs');
    } catch (failure) {
      failed = errorText(failure, 'The job history could not be cleared.');
    }
    // Reloading clears the error, so a failure is shown after it.
    await load();
    if (failed) setError(failed);
  }

  if (!desktop) return null;

  return (
    <section className="panel job-history" aria-labelledby={`${id}-title`}>
      <h3 id={`${id}-title`}>Recent conversions</h3>
      {view?.notice && <p className="warning">{view.notice}</p>}
      {view && view.jobs.length === 0 && <p className="hint">No conversions yet.</p>}
      {view && view.jobs.length > 0 && (
        <ul className="files history" tabIndex={0} aria-label="Recent conversions">
          {view.jobs.map((item) => (
            <li key={item.id} data-state={item.state}>
              <span className="file-name">{item.name}</span>
              <span className="file-detail">{describeJob(item)}</span>
              {item.canRetry && (
                <button
                  type="button"
                  className="btn btn-quiet"
                  disabled={running}
                  aria-label={`Retry ${item.name}`}
                  onClick={() => void retryJob(item)}
                >
                  Retry
                </button>
              )}
            </li>
          ))}
        </ul>
      )}
      {running && (
        <div className="job row">
          <progress
            max={1}
            value={retry.fraction ?? undefined}
            aria-label={`Conversion progress for ${retry.name}`}
          />
          <button type="button" className="btn" disabled={job === null || cancelling} onClick={() => void cancel()}>
            {cancelling ? 'Cancelling…' : 'Cancel'}
          </button>
        </div>
      )}
      <StatusLine
        className="job-status"
        ok={retry.stage === 'ended' ? retry.ok : undefined}
        text={
          running ? (cancelling ? 'Cancelling…' : runningText(retry)) : retry.stage === 'ended' ? retry.message : ''
        }
        urgent={!running || cancelling}
      />
      <div className="row">
        <button
          type="button"
          className="btn btn-quiet"
          disabled={running || !(hasFinished(view) || view?.notice)}
          onClick={() => void clear()}
        >
          Clear finished
        </button>
        <span className="hint">Clearing the list does not touch any files.</span>
      </div>
      <p role="alert" className="warning" hidden={!error}>
        {error}
      </p>
    </section>
  );
}
