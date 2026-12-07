import { Channel, invoke } from '@tauri-apps/api/core';
import { useCallback, useEffect, useId, useRef, useState } from 'react';
import { describeJob, hasFinished, type HistoryJob, type HistoryView } from './history';
import { advance, type ConvertEvent, endingText, type JobState, runningText } from './job';
import { type Message, say, useI18n } from '../i18n/i18n';
import { StatusLine } from '../StatusLine';

/** Rust's message as it is, else `fallback`, kept as a message so it is written when shown. */
function errorText(error: unknown, fallback: Message): string | Message {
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
  const { t } = useI18n();
  const [view, setView] = useState<HistoryView | null>(null);
  const [error, setError] = useState<string | Message>('');
  const [retry, setRetry] = useState<JobState>({ stage: 'idle' });
  // Why the last retry could not start, kept apart from the job's own ending, which comes from Rust.
  const [startError, setStartError] = useState<string | Message | null>(null);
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
      if (current === loads.current) setError(errorText(failure, { key: 'history.readFailed' }));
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
    setStartError(null);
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
      setRetry({ stage: 'idle' });
      setStartError(errorText(failure, { key: 'history.startFailed' }));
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
      setError(errorText(failure, { key: 'history.cancelFailed' }));
    }
  }

  async function clear() {
    setError('');
    let failed: string | Message = '';
    try {
      await invoke<number>('clear_finished_jobs');
    } catch (failure) {
      failed = errorText(failure, { key: 'history.clearFailed' });
    }
    // Reloading clears the error, so a failure is shown after it.
    await load();
    if (failed) setError(failed);
  }

  if (!desktop) return null;

  return (
    <section className="panel job-history" aria-labelledby={`${id}-title`}>
      <h3 id={`${id}-title`}>{t('history.title')}</h3>
      {view?.notice && <p className="warning">{view.notice}</p>}
      {view && view.jobs.length === 0 && <p className="hint">{t('history.empty')}</p>}
      {view && view.jobs.length > 0 && (
        <ul className="files history" tabIndex={0} aria-label={t('history.title')}>
          {view.jobs.map((item) => (
            <li key={item.id} data-state={item.state}>
              <span className="file-name">{item.name}</span>
              <span className="file-detail">{describeJob(item, t)}</span>
              {item.canRetry && (
                <button
                  type="button"
                  className="btn btn-quiet"
                  disabled={running}
                  aria-label={t('history.retryNamed', { name: item.name })}
                  onClick={() => void retryJob(item)}
                >
                  {t('history.retry')}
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
            aria-label={t('history.progress', { name: retry.name })}
          />
          <button type="button" className="btn" disabled={job === null || cancelling} onClick={() => void cancel()}>
            {cancelling ? t('history.cancelling') : t('history.cancel')}
          </button>
        </div>
      )}
      <StatusLine
        className="job-status"
        ok={startError !== null ? false : retry.stage === 'ended' ? retry.ok : undefined}
        text={
          running
            ? cancelling
              ? t('history.cancelling')
              : runningText(retry, t)
            : startError !== null
              ? say(startError, t)
              : retry.stage === 'ended'
                ? endingText(retry.ending, t)
                : ''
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
          {t('history.clearFinished')}
        </button>
        <span className="hint">{t('history.clearHint')}</span>
      </div>
      <p role="alert" className="warning" hidden={!error}>
        {say(error, t)}
      </p>
    </section>
  );
}
