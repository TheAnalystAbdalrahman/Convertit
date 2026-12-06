import { invoke } from '@tauri-apps/api/core';
import { useEffect, useId, useLayoutEffect, useRef, useState, type KeyboardEvent } from 'react';
import {
  applyHint,
  clampWhole,
  defaultRule,
  MAX_PAD_WIDTH,
  MAX_RULE_TEXT,
  MAX_RULES,
  moveActive,
  type Preview,
  RULE_LABELS,
  type RuleDraft,
  type RuleKind,
  scrollToShow,
  STATUS_LABELS,
  summaryText,
  visibleWindow,
} from './model';

type RenamePick = { kind: 'chosen'; count: number; skipped: string | null } | { kind: 'cancelled' };
/** `undo`: how many files the batch that can be undone renamed. */
type RenameStatus = { undo: number | null; recovery: string | null };
type UndoOutput = { restored: number; skipped: string[] };

const files = (count: number) => `${count} file${count === 1 ? '' : 's'}`;

const ROW_HEIGHT = 32;
const VIEWPORT_HEIGHT = 320;
const PREVIEW_DELAY_MS = 150;

function errorText(error: unknown, fallback: string) {
  return typeof error === 'string' ? error : fallback;
}

function TextField({
  label,
  value,
  onChange,
}: {
  label: string;
  value: string;
  onChange: (value: string) => void;
}) {
  return (
    <label className="field">
      <span>{label}</span>
      <input
        type="text"
        value={value}
        maxLength={MAX_RULE_TEXT}
        spellCheck={false}
        onChange={(event) => onChange(event.target.value)}
      />
    </label>
  );
}

function NumberField({
  label,
  value,
  min,
  max,
  onChange,
}: {
  label: string;
  value: number;
  min: number;
  max: number;
  onChange: (value: number) => void;
}) {
  return (
    <label className="field field-number">
      <span>{label}</span>
      <input
        type="number"
        value={value}
        min={min}
        max={max}
        step={1}
        onChange={(event) => onChange(clampWhole(event.target.valueAsNumber, min, max))}
      />
    </label>
  );
}

function RuleFields({ rule, onChange }: { rule: RuleDraft; onChange: (rule: RuleDraft) => void }) {
  switch (rule.kind) {
    case 'replace':
      return (
        <>
          <TextField label="Find" value={rule.find} onChange={(find) => onChange({ ...rule, find })} />
          <TextField
            label="Replace with"
            value={rule.replace}
            onChange={(replace) => onChange({ ...rule, replace })}
          />
          <label className="check">
            <input
              type="checkbox"
              checked={rule.caseSensitive}
              onChange={(event) => onChange({ ...rule, caseSensitive: event.target.checked })}
            />
            Match case
          </label>
        </>
      );
    case 'prefix':
    case 'suffix':
      return (
        <TextField label="Text" value={rule.text} onChange={(text) => onChange({ ...rule, text })} />
      );
    case 'number':
      return (
        <>
          <NumberField
            label="Start at"
            value={rule.start}
            min={0}
            max={999_999_999}
            onChange={(start) => onChange({ ...rule, start })}
          />
          <NumberField
            label="Step"
            value={rule.step}
            min={0}
            max={999_999}
            onChange={(step) => onChange({ ...rule, step })}
          />
          <NumberField
            label="Digits"
            value={rule.padWidth}
            min={0}
            max={MAX_PAD_WIDTH}
            onChange={(padWidth) => onChange({ ...rule, padWidth })}
          />
          <TextField
            label="Separator"
            value={rule.separator}
            onChange={(separator) => onChange({ ...rule, separator })}
          />
          <label className="field">
            <span>Position</span>
            <select
              value={rule.atEnd ? 'end' : 'start'}
              onChange={(event) => onChange({ ...rule, atEnd: event.target.value === 'end' })}
            >
              <option value="start">Before the name</option>
              <option value="end">After the name</option>
            </select>
          </label>
        </>
      );
    case 'case':
      return (
        <label className="field">
          <span>Case</span>
          <select
            value={rule.change}
            onChange={(event) =>
              onChange({ ...rule, change: event.target.value as typeof rule.change })
            }
          >
            <option value="lower">lowercase</option>
            <option value="upper">UPPERCASE</option>
            <option value="title">Title Case</option>
          </select>
        </label>
      );
  }
}

