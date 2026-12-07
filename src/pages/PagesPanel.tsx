import { Channel, invoke } from '@tauri-apps/api/core';
import { useId, useRef, useState } from 'react';
import { describeDetail, type FileDetail } from '../convert/inspection';
import type { ConvertEvent } from '../convert/job';
import { StatusLine } from '../StatusLine';
import {
  ACTIONS,
  editOf,
  outputName,
  pagesAdvance,
  pagesText,
  planPages,
  TURNS,
  type PageAction,
  type PagesState,
  type Turn,
} from './model';
import { say, useI18n } from '../i18n/i18n';

function errorText(error: unknown, fallback: string) {
  return typeof error === 'string' ? error : fallback;
}

function pageCount(pages: number) {
  return pages === 1 ? '1 page' : `${pages.toLocaleString('en-US')} pages`;
}

/**
 * Rotates, deletes or extracts pages of one chosen PDF into a new PDF next to it. Rust
 * checks the pages again and says why it refuses them; nothing is written until then.
 */
export function PagesPanel({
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
  /** The native selection the details describe. Pages names it, so Rust refuses to change
   * a file chosen since. */
  generation?: number | null;
  names: string[];
  details: (FileDetail | undefined)[];
  /** Why no chosen file can be read, when that is known. */
  unreadable?: string | null;
  /** Called when a change has ended, however it ended. */
  onEnded?: () => void;
}) {
  const { t } = useI18n();
  const id = useId();
  const [fileIndex, setFileIndex] = useState(0);
  const [action, setAction] = useState<PageAction>('rotate');
  const [turn, setTurn] = useState<Turn>(90);
  const [typed, setTyped] = useState('');
  const [state, setState] = useState<PagesState>({ stage: 'idle' });
  // The native ID of the running change, once Rust has claimed it. Cancel names it.
  const [job, setJob] = useState<number | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [notice, setNotice] = useState('');
  // The file of the last change started and, once claimed, its job ID.
  const [run, setRun] = useState<{ name: string; job: number | null } | null>(null);
  const runs = useRef(0);
  const running = state.stage === 'running';

  // A new selection starts again at its first file. A running change keeps going, and the
  // pages typed stay.
  const [shownSelection, setShownSelection] = useState(selection);
  if (selection !== shownSelection) {
    setShownSelection(selection);
    setFileIndex(0);
    if (!running) setState({ stage: 'idle' });
  }

  /** Any change to what would be made clears a finished change's result. */
  function changed() {
    if (state.stage === 'ended') setState({ stage: 'idle' });
  }

  const index = fileIndex < names.length ? fileIndex : 0;
  const name = names[index] ?? '';
  const detail = details[index] ?? (unreadable ? { error: unreadable } : undefined);
  const pdf = detail && 'pdf' in detail ? detail.pdf : null;
  const plan = pdf ? planPages(action, typed, pdf.pages) : null;
  const reason = !detail
    ? 'Wait until this file has been read.'
    : 'error' in detail
      ? detail.error
      : !pdf
        ? 'Choose a PDF to change its pages.'
        : null;
  const pagesError = plan && 'error' in plan ? plan.error : null;
  const chosen = ACTIONS.find((item) => item.value === action)!;

  async function start() {
    if (running || generation === null || reason || !plan || 'error' in plan) return;
    const current = ++runs.current;
    setRun({ name, job: null });
    setNotice('');
    setJob(null);
    setCancelling(false);
    setState({ stage: 'running', step: 'reading' });
    const channel = new Channel<ConvertEvent>((event) => {
      if (current !== runs.current) return;
      setState((now) => pagesAdvance(now, event));
      if (event.kind === 'finished' || event.kind === 'cancelled' || event.kind === 'failed' || event.kind === 'skipped') {
        setJob(null);
        onEnded?.();
      }
    });
    try {
      const claimed = await invoke<number>('start_pdf_edit', {
        generation,
        index,
        edit: editOf(action, turn),
        pages: typed,
        channel,
      });
      // Cancel shows only while the change runs, so one that already ended ignores this.
      if (current === runs.current) {
        setJob(claimed);
        setRun((last) => last && { ...last, job: claimed });
      }
    } catch (error) {
      if (current !== runs.current) return;
      setState({ stage: 'ended', ok: false, saved: null, message: errorText(error, 'The change could not start.') });
    }
  }

  async function cancel() {
    if (job === null) return;
    setCancelling(true);
    try {
      await invoke<boolean>('cancel_conversion', { job });
    } catch (error) {
      setCancelling(false);
      setNotice(errorText(error, 'The change could not be cancelled.'));
    }
  }

  async function showOutput() {
    if (run?.job == null) return;
    setNotice('');
    try {
      await invoke('show_conversion_output', { job: run.job });
    } catch (error) {
      setNotice(errorText(error, 'The folder could not be opened.'));
    }
  }

  if (names.length === 0) return null;

  return (
    <section className="convert-panel pages-panel" aria-labelledby={`${id}-title`}>
      <h3 id={`${id}-title`}>Pages</h3>
      <p className="hint">
        The new PDF is saved next to the original, which is never changed. Pages are not re-rendered:
        their content is copied as it is.
      </p>
      <div className="convert-fields">
        {names.length > 1 && (
          <label className="field">
            <span>PDF to change</span>
            <select
              value={index}
              disabled={running}
              onChange={(event) => {
                setFileIndex(Number(event.target.value));
                changed();
              }}
            >
              {names.map((item, i) => (
                <option key={i} value={i}>
                  {item}
                </option>
              ))}
            </select>
          </label>
        )}
        <p className="split-file">
          <span className="file-name">{name}</span>
          {detail && (
            <span className="file-detail" data-error={'error' in detail || undefined}>
              {describeDetail(detail, t)}
            </span>
          )}
        </p>
        {pdf && (
          <fieldset className="presets" disabled={running}>
            <legend>Change</legend>
            {ACTIONS.map((item) => (
              <label key={item.value} className="preset">
                <input
                  type="radio"
                  name={`${id}-action`}
                  checked={action === item.value}
                  onChange={() => {
                    setAction(item.value);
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
        )}
        {pdf && action === 'rotate' && (
          <fieldset className="presets" disabled={running}>
            <legend>Turn</legend>
            {TURNS.map((item) => (
              <label key={item.value} className="preset">
                <input
                  type="radio"
                  name={`${id}-turn`}
                  checked={turn === item.value}
                  onChange={() => {
                    setTurn(item.value);
                    changed();
                  }}
                />
                <span>{item.label}</span>
              </label>
            ))}
          </fieldset>
        )}
        {pdf && (
          <label className="field">
            <span>Pages</span>
            <input
              type="text"
              spellCheck={false}
              autoComplete="off"
              placeholder={action === 'rotate' ? 'All' : '1-3, 5'}
              aria-invalid={pagesError !== null || undefined}
              aria-describedby={pagesError ? `${id}-pages-error ${id}-pages-hint` : `${id}-pages-hint`}
              disabled={running}
              value={typed}
              onChange={(event) => {
                setTyped(event.target.value);
                changed();
              }}
            />
          </label>
        )}
        {pdf && pagesError && (
          <p className="file-detail" data-error id={`${id}-pages-error`}>
            {pagesError}
          </p>
        )}
        {pdf && (
          <p className="hint" id={`${id}-pages-hint`}>
            {`Type pages and ranges separated by commas, such as 1-3, 5 or 9-7 for backwards. This PDF has ${pageCount(pdf.pages)}.`}
          </p>
        )}
        {pdf && plan && 'pages' in plan && (
          <p className="hint">{`Makes ${outputName(name, action)} with ${pageCount(plan.pages)}.`}</p>
        )}
      </div>

      <div className="row">
        {running ? (
          <button type="button" className="btn" disabled={job === null || cancelling} onClick={() => void cancel()}>
            {cancelling ? 'Cancelling…' : 'Cancel'}
          </button>
        ) : (
          <button
            type="button"
            className="btn"
            disabled={!desktop || generation === null || reason !== null || pagesError !== null}
            onClick={() => void start()}
          >
            {chosen.button}
          </button>
        )}
        {!running && reason && <p className="hint">{say(reason, t)}</p>}
      </div>

      {running && (
        <div className="job">
          <progress max={1} aria-label="Progress" />
        </div>
      )}
      <StatusLine
        className="job-status"
        ok={state.stage === 'ended' ? state.ok : undefined}
        text={running && cancelling ? 'Cancelling…' : pagesText(state)}
        urgent={!running || cancelling}
      />
      {state.stage === 'ended' && state.saved && run?.job != null && (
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
