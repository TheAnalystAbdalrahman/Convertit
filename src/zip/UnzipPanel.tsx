import { Channel, invoke } from '@tauri-apps/api/core';
import { useId, useRef, useState } from 'react';
import type { ConvertEvent } from '../convert/job';
import { type Message, say, useI18n } from '../i18n/i18n';
import { StatusLine } from '../StatusLine';
import { type ArchivePick, type ZipState, unzipStatus, zipAdvance } from './model';

/** Rust's own message when it sent one, else `fallback`, kept as a message so it follows a
 * change of language. */
function errorText(error: unknown, fallback: Message): string | Message {
  return typeof error === 'string' ? error : fallback;
}

/**
 * Unpacks one chosen Zip or 7z archive into a new folder next to it. The archive is chosen
 * here, separately from the other tools, and is only read.
 */
export function UnzipPanel({ desktop }: { desktop: boolean }) {
  const { t } = useI18n();
  const id = useId();
  // The chosen archive's name, and Rust's version of the choice, which Unpack names.
  const [archive, setArchive] = useState<{ name: string; version: number } | null>(null);
  const [picking, setPicking] = useState(false);
  const [unzip, setUnzip] = useState<ZipState>({ stage: 'idle' });
  // The running unpacking's job ID, once Rust has claimed it. Cancel names it.
  const [job, setJob] = useState<number | null>(null);
  // The last unpacking started: its archive's name and, once claimed, its job ID.
  const [run, setRun] = useState<{ name: string; job: number | null } | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [notice, setNotice] = useState<string | Message>('');
  const runs = useRef(0);
  const running = unzip.stage === 'running';

  async function pick() {
    if (picking || running) return;
    setPicking(true);
    setNotice('');
    try {
      const outcome = await invoke<ArchivePick>('choose_archive');
      if (outcome.kind === 'chosen') {
        setArchive({ name: outcome.name, version: outcome.version });
        // A finished unpacking's outcome no longer describes the choice.
        if (unzip.stage === 'ended') setUnzip({ stage: 'idle' });
      }
    } catch (error) {
      setNotice(errorText(error, { key: 'unzip.pickFailed' }));
    } finally {
      setPicking(false);
    }
  }

  async function start() {
    if (running || archive === null) return;
    const current = ++runs.current;
    setRun({ name: archive.name, job: null });
    setNotice('');
    setJob(null);
    setCancelling(false);
    setUnzip({ stage: 'running', step: 'packing', fraction: null });
    const channel = new Channel<ConvertEvent>((event) => {
      if (current !== runs.current) return;
      setUnzip((state) => zipAdvance(state, event));
      if (event.kind === 'finished' || event.kind === 'cancelled' || event.kind === 'failed' || event.kind === 'skipped') {
        setJob(null);
      }
    });
    try {
      const claimed = await invoke<number>('start_unzip', { version: archive.version, channel });
      // Cancel shows only while unpacking runs, so one that already ended ignores this.
      if (current === runs.current) {
        setJob(claimed);
        setRun((last) => last && { ...last, job: claimed });
      }
    } catch (error) {
      if (current !== runs.current) return;
      if (typeof error === 'string') {
        // Rust's refusal ends this run in the status line, in Rust's own words.
        setUnzip({ stage: 'ended', ending: { kind: 'failed', message: error, cleaned: true } });
      } else {
        // Without words from Rust, the notice says it, in the language shown.
        setUnzip({ stage: 'idle' });
        setNotice({ key: 'unzip.startFailed' });
      }
    }
  }

  async function cancel() {
    if (job === null) return;
    setCancelling(true);
    try {
      await invoke<boolean>('cancel_conversion', { job });
    } catch (error) {
      setCancelling(false);
      setNotice(errorText(error, { key: 'unzip.cancelFailed' }));
    }
  }

  async function showOutput() {
    if (run?.job == null) return;
    setNotice('');
    try {
      await invoke('show_conversion_output', { job: run.job });
    } catch (error) {
      setNotice(errorText(error, { key: 'unzip.folderFailed' }));
    }
  }

  const finished = unzip.stage === 'ended' && unzip.ending.kind === 'finished';

  return (
    <section className="convert-panel" aria-labelledby={`${id}-title`}>
      <h3 id={`${id}-title`}>{t('unzip.title')}</h3>
      <p className="hint">{t('unzip.intro')}</p>
      <div className="row">
        <button type="button" className="btn" disabled={!desktop || picking || running} onClick={() => void pick()}>
          {t('unzip.choose')}
        </button>
      </div>
      <p className="hint">{archive ? t('unzip.chosen', { name: archive.name }) : t('unzip.none')}</p>

      <div className="row">
        {running ? (
          <button type="button" className="btn" disabled={job === null || cancelling} onClick={() => void cancel()}>
            {cancelling ? t('unzip.cancelling') : t('unzip.cancel')}
          </button>
        ) : (
          <button
            type="button"
            className="btn"
            disabled={!desktop || picking || archive === null}
            onClick={() => void start()}
          >
            {t('unzip.start')}
          </button>
        )}
      </div>

      {running && (
        <div className="job">
          <progress max={1} value={unzip.fraction ?? undefined} aria-label={t('unzip.progress')} />
        </div>
      )}
      <StatusLine
        className="job-status"
        ok={unzip.stage === 'ended' ? finished : undefined}
        text={running && cancelling ? t('unzip.cancelling') : unzipStatus(unzip, run?.name ?? '', t)}
        urgent={!running || cancelling}
      />
      {finished && run?.job != null && (
        <button type="button" className="btn btn-quiet" onClick={() => void showOutput()}>
          {t('unzip.showInFolder')}
        </button>
      )}
      <p role="alert" className="warning" hidden={!notice}>
        {say(notice, t)}
      </p>
    </section>
  );
}