/** A keyboard-navigable, virtualized preview table. Only visible rows are rendered. */
export function PreviewTable({ preview, visible = true }: { preview: Preview; visible?: boolean }) {
  const baseId = useId();
  const viewport = useRef<HTMLDivElement>(null);
  const [scrollTop, setScrollTop] = useState(0);
  const [active, setActive] = useState(0);

  // Hiding the workspace resets the element's scroll position without a scroll event, so
  // restore the remembered position when it is shown again; otherwise the window is blank.
  useLayoutEffect(() => {
    const element = viewport.current;
    if (visible && element && element.scrollTop !== scrollTop) element.scrollTop = scrollTop;
    // Only on becoming visible: scrolling itself keeps the two in step.
  }, [visible]);
  const count = preview.rows.length;
  const current = Math.min(active, Math.max(0, count - 1));
  const { start, end } = visibleWindow(scrollTop, VIEWPORT_HEIGHT, ROW_HEIGHT, count);
  const pageSize = Math.floor(VIEWPORT_HEIGHT / ROW_HEIGHT) - 1;

  function onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    const next = moveActive(event.key, current, count, pageSize);
    if (next === null) return;
    event.preventDefault();
    setActive(next);
    const element = viewport.current;
    if (!element) return;
    const top = scrollToShow(next, element.scrollTop, VIEWPORT_HEIGHT, ROW_HEIGHT);
    if (top !== null) {
      element.scrollTop = top;
      setScrollTop(top);
    }
  }

  const rows = [];
  for (let index = start; index < end; index += 1) {
    const row = preview.rows[index];
    rows.push(
      <div
        key={index}
        id={`${baseId}-row-${index}`}
        role="row"
        aria-rowindex={index + 2}
        aria-selected={index === current}
        className="preview-row"
        data-status={row.status}
        style={{ top: index * ROW_HEIGHT, height: ROW_HEIGHT }}
        onClick={() => setActive(index)}
      >
        <span role="gridcell" className="name" title={row.original}>
          {row.original}
        </span>
        <span role="gridcell" className="name" title={row.proposed}>
          {row.proposed}
        </span>
        <span role="gridcell" className="status" title={row.reason ?? undefined}>
          {STATUS_LABELS[row.status]}
          {row.reason && <span className="reason">: {row.reason}</span>}
        </span>
      </div>,
    );
  }

  return (
    <div
      className="preview-table"
      role="grid"
      aria-label="Rename preview. Use the arrow keys, Page Up, Page Down, Home and End to move."
      aria-rowcount={count + 1}
      aria-readonly
      tabIndex={0}
      // Only point at the active row while it is rendered; scrolling can unmount it.
      aria-activedescendant={
        count && current >= start && current < end ? `${baseId}-row-${current}` : undefined
      }
      onKeyDown={onKeyDown}
    >
      <div role="rowgroup">
        <div role="row" aria-rowindex={1} className="preview-head">
          <span role="columnheader">Current name</span>
          <span role="columnheader">New name</span>
          <span role="columnheader">Status</span>
        </div>
      </div>
      <div
        ref={viewport}
        role="rowgroup"
        className="preview-body"
        style={{ height: VIEWPORT_HEIGHT }}
        onScroll={(event) => setScrollTop(event.currentTarget.scrollTop)}
      >
        <div style={{ position: 'relative', height: count * ROW_HEIGHT }}>{rows}</div>
      </div>
    </div>
  );
}

