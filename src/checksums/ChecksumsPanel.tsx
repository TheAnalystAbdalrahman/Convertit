import { Channel, invoke } from '@tauri-apps/api/core';
import { useId, useRef, useState } from 'react';
import {
  type ChecksumPick,
  type ChecksumUpdate,
  comparison,
  type ExportOutcome,
  expectedHash,
  type FileRow,
  newRunId,
  progressText,
  summaryText,
} from './model';

function errorText(error: unknown, fallback: string) {
  return typeof error === 'string' ? error : fallback;
}

const files = (count: number) => `${count} file${count === 1 ? '' : 's'}`;

/**
 * The Checksums tool: choose files, calculate their SHA-256 with progress and Stop, and
 * compare each with a pasted checksum. Files are only read; paths never leave Rust.
 */
export function ChecksumsPanel({ desktop }: { desktop: boolean }) {
  const expectedId = useId();
  const [rows, setRows] = useState<FileRow[]>([]);
  const [version, setVersion] = useState<number | null>(null);
  const [picking, setPicking] = useState(false);
  const [pickStatus, setPickStatus] = useState('');
  const [running, setRunning] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [bytes, setBytes] = useState({ done: 0, total: 0 });
  const [outcome, setOutcome] = useState('');
  // Only a run that reached every file gets the summary; a stopped or failed one keeps its outcome.
  const [completed, setCompleted] = useState(false);
  const [saving, setSaving] = useState(false);
  const [saveStatus, setSaveStatus] = useState('');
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
    setPickStatus('Waiting for the file dialog…');
    try {
      const pick = await invoke<ChecksumPick>(command);
      if (pick.kind === 'cancelled') {
        setPickStatus(version === null ? 'Dialog cancelled. No files chosen.' : 'Dialog cancelled. Previous files kept.');
        return;
      }
      const listed = pick.kind === 'listed' ? pick.expected : [];
      setRows(pick.names.map((name, index) => ({ name, sha256: null, error: null, listed: listed[index] ?? null })));
      setVersion(pick.version);
      setOutcome('');
      setCompleted(false);
      setSaveStatus('');
      if (pick.kind === 'listed') {
        const lines = pick.unreadableLines;
        const skipped = lines ? ` ${lines} line${lines === 1 ? ' was' : 's were'} not understood and skipped.` : '';
        setPickStatus(`The checksum file lists ${files(pick.names.length)}.${skipped}`);
      } else {
        setPickStatus(`${files(pick.names.length)} chosen.${pick.skipped ? ` ${pick.skipped}.` : ''}`);
      }
    } catch (error) {
      const kept = version === null ? '' : ' Previous files kept.';
      setPickStatus(`${errorText(error, 'Could not choose files.')}${kept}`);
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
    setOutcome('Calculating…');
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
          setOutcome(summaryText(current, null));
          setCompleted(true);
          break;
        case 'cancelled': {
          const hashed = current.filter((row) => row.sha256).length;
          setOutcome(`Stopped. ${files(hashed)} finished before you stopped.`);
          break;
        }
      }
    });
    try {
      await invoke('compute_checksums', { version, run: id, channel });
    } catch (error) {
      setOutcome(errorText(error, 'The checksums could not be calculated.'));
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
    setSaveStatus('Waiting for the file dialog…');
    try {
      const saved = await invoke<ExportOutcome>('export_checksums', { version });
      setSaveStatus(
        saved.kind === 'cancelled'
          ? 'Dialog cancelled. Nothing was saved.'
          : `Saved the checksums of ${files(saved.count)} in ${saved.name}.`,
      );
    } catch (error) {
      setSaveStatus(errorText(error, 'The checksum list could not be saved.'));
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
        <h3 id="checksums-files-title">Files to check</h3>
        <div className="row">
          <button
            type="button"
            className="btn"
            disabled={!desktop || picking || running || saving}
            onClick={() => void chooseFiles('choose_checksum_files')}
          >
            {picking ? 'Choosing…' : 'Choose files'}
          </button>
          <button
            type="button"
            className="btn btn-quiet"
            disabled={!desktop || picking || running || saving}
            onClick={() => void chooseFiles('open_checksum_list')}
          >
            Open checksum file
          </button>
          <p role="status">{pickStatus}</p>
        </div>
        <label className="field checksum-expected">
          <span>Expected SHA-256 (optional)</span>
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
          {fromList
            ? 'Each file is compared with the checksum the checksum file lists for it.'
            : invalidExpected
            ? 'A SHA-256 checksum has 64 characters, using 0 to 9 and a to f.'
            : 'Paste a checksum to compare each file with it. Case and spaces around it are ignored.'}
        </p>
      </section>

      <section className="panel" aria-labelledby="checksums-results-title" aria-busy={running}>
        <h3 id="checksums-results-title">Checksums</h3>
        <div className="row">
          <button
            type="button"
            className="btn"
            disabled={!desktop || version === null || running || picking || saving}
            onClick={() => void calculate()}
          >
            {running ? 'Calculating…' : 'Calculate checksums'}
          </button>
          {running && (
            <button type="button" className="btn btn-quiet" disabled={cancelling} onClick={() => void stop()}>
              {cancelling ? 'Stopping…' : 'Stop'}
            </button>
          )}
          {!running && rows.some((row) => row.sha256) && (
            <button
              type="button"
              className="btn btn-quiet"
              disabled={!desktop || picking || saving}
              onClick={() => void save()}
            >
              {saving ? 'Saving…' : 'Save checksum list'}
            </button>
          )}
        </div>
        {running && (
          <div className="job">
            <progress
              max={bytes.total || 1}
              value={bytes.total ? Math.min(bytes.done, bytes.total) : undefined}
              aria-label="Checksum progress"
            />
            <p className="hint">{bytes.total ? progressText(bytes.done, bytes.total) : 'Starting…'}</p>
          </div>
        )}
        <p role="status">{completed && !running ? summaryText(rows, expected) : outcome}</p>
        <p role="status">{saveStatus}</p>
        {rows.length > 0 ? (
          <ol className="checksum-list" aria-label={`Checksums, ${files(rows.length)}`}>
            {rows.map((row, index) => {
              const compared = comparison(row, expected);
              return (
                <li key={index}>
                  <span className="checksum-name">{row.name}</span>
                  {row.sha256 && <code className="checksum">{row.sha256}</code>}
                  {compared && (
                    <strong className="checksum-compared" data-result={compared}>
                      {compared === 'match' ? 'Matches' : 'Does not match'}
                    </strong>
                  )}
                  {row.error && <span className="checksum-error">{row.error}</span>}
                </li>
              );
            })}
          </ol>
        ) : (
          <p className="hint">Choose files to calculate their SHA-256 checksums. Files are only read, never changed.</p>
        )}
      </section>
    </div>
  );
}
