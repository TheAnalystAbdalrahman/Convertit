import { Channel, invoke } from '@tauri-apps/api/core';
import { useId, useRef, useState } from 'react';
import type { ConvertEvent } from '../convert/job';
import { type Message, say, useI18n } from '../i18n/i18n';
import { StatusLine } from '../StatusLine';
import { type ZipItem, type ZipPick, type ZipState, zipAdvance, zipStatus } from './model';

/** Rust's own message when it sent one, else `fallback`, kept as a message so it follows a
 * change of language. */
function errorText(error: unknown, fallback: Message): string | Message {
  return typeof error === 'string' ? error : fallback;
}

/**
 * Packs chosen files and folders into one zip next to the first of them. The files and
 * folders are chosen here, separately from the other tools, and are only read.
 */
export function ZipPanel({ desktop }: { desktop: boolean }) {
  const { t } = useI18n();
  const id = useId();
  const [items, setItems] = useState<ZipItem[]>([]);
  // Rust's version of the choice; Zip names it, so Rust refuses a choice changed since.
  const [version, setVersion] = useState<number | null>(null);
  const [skipped, setSkipped] = useState<string | null>(null);
  const [picking, setPicking] = useState(false);
  const [zip, setZip] = useState<ZipState>({ stage: 'idle' });
  // The running zip's job ID, once Rust has claimed it. Cancel names it.
  const [job, setJob] = useState<number | null>(null);
  // The last zip started: the item it is saved next to and, once claimed, its job ID.
  const [run, setRun] = useState<{ first: string; job: number | null } | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [notice, setNotice] = useState<string | Message>('');
  const runs = useRef(0);
  const running = zip.stage === 'running';

  function chosen(next: ZipItem[], nextVersion: number, nextSkipped: string | null) {
    setItems(next);
    setVersion(nextVersion);
    setSkipped(nextSkipped);
    // A finished zip's outcome no longer describes a changed list. A pick that kept nothing
    // leaves the choice, and so its version, as it was.
    if (zip.stage === 'ended' && nextVersion !== version) setZip({ stage: 'idle' });
  }

  async function pick(folders: boolean) {
    if (picking || running) return;
    setPicking(true);
    setNotice('');
    try {
      const outcome = await invoke<ZipPick>('choose_zip_items', { folders, add: true });
      if (outcome.kind === 'chosen') chosen(outcome.items, outcome.version, outcome.skipped);
    } catch (error) {
      setNotice(errorText(error, { key: 'zip.pickFailed' }));
    } finally {
      setPicking(false);
    }
  }

  async function clear() {
    if (picking || running) return;
    setNotice('');
    try {
      chosen([], await invoke<number>('clear_zip_items'), null);
    } catch (error) {
      setNotice(errorText(error, { key: 'zip.clearFailed' }));
    }
  }

  async function start() {
    if (running || version === null || items.length === 0) return;
    const current = ++runs.current;
    setRun({ first: items[0].name, job: null });
    setNotice('');
    setJob(null);
    setCancelling(false);
    setZip({ stage: 'running', step: 'packing', fraction: null });
    const channel = new Channel<ConvertEvent>((event) => {
      if (current !== runs.current) return;
      setZip((state) => zipAdvance(state, event));
      if (event.kind === 'finished' || event.kind === 'cancelled' || event.kind === 'failed' || event.kind === 'skipped') {
        setJob(null);
      }
    });
    try {
      const claimed = await invoke<number>('start_zip', { version, channel });
      // Cancel shows only while the zip runs, so one that already ended ignores this.
      if (current === runs.current) {
        setJob(claimed);
        setRun((last) => last && { ...last, job: claimed });
      }
    } catch (error) {
      if (current !== runs.current) return;
      if (typeof error === 'string') {
        // Rust's refusal ends this zip in the status line, in Rust's own words.
        setZip({ stage: 'ended', ending: { kind: 'failed', message: error, cleaned: true } });
      } else {
        // Without words from Rust, the notice says it, in the language shown.
        setZip({ stage: 'idle' });
        setNotice({ key: 'zip.startFailed' });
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
      setNotice(errorText(error, { key: 'zip.cancelFailed' }));
    }
  }

  async function showOutput() {
    if (run?.job == null) return;
    setNotice('');
    try {
      await invoke('show_conversion_output', { job: run.job });
    } catch (error) {
      setNotice(errorText(error, { key: 'zip.folderFailed' }));
    }
  }

  const finished = zip.stage === 'ended' && zip.ending.kind === 'finished';
  const busy = !desktop || picking || running;

  return (
    <section className="convert-panel" aria-labelledby={`${id}-title`}>
      <h3 id={`${id}-title`}>{t('zip.title')}</h3>
      <p className="hint">{t('zip.intro')}</p>
      <div className="row">
        <button type="button" className="btn" disabled={busy} onClick={() => void pick(false)}>
          {t('zip.addFiles')}
        </button>
        <button type="button" className="btn" disabled={busy} onClick={() => void pick(true)}>
          {t('zip.addFolders')}
        </button>
        <button type="button" className="btn btn-quiet" disabled={busy || items.length === 0} onClick={() => void clear()}>
          {t('zip.clear')}
        </button>
      </div>
      {skipped && <p className="hint">{skipped}</p>}
      {items.length > 0 ? (
        <ol className="files" tabIndex={0} aria-label={t('zip.items', { count: items.length })}>
          {items.map((item, index) => (
            <li key={index}>
              <span className="file-name">{item.name}</span>
              <span className="file-detail">{item.folder ? t('zip.folder') : t('zip.file')}</span>
            </li>
          ))}
        </ol>
      ) : (
        <p className="hint">{t('zip.none')}</p>
      )}

      <div className="row">
        {running ? (
          <button type="button" className="btn" disabled={job === null || cancelling} onClick={() => void cancel()}>
            {cancelling ? t('zip.cancelling') : t('zip.cancel')}
          </button>
        ) : (
          <button
            type="button"
            className="btn"
            disabled={!desktop || picking || version === null || items.length === 0}
            onClick={() => void start()}
          >
            {t('zip.start')}
          </button>
        )}
      </div>

      {running && (
        <div className="job">
          <progress max={1} value={zip.fraction ?? undefined} aria-label={t('zip.progress')} />
        </div>
      )}
      <StatusLine
        className="job-status"
        ok={zip.stage === 'ended' ? finished : undefined}
        text={running && cancelling ? t('zip.cancelling') : zipStatus(zip, run?.first ?? '', t)}
        urgent={!running || cancelling}
      />
      {finished && run?.job != null && (
        <button type="button" className="btn btn-quiet" onClick={() => void showOutput()}>
          {t('zip.showInFolder')}
        </button>
      )}
      <p role="alert" className="warning" hidden={!notice}>
        {say(notice, t)}
      </p>
    </section>
  );
}
