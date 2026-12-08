import { Channel, invoke } from '@tauri-apps/api/core';
import { useEffect, useId, useRef, useState } from 'react';
import { newRunId } from '../checksums/model';
import {
  type Change,
  changes,
  coverLine,
  type Draft,
  editOf,
  type Field,
  fieldProblem,
  FIELDS,
  LABELS,
  LEFTOVER,
  saveSummary,
  shared,
  type TagFile,
  tagLine,
  type TagPick,
  type Tags,
  type TagUpdate,
} from './model';

function errorText(error: unknown, fallback: string) {
  return typeof error === 'string' ? error : fallback;
}

const musicFiles = (count: number) => `${count} music file${count === 1 ? '' : 's'}`;

/** A cover the user chose, as Rust checked it. */
interface ChosenCover {
  id: number;
  name: string;
  width: number;
  height: number;
  bytes: number;
  /** A small PNG of it, as a `data:` URL. */
  preview: string | null;
}

type CoverPick = ({ kind: 'chosen' } & ChosenCover) | { kind: 'cancelled' };

/** What the save made of one file. */
type Outcome = { saved: string } | { error: string };

/**
 * The Tags tool: choose music files, edit their title, artist, album and other tags, one
 * file or many at once, and save tagged copies next to them. The originals are never changed,
 * and paths never leave Rust.
 */
