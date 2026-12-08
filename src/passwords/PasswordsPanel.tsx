import { Channel, invoke } from '@tauri-apps/api/core';
import { useId, useRef, useState } from 'react';
import { describeDetail, type FileDetail } from '../convert/inspection';
import type { ConvertEvent } from '../convert/job';
import { pagesAdvance, pagesText, type PagesState } from '../pages/model';
import { StatusLine } from '../StatusLine';
import {
  actions,
  allowed,
  confirmProblem,
  outputName,
  passwordProblem,
  type PasswordAction,
  type Permissions,
} from './model';
import { type Message, say, useI18n } from '../i18n/i18n';

/** Rust's own words for a failure, or `fallback` when it gave none. */
function errorText(error: unknown, fallback: Message): string | Message {
  return typeof error === 'string' ? error : fallback;
}

/** Rust's `has_pdf_extension`. */
const hasPdfName = (name: string) => /\.pdf$/i.test(name);

const EVERYTHING: Permissions = { print: true, copy: true, edit: true };

/**
 * Adds a password to one chosen PDF, or removes one the user knows, in a new PDF next to
 * it. The password is sent to Rust once and cleared from the page as the job starts; it is
 * never kept, so a new job asks for it again.
 */
export function PasswordsPanel({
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
  /** The native selection the details describe. Passwords names it, so Rust refuses to
   * change a file chosen since. */
  generation?: number | null;
  names: string[];
  details: (FileDetail | undefined)[];
  /** Why no chosen file can be read, when that is known. */
  unreadable?: string | Message | null;
  /** Called when a job has ended, however it ended. */
  onEnded?: () => void;
}) {
  const { t } = useI18n();
  const id = useId();
  const [fileIndex, setFileIndex] = useState(0);
  const [action, setAction] = useState<PasswordAction>('protect');
  const [password, setPassword] = useState('');
  const [confirmation, setConfirmation] = useState('');
  const [shown, setShown] = useState(false);
  const [permissions, setPermissions] = useState<Permissions>(EVERYTHING);
  const [state, setState] = useState<PagesState>({ stage: 'idle' });
  // The native ID of the running job, once Rust has claimed it. Cancel names it.
  const [job, setJob] = useState<number | null>(null);
  const [cancelling, setCancelling] = useState(false);
  // Rust's words, or a message written in the language shown.
  const [notice, setNotice] = useState<string | Message>('');
  // The file of the last job started and, once claimed, its job ID.
  const [run, setRun] = useState<{ name: string; job: number | null } | null>(null);
  const runs = useRef(0);
  const running = state.stage === 'running';

  /** Passwords typed for one file are not left for another. */
  function forget() {
    setPassword('');
    setConfirmation('');
  }

  // A new selection starts again at its first file, with no password typed. A running job
  // keeps going.
  const [shownSelection, setShownSelection] = useState(selection);
  if (selection !== shownSelection) {
    setShownSelection(selection);
    setFileIndex(0);
    forget();
    if (!running) setState({ stage: 'idle' });
  }

  /** Any change to what would be made clears a finished job's result. */
  function changed() {
    if (state.stage === 'ended') setState({ stage: 'idle' });
  }

  const index = fileIndex < names.length ? fileIndex : 0;
  const name = names[index] ?? '';
  const detail = details[index] ?? (unreadable ? { error: unreadable } : undefined);
  const protect = action === 'protect';
  // A PDF that needs a password cannot be read until it is removed, so Remove takes any PDF
  // and Rust says what is wrong with it. A file read as something else is not a PDF.
  const fileReason: string | Message | null = !detail
    ? { key: 'passwords.notRead' }
    : protect
      ? 'error' in detail
        ? detail.error
        : 'pdf' in detail
          ? null
          : { key: 'passwords.notPdf' }
      : hasPdfName(name) && ('error' in detail || 'pdf' in detail)
        ? null
        : { key: 'passwords.notPdf' };
  const usable = fileReason === null;
  const typedProblem = passwordProblem(password);
  const confirmError = protect ? confirmProblem(password, confirmation) : null;
  const reason = fileReason ?? typedProblem ?? confirmError;
  // Errors under the fields, once something has been typed in them.
  const passwordError = password !== '' ? typedProblem : null;
  const mismatch = confirmation !== '' ? confirmError : null;
  const chosen = actions(t).find((item) => item.value === action)!;
  // Only a file read as a PDF is described; a PDF that needs a password reads as unreadable.
  const described = detail && (protect || !('error' in detail)) ? detail : null;

  async function start() {
    if (running || generation === null || reason) return;
    const current = ++runs.current;
    const typed = password;
    forget();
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
      const claimed = await invoke<number>(
        protect ? 'start_pdf_protect' : 'start_pdf_unlock',
        protect
          ? { generation, index, password: typed, permissions, channel }
          : { generation, index, password: typed, channel },
      );
      // Cancel shows only while the job runs, so one that already ended ignores this.
      if (current === runs.current) {
        setJob(claimed);
        setRun((last) => last && { ...last, job: claimed });
      }
    } catch (error) {
      if (current !== runs.current) return;
      setState({ stage: 'ended', ok: false, saved: null, message: errorText(error, { key: 'passwords.startFailed' }) });
    }
  }

  async function cancel() {
    if (job === null) return;
    setCancelling(true);
    try {
      await invoke<boolean>('cancel_conversion', { job });
    } catch (error) {
      setCancelling(false);
      setNotice(errorText(error, { key: 'passwords.cancelFailed' }));
    }
  }

  async function showOutput() {
    if (run?.job == null) return;
    setNotice('');
    try {
      await invoke('show_conversion_output', { job: run.job });
    } catch (error) {
      setNotice(errorText(error, { key: 'convert.folderFailed' }));
    }
  }

  if (names.length === 0) return null;

  const fieldType = shown ? 'text' : 'password';

  return (
    <section className="convert-panel passwords-panel" aria-labelledby={`${id}-title`}>
      <h3 id={`${id}-title`}>{t('passwords.title')}</h3>
      <p className="hint">{t('passwords.about')}</p>
      <div className="convert-fields">
        {names.length > 1 && (
          <label className="field">
            <span>{t('passwords.pdfToChange')}</span>
            <select
              value={index}
              disabled={running}
              onChange={(event) => {
                setFileIndex(Number(event.target.value));
                forget();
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
          {described && (
            <span className="file-detail" data-error={'error' in described || undefined}>
              {describeDetail(described, t)}
            </span>
          )}
        </p>
        <fieldset className="presets" disabled={running}>
          <legend>{t('passwords.change')}</legend>
          {actions(t).map((item) => (
            <label key={item.value} className="preset">
              <input
                type="radio"
                name={`${id}-action`}
                checked={action === item.value}
                onChange={() => {
                  setAction(item.value);
                  setConfirmation('');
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
        {usable && (
          <label className="field">
            <span>{t(protect ? 'passwords.newPassword' : 'passwords.password')}</span>
            <input
              type={fieldType}
              spellCheck={false}
              autoComplete={protect ? 'new-password' : 'off'}
              aria-invalid={passwordError !== null || undefined}
              aria-describedby={passwordError ? `${id}-password-error ${id}-password-hint` : `${id}-password-hint`}
              disabled={running}
              value={password}
              onChange={(event) => {
                setPassword(event.target.value);
                changed();
              }}
            />
          </label>
        )}
        {usable && passwordError && (
          <p className="file-detail" data-error id={`${id}-password-error`}>
            {say(passwordError, t)}
          </p>
        )}
        {usable && (
          <p className="hint" id={`${id}-password-hint`}>
            {t(protect ? 'passwords.protectPasswordHint' : 'passwords.unlockPasswordHint')}
          </p>
        )}
        {usable && protect && (
          <label className="field">
            <span>{t('passwords.confirm')}</span>
            <input
              type={fieldType}
              spellCheck={false}
              autoComplete="new-password"
              aria-invalid={mismatch !== null || undefined}
              aria-describedby={mismatch ? `${id}-confirm-error` : undefined}
              disabled={running}
              value={confirmation}
              onChange={(event) => {
                setConfirmation(event.target.value);
                changed();
              }}
            />
          </label>
        )}
        {usable && protect && mismatch && (
          <p className="file-detail" data-error id={`${id}-confirm-error`}>
            {say(mismatch, t)}
          </p>
        )}
        {usable && (
          <label className="preset">
            <input type="checkbox" checked={shown} onChange={(event) => setShown(event.target.checked)} />
            <span>{t(protect ? 'passwords.showBoth' : 'passwords.show')}</span>
          </label>
        )}
        {usable && protect && (
          <fieldset className="presets" disabled={running}>
            <legend>{t('passwords.allow')}</legend>
            {allowed(t).map((item) => (
              <label key={item.value} className="preset">
                <input
                  type="checkbox"
                  checked={permissions[item.value]}
                  onChange={(event) => {
                    const on = event.target.checked;
                    setPermissions((now) => ({ ...now, [item.value]: on }));
                    changed();
                  }}
                />
                <span>{item.label}</span>
              </label>
            ))}
          </fieldset>
        )}
        {usable && <p className="hint">{t('passwords.makes', { name: outputName(name, action) })}</p>}
      </div>

      <div className="row">
        {running ? (
          <button type="button" className="btn" disabled={job === null || cancelling} onClick={() => void cancel()}>
            {t(cancelling ? 'convert.cancelling' : 'convert.cancel')}
          </button>
        ) : (
          <button
            type="button"
            className="btn"
            disabled={!desktop || generation === null || reason !== null}
            onClick={() => void start()}
          >
            {chosen.button}
          </button>
        )}
        {!running && reason && <p className="hint">{say(reason, t)}</p>}
      </div>

      {running && (
        <div className="job">
          <progress max={1} aria-label={t('passwords.progress')} />
        </div>
      )}
      <StatusLine
        className="job-status"
        ok={state.stage === 'ended' ? state.ok : undefined}
        text={running && cancelling ? t('convert.cancelling') : pagesText(state, t)}
        urgent={!running || cancelling}
      />
      {state.stage === 'ended' && state.saved && run?.job != null && (
        <button type="button" className="btn btn-quiet" onClick={() => void showOutput()}>
          {t('convert.showInFolder')}
        </button>
      )}
      <p role="alert" className="warning" hidden={!notice}>
        {say(notice, t)}
      </p>
    </section>
  );
}
