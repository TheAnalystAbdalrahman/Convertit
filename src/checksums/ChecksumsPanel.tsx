import { Channel, invoke } from '@tauri-apps/api/core';
import { useId, useRef, useState } from 'react';
import { type Message, say, useI18n } from '../i18n/i18n';
import {
  type ChecksumPick,
  type ChecksumUpdate,
  comparison,
  type ExportOutcome,
  expectedHash,
  type FileRow,
  newRunId,
  progress,
  summary,
} from './model';

/** Rust's own words, or `fallback` when the error is not text. */
function errorText(error: unknown, fallback: Message): string | Message {
  return typeof error === 'string' ? error : fallback;
}

/**
 * The Checksums tool: choose files, calculate their SHA-256 with progress and Stop, and
 * compare each with a pasted checksum. Files are only read; paths never leave Rust.
 */
export function ChecksumsPanel({ desktop }: { desktop: boolean }) {
  const { t } = useI18n();
  const expectedId = useId();
  const [rows, setRows] = useState<FileRow[]>([]);
  const [version, setVersion] = useState<number | null>(null);
  const [picking, setPicking] = useState(false);
  const [pickStatus, setPickStatus] = useState<string | Message>('');
  const [running, setRunning] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [bytes, setBytes] = useState({ done: 0, total: 0 });
  const [outcome, setOutcome] = useState<string | Message>('');
  // Only a run that reached every file gets the summary; a stopped or failed one keeps its outcome.
  const [completed, setCompleted] = useState(false);
  const [saving, setSaving] = useState(false);
  const [saveStatus, setSaveStatus] = useState<string | Message>('');
  const [expectedText, setExpectedText] = useState('');
  const run = useRef(0);
  const expected = expectedHash(expectedText);
  const invalidExpected = expectedText.trim() !== '' && expected === null;
  // Files opened from a checksum file are compared with it, not with a pasted checksum.
  const fromList = rows.some((row) => row.listed);

  /** Chooses files, or opens a checksum file and takes the files it lists. */
  async function chooseFiles(command: 'choose_checksum_files' | 'open_checksum_list') {
    if (picking || running || saving) return;
    setPicking(true);
    setPickStatus({ key: 'checksums.waiting' });
    try {
      const pick = await invoke<ChecksumPick>(command);
      if (pick.kind === 'cancelled') {
        setPickStatus({ key: version === null ? 'checksums.noneChosen' : 'checksums.keptCancelled' });
        return;
      }
      const listed = pick.kind === 'listed' ? pick.expected : [];
      setRows(pick.names.map((name, index) => ({ name, sha256: null, error: null, listed: listed[index] ?? null })));
      setVersion(pick.version);
      setOutcome('');
      setCompleted(false);
      setSaveStatus('');
      const count = pick.names.length;
      if (pick.kind === 'listed') {
        const listed: Message = { key: 'checksums.listed', params: { count } };
        const lines = pick.unreadableLines;
        const skipped: Message = { key: 'checksums.linesSkipped', params: { count: lines } };
        setPickStatus(lines ? { key: 'checksums.listedSkipped', params: { listed, skipped } } : listed);
      } else {
        setPickStatus(
          pick.skipped
            ? { key: 'checksums.chosenSkipped', params: { count, skipped: pick.skipped } }
            : { key: 'checksums.chosen', params: { count } },
        );
      }
    } catch (error) {
      const failed = errorText(error, { key: 'checksums.chooseFailed' });
      setPickStatus(version === null ? failed : { key: 'checksums.kept', params: { error: failed } });
    } finally {
      setPicking(false);
    }
  }

  async function calculate() {
    if (version === null || running || picking || saving) return;
    const id = newRunId();
    run.current = id;
    setRunning(true);
    setCancelling(false);
    setBytes({ done: 0, total: 0 });
    setOutcome({ key: 'checksums.calculating' });
    setCompleted(false);
    setSaveStatus('');
    let current: FileRow[] = rows.map((row) => ({ ...row, sha256: null, error: null }));
    setRows(current);
    const channel = new Channel<ChecksumUpdate>((update) => {
      if (id !== run.current) return;
      switch (update.kind) {
        case 'started':
          setBytes({ done: 0, total: update.totalBytes });
          break;
        case 'progress':
          setBytes((value) => ({ ...value, done: update.doneBytes }));
          break;
        case 'file':
          current = current.map((row, index) =>
            index === update.index ? { ...row, sha256: update.sha256, error: update.error } : row,
          );
          setRows(current);
          break;
        case 'done':
          setOutcome(summary(current, null));
          setCompleted(true);
          break;
        case 'cancelled': {
          const hashed = current.filter((row) => row.sha256).length;
          setOutcome({ key: 'checksums.stopped', params: { count: hashed } });
          break;
        }
      }
    });
    try {
      await invoke('compute_checksums', { version, run: id, channel });
    } catch (error) {
      setOutcome(errorText(error, { key: 'checksums.calculateFailed' }));
    } finally {
      if (id === run.current) {
        setRunning(false);
        setCancelling(false);
      }
    }
  }

  /** Saves the checksums found so far as a checksum file where the user chooses. */
  async function save() {
    if (version === null || running || picking || saving) return;
    setSaving(true);
    setSaveStatus({ key: 'checksums.waiting' });
    try {
      const saved = await invoke<ExportOutcome>('export_checksums', { version });
      setSaveStatus(
        saved.kind === 'cancelled'
          ? { key: 'checksums.saveCancelled' }
          : { key: 'checksums.saved', params: { count: saved.count, name: saved.name } },
      );
    } catch (error) {
      setSaveStatus(errorText(error, { key: 'checksums.saveFailed' }));
    } finally {
      setSaving(false);
    }
  }

  async function stop() {
    if (!running || cancelling) return;
    setCancelling(true);
    try {
      await invoke('cancel_checksums', { run: run.current });
    } catch {
      setCancelling(false);
    }
  }

  return (
    <div className="checksums">
      <section className="panel" aria-labelledby="checksums-files-title" aria-busy={picking}>
        <h3 id="checksums-files-title">{t('checksums.filesTitle')}</h3>
        <div className="row">
          <button
            type="button"
            className="btn"
            disabled={!desktop || picking || running || saving}
            onClick={() => void chooseFiles('choose_checksum_files')}
          >
            {t(picking ? 'checksums.choosing' : 'checksums.choose')}
          </button>
          <button
            type="button"
            className="btn btn-quiet"
            disabled={!desktop || picking || running || saving}
            onClick={() => void chooseFiles('open_checksum_list')}
          >
            {t('checksums.openList')}
          </button>
          <p role="status">{say(pickStatus, t)}</p>
        </div>
        <label className="field checksum-expected">
          <span>{t('checksums.expected')}</span>
          <input
            type="text"
            value={expectedText}
            spellCheck={false}
            autoComplete="off"
            disabled={fromList}
            aria-invalid={invalidExpected || undefined}
            aria-describedby={expectedId}
            onChange={(event) => setExpectedText(event.target.value)}
          />
        </label>
        <p id={expectedId} className="hint">
          {t(fromList ? 'checksums.fromList' : invalidExpected ? 'checksums.invalid' : 'checksums.pasteHint')}
        </p>
      </section>

      <section className="panel" aria-labelledby="checksums-results-title" aria-busy={running}>
        <h3 id="checksums-results-title">{t('checksums.resultsTitle')}</h3>
        <div className="row">
          <button
            type="button"
            className="btn"
            disabled={!desktop || version === null || running || picking || saving}
            onClick={() => void calculate()}
          >
            {t(running ? 'checksums.calculating' : 'checksums.calculate')}
          </button>
          {running && (
            <button type="button" className="btn btn-quiet" disabled={cancelling} onClick={() => void stop()}>
              {t(cancelling ? 'checksums.stopping' : 'checksums.stop')}
            </button>
          )}
          {!running && rows.some((row) => row.sha256) && (
            <button
              type="button"
              className="btn btn-quiet"
              disabled={!desktop || picking || saving}
              onClick={() => void save()}
            >
              {t(saving ? 'checksums.saving' : 'checksums.save')}
            </button>
          )}
        </div>
        {running && (
          <div className="job">
            <progress
              max={bytes.total || 1}
              value={bytes.total ? Math.min(bytes.done, bytes.total) : undefined}
              aria-label={t('checksums.progressLabel')}
            />
            <p className="hint">
              {bytes.total ? say(progress(bytes.done, bytes.total), t) : t('checksums.starting')}
            </p>
          </div>
        )}
        <p role="status">{say(completed && !running ? summary(rows, expected) : outcome, t)}</p>
        <p role="status">{say(saveStatus, t)}</p>
        {rows.length > 0 ? (
          <ol className="checksum-list" aria-label={t('checksums.list', { count: rows.length })}>
            {rows.map((row, index) => {
              const compared = comparison(row, expected);
              return (
                <li key={index}>
                  <span className="checksum-name">{row.name}</span>
                  {row.sha256 && <code className="checksum">{row.sha256}</code>}
                  {compared && (
                    <strong className="checksum-compared" data-result={compared}>
                      {t(compared === 'match' ? 'checksums.matches' : 'checksums.mismatches')}
                    </strong>
                  )}
                  {row.error && <span className="checksum-error">{row.error}</span>}
                </li>
              );
            })}
          </ol>
        ) : (
          <p className="hint">{t('checksums.empty')}</p>
        )}
      </section>
    </div>
  );
}