export function RenameWorkspace({ desktop, visible = true }: { desktop: boolean; visible?: boolean }) {
  const [rules, setRules] = useState<RuleDraft[]>([defaultRule('replace')]);
  const [addKind, setAddKind] = useState<RuleKind>('prefix');
  const [selectionVersion, setSelectionVersion] = useState(0);
  const [picking, setPicking] = useState(false);
  const [status, setStatus] = useState(
    desktop ? 'No files chosen.' : 'Open the desktop app to choose files.',
  );
  const [preview, setPreview] = useState<Preview | null>(null);
  // The rules the shown preview was built from: Rename files applies only those.
  const [previewRules, setPreviewRules] = useState<RuleDraft[] | null>(null);
  const [previewError, setPreviewError] = useState('');
  const request = useRef(0);
  const [busy, setBusy] = useState<'applying' | 'undoing' | null>(null);
  const [undoCount, setUndoCount] = useState<number | null>(null);
  const [outcome, setOutcome] = useState('');
  const [skipped, setSkipped] = useState<string[]>([]);

  async function refreshStatus(first: boolean) {
    try {
      const status = await invoke<RenameStatus>('rename_status');
      setUndoCount(status.undo ?? null);
      if (first && status.recovery) setOutcome(status.recovery);
    } catch {
      setUndoCount(null);
    }
  }

  useEffect(() => {
    if (desktop) void refreshStatus(true);
  }, [desktop]);

  // Rebuild the preview shortly after the rules or the selection change. Older answers that
  // arrive late are ignored, so the table always matches the latest rules.
  useEffect(() => {
    if (!desktop || selectionVersion === 0) return;
    const id = ++request.current;
    const timer = window.setTimeout(() => {
      invoke<Preview>('preview_renames', { rules })
        .then((result) => {
          if (id !== request.current) return;
          setPreview(result);
          setPreviewRules(rules);
          setPreviewError('');
        })
        .catch((error) => {
          if (id !== request.current) return;
          // Hide the old table: it no longer matches the files or rules.
          setPreview(null);
          setPreviewError(errorText(error, 'Could not build the preview.'));
        });
    }, PREVIEW_DELAY_MS);
    return () => window.clearTimeout(timer);
  }, [desktop, rules, selectionVersion]);

  async function chooseFiles() {
    if (picking) return;
    setPicking(true);
    setStatus('Waiting for the file dialog…');
    try {
      const outcome = await invoke<RenamePick>('choose_rename_files');
      if (outcome.kind === 'cancelled') {
        setStatus(
          selectionVersion ? 'Dialog cancelled. Previous files kept.' : 'Dialog cancelled. No files chosen.',
        );
      } else {
        setStatus(`${files(outcome.count)} chosen.${outcome.skipped ? ` ${outcome.skipped}.` : ''}`);
        // The old rows describe other files: hide them until the new preview arrives, and
        // ignore any answer still on its way for them.
        request.current += 1;
        setPreview(null);
        setPreviewError('');
        setSelectionVersion((version) => version + 1);
      }
    } catch (error) {
      const kept = selectionVersion ? ' Previous files kept.' : '';
      setStatus(`${errorText(error, 'Could not choose files.')}${kept}`);
    } finally {
      setPicking(false);
    }
  }

  /** Builds the preview again: names on disk changed. */
  function reloadPreview() {
    request.current += 1;
    setPreview(null);
    setSelectionVersion((version) => version + 1);
  }

  async function applyRenames() {
    if (busy || picking || !previewRules || !preview) return;
    setBusy('applying');
    setOutcome('Renaming…');
    setSkipped([]);
    try {
      const renamed = await invoke<number>('apply_renames', {
        rules: previewRules,
        version: preview.version,
      });
      setOutcome(`Renamed ${files(renamed)}. You can undo this.`);
    } catch (error) {
      setOutcome(errorText(error, 'The files could not be renamed.'));
    } finally {
      setBusy(null);
      reloadPreview();
      await refreshStatus(false);
    }
  }

  async function undoRenames() {
    if (busy || picking) return;
    setBusy('undoing');
    setOutcome('Putting the old names back…');
    setSkipped([]);
    try {
      const report = await invoke<UndoOutput>('undo_renames');
      const kept = report.skipped.length;
      setOutcome(
        `Gave ${files(report.restored)} ${report.restored === 1 ? 'its' : 'their'} old name back.` +
          (kept ? ` ${files(kept)} kept the new name:` : ''),
      );
      setSkipped(report.skipped);
    } catch (error) {
      setOutcome(errorText(error, 'The rename could not be undone.'));
    } finally {
      setBusy(null);
      if (selectionVersion) reloadPreview();
      await refreshStatus(false);
    }
  }

  function updateRule(index: number, rule: RuleDraft) {
    setRules((list) => list.map((item, i) => (i === index ? rule : item)));
  }

  function moveRule(index: number, by: -1 | 1) {
    setRules((list) => {
      const target = index + by;
      if (target < 0 || target >= list.length) return list;
      const next = [...list];
      [next[index], next[target]] = [next[target], next[index]];
      return next;
    });
  }

  return (
    <div className="rename">
      <section className="panel" aria-labelledby="rename-files-title" aria-busy={picking}>
        <h3 id="rename-files-title">Files to rename</h3>
        <div className="row">
          <button
            type="button"
            className="btn"
            disabled={!desktop || picking || busy !== null}
            onClick={() => void chooseFiles()}
          >
            {picking ? 'Choosing…' : 'Choose files'}
          </button>
          <p role="status">{status}</p>
        </div>
      </section>

      <section className="panel" aria-labelledby="rename-rules-title">
        <h3 id="rename-rules-title">Rules</h3>
        <p className="hint">Rules run in order on the name. The extension never changes.</p>
        <ol className="rules">
          {rules.map((rule, index) => (
            <li key={index} className="rule">
              <fieldset>
                <legend>
                  {index + 1}. {RULE_LABELS[rule.kind]}
                </legend>
                <div className="rule-fields">
                  <RuleFields rule={rule} onChange={(next) => updateRule(index, next)} />
                </div>
                <div className="rule-actions">
                  <button
                    type="button"
                    className="btn btn-quiet"
                    disabled={index === 0}
                    aria-label={`Move rule ${index + 1} up`}
                    onClick={() => moveRule(index, -1)}
                  >
                    Up
                  </button>
                  <button
                    type="button"
                    className="btn btn-quiet"
                    disabled={index === rules.length - 1}
                    aria-label={`Move rule ${index + 1} down`}
                    onClick={() => moveRule(index, 1)}
                  >
                    Down
                  </button>
                  <button
                    type="button"
                    className="btn btn-quiet"
                    aria-label={`Remove rule ${index + 1}`}
                    onClick={() => setRules((list) => list.filter((_, i) => i !== index))}
                  >
                    Remove
                  </button>
                </div>
              </fieldset>
            </li>
          ))}
        </ol>
        <div className="row">
          <label className="field">
            <span>New rule</span>
            <select value={addKind} onChange={(event) => setAddKind(event.target.value as RuleKind)}>
              {(Object.keys(RULE_LABELS) as RuleKind[]).map((kind) => (
                <option key={kind} value={kind}>
                  {RULE_LABELS[kind]}
                </option>
              ))}
            </select>
          </label>
          <button
            type="button"
            className="btn"
            disabled={rules.length >= MAX_RULES}
            onClick={() => setRules((list) => [...list, defaultRule(addKind)])}
          >
            Add rule
          </button>
        </div>
      </section>

      <section className="panel" aria-labelledby="rename-preview-title">
        <h3 id="rename-preview-title">Preview</h3>
        <p role="status">
          {previewError ||
            (preview
              ? summaryText(preview.rows)
              : selectionVersion
                ? 'Updating the preview…'
                : 'Choose files to see their new names here. Nothing is renamed yet.')}
        </p>
        {preview && preview.unlistedFolders > 0 && (
          <p className="warning">
            {preview.unlistedFolders} folder{preview.unlistedFolders === 1 ? '' : 's'} could not be
            checked for existing files, so renaming is blocked.
          </p>
        )}
        {preview && preview.rows.length > 0 && (
          // A new selection starts at the top with the first row active.
          <PreviewTable key={selectionVersion} preview={preview} visible={visible} />
        )}
        <div className="row">
          <button
            type="button"
            className="btn"
            disabled={
              !desktop || picking || busy !== null || !preview?.canApply || previewRules !== rules
            }
            onClick={() => void applyRenames()}
          >
            {busy === 'applying' ? 'Renaming…' : 'Rename files'}
          </button>
          {undoCount !== null && (
            <button
              type="button"
              className="btn btn-quiet"
              disabled={busy !== null || picking}
              onClick={() => void undoRenames()}
            >
              {busy === 'undoing' ? 'Undoing…' : `Undo last rename (${files(undoCount)})`}
            </button>
          )}
          <p className="hint">{applyHint(preview)}</p>
        </div>
        <p role="status" className="rename-outcome">
          {outcome}
        </p>
        {skipped.length > 0 && (
          <ul className="skipped">
            {skipped.map((line, index) => (
              <li key={index}>{line}</li>
            ))}
          </ul>
        )}
      </section>
    </div>
  );
}