export function TagsPanel({ desktop }: { desktop: boolean }) {
  const formId = useId();
  const [files, setFiles] = useState<TagFile[]>([]);
  const [version, setVersion] = useState<number | null>(null);
  const [selected, setSelected] = useState<boolean[]>([]);
  const [draft, setDraft] = useState<Draft>({});
  const [cover, setCover] = useState<Change<number>>({ change: 'keep' });
  const [chosenCover, setChosenCover] = useState<ChosenCover | null>(null);
  const [picking, setPicking] = useState(false);
  const [pickStatus, setPickStatus] = useState('');
  const [coverStatus, setCoverStatus] = useState('');
  const [running, setRunning] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [outcomes, setOutcomes] = useState<(Outcome | undefined)[]>([]);
  const [saveStatus, setSaveStatus] = useState('');
  // The current cover of the one ticked file, as a `data:` URL, and which file it is of.
  const [shown, setShown] = useState<{ version: number; index: number; preview: string | null } | null>(null);
  const run = useRef(0);
  const chooseCoverButton = useRef<HTMLButtonElement>(null);
  const keepCoverButton = useRef<HTMLButtonElement>(null);
  /** Where focus goes once a control that had it is gone or disabled. */
  const focusNext = useRef<HTMLElement | (() => HTMLElement | null) | null>(null);

  useEffect(() => {
    const target = focusNext.current;
    if (!target) return;
    focusNext.current = null;
    (typeof target === 'function' ? target() : target)?.focus();
  });

  const chosen = files.flatMap((file, index) => (selected[index] && file.tags ? [index] : []));
  const chosenTags = chosen.map((index) => files[index].tags as Tags);
  const problems = Object.fromEntries(FIELDS.map((field) => [field, fieldProblem(field, draft[field] ?? '')])) as Record<
    Field,
    string | null
  >;
  const edit = editOf(draft, cover);
  const single = chosen.length === 1 && files[chosen[0]].tags?.cover ? chosen[0] : null;
  /** The one ticked file's cover preview; `undefined` while it is read, `null` when none can be shown. */
  const singlePreview =
    single === null ? null : shown && shown.version === version && shown.index === single ? shown.preview : undefined;

  // One ticked file with a cover shows it, read when it is ticked.
  useEffect(() => {
    if (!desktop || version === null || single === null) return;
    let current = true;
    // An earlier answer for the same file is not shown while it is asked for again.
    setShown(null);
    invoke<string | null>('cover_preview', { version, index: single })
      .then((preview) => {
        if (current) setShown({ version, index: single, preview });
      })
      .catch(() => {
        if (current) setShown({ version, index: single, preview: null });
      });
    return () => {
      current = false;
    };
  }, [desktop, version, single]);

  const canSave =
    desktop && version !== null && !running && !picking && chosen.length > 0 && changes(edit) &&
    FIELDS.every((field) => problems[field] === null);
  const busy = picking || running;

  async function chooseFiles() {
    if (busy) return;
    setPicking(true);
    setPickStatus('Waiting for the file dialog…');
    try {
      const pick = await invoke<TagPick>('choose_tag_files');
      if (pick.kind === 'cancelled') {
        setPickStatus(version === null ? 'Dialog cancelled. No files chosen.' : 'Dialog cancelled. Previous files kept.');
        return;
      }
      setFiles(pick.files);
      setVersion(pick.version);
      setSelected(pick.files.map((file) => file.tags !== null));
      setDraft({});
      // A cover chosen or removed for the earlier files is not carried over to these.
      setCover({ change: 'keep' });
      setChosenCover(null);
      setCoverStatus('');
      setOutcomes([]);
      setSaveStatus('');
      // Updates from an earlier save, however late, no longer change the page.
      run.current = 0;
      const unreadable = pick.files.filter((file) => !file.tags).length;
      const notRead = unreadable ? ` ${unreadable} could not be read; each says why.` : '';
      setPickStatus(`${musicFiles(pick.files.length)} chosen.${notRead}${pick.skipped ? ` ${pick.skipped}.` : ''}`);
    } catch (error) {
      const kept = version === null ? '' : ' Previous files kept.';
      setPickStatus(`${errorText(error, 'Could not choose files.')}${kept}`);
    } finally {
      setPicking(false);
    }
  }

  async function chooseCover() {
    if (busy) return;
    setPicking(true);
    setCoverStatus('Waiting for the file dialog…');
    try {
      const pick = await invoke<CoverPick>('choose_cover_image');
      if (pick.kind === 'cancelled') {
        setCoverStatus('Dialog cancelled.');
        return;
      }
      const { kind: _, ...image } = pick;
      setChosenCover(image);
      setCover({ change: 'set', value: image.id });
      setCoverStatus('');
    } catch (error) {
      setCoverStatus(errorText(error, 'The cover image could not be chosen.'));
    } finally {
      setPicking(false);
    }
  }

  async function save() {
    if (!canSave) return;
    const id = newRunId();
    run.current = id;
    setRunning(true);
    setCancelling(false);
    setOutcomes([]);
    setSaveStatus('Saving…');
    let saved = 0;
    let failed = 0;
    let leftover = false;
    /** The save is over: its last update arrived, or the call failed. */
    const end = () => {
      setRunning(false);
      setCancelling(false);
    };
    const channel = new Channel<TagUpdate>((update) => {
      if (id !== run.current) return;
      switch (update.kind) {
        case 'started':
          setSaveStatus(`Saving ${update.count === 1 ? 'a tagged copy' : `${update.count} tagged copies`}…`);
          break;
        case 'file': {
          const error = update.error ?? 'Not saved.';
          const outcome: Outcome = update.saved
            ? { saved: update.saved }
            : { error: update.cleaned ? error : `${error} ${LEFTOVER}` };
          if (update.saved) saved += 1;
          else failed += 1;
          if (!update.cleaned) leftover = true;
          setOutcomes((previous) => {
            const next = [...previous];
            next[update.index] = outcome;
            return next;
          });
          break;
        }
        case 'done':
          setSaveStatus(saveSummary(saved, failed, false, leftover));
          end();
          break;
        case 'cancelled':
          setSaveStatus(saveSummary(saved, failed, true, leftover || !update.cleaned));
          end();
          break;
      }
    });
    try {
      // The page stays busy until the save's last update arrives, which may come after this
      // call returns: choosing other files or saving again waits for it.
      await invoke('save_tagged_copies', { version, run: id, files: chosen, edit, channel });
    } catch (error) {
      if (id === run.current) {
        setSaveStatus(errorText(error, 'The tagged copies could not be saved.'));
        end();
      }
    }
  }

  async function stop() {
    if (!running || cancelling) return;
    setCancelling(true);
    try {
      await invoke('cancel_tagging', { run: run.current });
    } catch {
      setCancelling(false);
    }
  }

  function type(field: Field, text: string) {
    setDraft((previous) => ({ ...previous, [field]: text }));
  }

  function keep(field: Field) {
    setDraft((previous) => {
      const next = { ...previous };
      delete next[field];
      return next;
    });
    // The Keep button goes away; the field it kept takes focus.
    focusNext.current = () => document.getElementById(`${formId}-${field}-input`);
  }

  /** The current cover of the chosen files, in words. */
  function currentCover(): string {
    if (chosenTags.length === 0) return '';
    const lines = new Set(chosenTags.map((tags) => coverLine(tags.cover)));
    if (lines.size > 1) return 'The chosen files have different covers.';
    const [line] = lines;
    return line ? `Now: ${line}.` : 'Now: no cover.';
  }

  const coverChange =
    cover.change === 'set' && chosenCover
      ? `New cover: ${chosenCover.name}, ${chosenCover.width} × ${chosenCover.height}.`
      : cover.change === 'clear'
        ? 'The cover will be removed.'
        : '';

  return (
    <div className="tags">
      <section className="panel" aria-labelledby="tags-files-title" aria-busy={picking}>
        <h3 id="tags-files-title">Music files</h3>
        <div className="row">
          <button type="button" className="btn" disabled={!desktop || busy} onClick={() => void chooseFiles()}>
            {picking ? 'Choosing…' : 'Choose music files'}
          </button>
          <p role="status">{pickStatus}</p>
        </div>
        {files.length > 0 ? (
          <ul className="tag-files" aria-label={musicFiles(files.length)}>
            {files.map((file, index) => {
              const outcome = outcomes[index];
              return (
                <li key={index}>
                  <label>
                    <input
                      type="checkbox"
                      checked={selected[index] ?? false}
                      disabled={!file.tags || running}
                      onChange={(event) => {
                        const checked = event.target.checked;
                        setSelected((previous) => previous.map((value, at) => (at === index ? checked : value)));
                      }}
                    />
                    <span className="file-name">{file.name}</span>
                  </label>
                  <span className="file-detail" data-error={file.error ? true : undefined}>
                    {file.tags ? [tagLine(file.tags), coverLine(file.tags.cover)].filter(Boolean).join(' · ') : file.error}
                  </span>
                  {outcome && (
                    <span className="file-detail" data-error={'error' in outcome || undefined}>
                      {'saved' in outcome ? `Saved ${outcome.saved}` : outcome.error}
                    </span>
                  )}
                </li>
              );
            })}
          </ul>
        ) : (
          <p className="hint">Choose MP3, M4A, FLAC, OGG or OPUS files to see and edit their tags.</p>
        )}
      </section>

      <section className="panel" aria-labelledby="tags-edit-title" aria-busy={running}>
        <h3 id="tags-edit-title">Tags</h3>
        <p className="hint">
          {chosen.length === 0
            ? 'Tick the files to edit.'
            : chosen.length === 1
              ? 'Change a field to set it; empty it to remove it.'
              : `A field you change is set in all ${chosen.length} files; the others stay as each file has them. Empty a field to remove it.`}
        </p>
        <div className="tag-form">
          {FIELDS.map((field) => {
            const current = shared(chosenTags, field);
            const mixed = typeof current === 'object' && current !== null;
            const changed = draft[field] !== undefined;
            const problem = problems[field];
            const hintId = `${formId}-${field}`;
            return (
              <div className="field tag-field" key={field}>
                <label htmlFor={`${formId}-${field}-input`}>{LABELS[field]}</label>
                <input
                  id={`${formId}-${field}-input`}
                  type="text"
                  inputMode={field === 'track' || field === 'year' ? 'numeric' : undefined}
                  spellCheck={false}
                  autoComplete="off"
                  disabled={chosen.length === 0 || running}
                  value={changed ? draft[field] : mixed ? '' : (current ?? '')}
                  placeholder={mixed && !changed ? 'Different in each file' : undefined}
                  aria-invalid={problem ? true : undefined}
                  aria-describedby={changed || problem ? hintId : undefined}
                  onChange={(event) => type(field, event.target.value)}
                />
                {(changed || problem) && (
                  <span className="tag-change" id={hintId}>
                    <span className="hint" data-error={problem ? true : undefined}>
                      {problem ?? (draft[field]?.trim() === '' ? 'Will be removed.' : 'Will be set.')}
                    </span>
                    <button
                      type="button"
                      className="btn btn-quiet"
                      disabled={running}
                      aria-label={`Keep ${LABELS[field].toLowerCase()} as it is`}
                      onClick={() => keep(field)}
                    >
                      Keep as it is
                    </button>
                  </span>
                )}
              </div>
            );
          })}
        </div>
        <div className="tag-cover">
          <p>
            Cover. {currentCover()} {coverChange}
          </p>
          <div className="tag-covers">
            {single !== null &&
              cover.change === 'keep' &&
              (singlePreview ? (
                <img src={singlePreview} alt={`The cover of ${files[single].name}`} />
              ) : (
                <p className="hint">
                  {singlePreview === undefined ? 'Loading the cover preview…' : 'No preview of this cover can be shown.'}
                </p>
              ))}
            {cover.change === 'set' &&
              chosenCover &&
              (chosenCover.preview ? (
                <img src={chosenCover.preview} alt={`The new cover, ${chosenCover.name}`} />
              ) : (
                <p className="hint">No preview of the new cover can be shown.</p>
              ))}
          </div>
          <div className="row">
            <button
              ref={chooseCoverButton}
              type="button"
              className="btn btn-quiet"
              disabled={!desktop || busy || chosen.length === 0}
              onClick={() => void chooseCover()}
            >
              Choose a JPEG or PNG
            </button>
            <button
              type="button"
              className="btn btn-quiet"
              disabled={busy || chosen.length === 0 || cover.change === 'clear'}
              onClick={() => {
                setCover({ change: 'clear' });
                // This button is now disabled; the one that undoes it takes focus.
                focusNext.current = () => keepCoverButton.current;
              }}
            >
              Remove the cover
            </button>
            {cover.change !== 'keep' && (
              <button
                ref={keepCoverButton}
                type="button"
                className="btn btn-quiet"
                disabled={busy}
                onClick={() => {
                  setCover({ change: 'keep' });
                  focusNext.current = () => chooseCoverButton.current;
                }}
              >
                Keep the cover as it is
              </button>
            )}
          </div>
          <p role="status">{coverStatus}</p>
        </div>
        <div className="row">
          <button type="button" className="btn" disabled={!canSave} onClick={() => void save()}>
            {running ? 'Saving…' : chosen.length > 1 ? `Save ${chosen.length} tagged copies` : 'Save a tagged copy'}
          </button>
          {running && (
            <button type="button" className="btn btn-quiet" disabled={cancelling} onClick={() => void stop()}>
              {cancelling ? 'Stopping…' : 'Stop'}
            </button>
          )}
        </div>
        <p role="status">{saveStatus}</p>
      </section>
    </div>
  );
}
