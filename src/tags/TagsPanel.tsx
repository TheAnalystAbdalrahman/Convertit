import { Channel, invoke } from '@tauri-apps/api/core';
import { useEffect, useId, useRef, useState } from 'react';
import { newRunId } from '../checksums/model';
import { type Message, say, useI18n } from '../i18n/i18n';
import {
  type Change,
  changes,
  coverLine,
  type Draft,
  editOf,
  type Field,
  fieldProblem,
  FIELDS,
  LEFTOVER,
  saveSummary,
  sentences,
  shared,
  type TagFile,
  tagLine,
  type TagPick,
  type Tags,
  type TagUpdate,
} from './model';

function errorText(error: unknown, fallback: Message): string | Message {
  return typeof error === 'string' ? error : fallback;
}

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
type Outcome = { saved: string } | { error: string | Message };

/**
 * The Tags tool: choose music files, edit their title, artist, album and other tags, one
 * file or many at once, and save tagged copies next to them. The originals are never changed,
 * and paths never leave Rust.
 */
export function TagsPanel({ desktop }: { desktop: boolean }) {
  const { t } = useI18n();
  const formId = useId();
  const [files, setFiles] = useState<TagFile[]>([]);
  const [version, setVersion] = useState<number | null>(null);
  const [selected, setSelected] = useState<boolean[]>([]);
  const [draft, setDraft] = useState<Draft>({});
  const [cover, setCover] = useState<Change<number>>({ change: 'keep' });
  const [chosenCover, setChosenCover] = useState<ChosenCover | null>(null);
  const [picking, setPicking] = useState(false);
  const [pickStatus, setPickStatus] = useState<string | Message>('');
  const [coverStatus, setCoverStatus] = useState<string | Message>('');
  const [running, setRunning] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [outcomes, setOutcomes] = useState<(Outcome | undefined)[]>([]);
  const [saveStatus, setSaveStatus] = useState<string | Message>('');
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
    Message | null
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
    setPickStatus({ key: 'tags.waiting' });
    try {
      const pick = await invoke<TagPick>('choose_tag_files');
      if (pick.kind === 'cancelled') {
        setPickStatus({ key: version === null ? 'tags.noneChosen' : 'tags.keptCancelled' });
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
      const parts: Message[] = [{ key: 'tags.chosen', params: { count: pick.files.length } }];
      if (unreadable) parts.push({ key: 'tags.notRead', params: { count: unreadable } });
      if (pick.skipped) parts.push({ key: 'tags.skipped', params: { reason: pick.skipped } });
      setPickStatus(sentences(parts[0], ...parts.slice(1)));
    } catch (error) {
      const failed = errorText(error, { key: 'tags.chooseFailed' });
      setPickStatus(version === null ? failed : { key: 'tags.kept', params: { error: failed } });
    } finally {
      setPicking(false);
    }
  }

  async function chooseCover() {
    if (busy) return;
    setPicking(true);
    setCoverStatus({ key: 'tags.waiting' });
    try {
      const pick = await invoke<CoverPick>('choose_cover_image');
      if (pick.kind === 'cancelled') {
        setCoverStatus({ key: 'tags.coverCancelled' });
        return;
      }
      const { kind: _, ...image } = pick;
      setChosenCover(image);
      setCover({ change: 'set', value: image.id });
      setCoverStatus('');
    } catch (error) {
      setCoverStatus(errorText(error, { key: 'tags.coverFailed' }));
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
    setSaveStatus({ key: 'tags.saving' });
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
          setSaveStatus({ key: 'tags.savingCopies', params: { count: update.count } });
          break;
        case 'file': {
          const error: string | Message = update.error ?? { key: 'tags.notSaved' };
          const outcome: Outcome = update.saved
            ? { saved: update.saved }
            : { error: update.cleaned ? error : sentences(error, LEFTOVER) };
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
        setSaveStatus(errorText(error, { key: 'tags.saveFailed' }));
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
    const lines = new Set(
      chosenTags.map((tags) => {
        const line = coverLine(tags.cover);
        return line ? say(line, t) : null;
      }),
    );
    if (lines.size > 1) return t('tags.differentCovers');
    const [line] = lines;
    return line ? t('tags.now', { cover: line }) : t('tags.noCover');
  }

  const coverChange =
    cover.change === 'set' && chosenCover
      ? t('tags.newCover', {
          name: chosenCover.name,
          width: String(chosenCover.width),
          height: String(chosenCover.height),
        })
      : cover.change === 'clear'
        ? t('tags.coverRemoved')
        : '';

  return (
    <div className="tags">
      <section className="panel" aria-labelledby="tags-files-title" aria-busy={picking}>
        <h3 id="tags-files-title">{t('tags.filesTitle')}</h3>
        <div className="row">
          <button type="button" className="btn" disabled={!desktop || busy} onClick={() => void chooseFiles()}>
            {t(picking ? 'tags.choosing' : 'tags.choose')}
          </button>
          <p role="status">{say(pickStatus, t)}</p>
        </div>
        {files.length > 0 ? (
          <ul className="tag-files" aria-label={t('tags.files', { count: files.length })}>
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
                    {file.tags
                      ? [tagLine(file.tags), coverLine(file.tags.cover)]
                          .flatMap((part) => (part ? [say(part, t)] : []))
                          .join(' · ')
                      : file.error}
                  </span>
                  {outcome && (
                    <span className="file-detail" data-error={'error' in outcome || undefined}>
                      {'saved' in outcome ? t('tags.savedName', { name: outcome.saved }) : say(outcome.error, t)}
                    </span>
                  )}
                </li>
              );
            })}
          </ul>
        ) : (
          <p className="hint">{t('tags.empty')}</p>
        )}
      </section>

      <section className="panel" aria-labelledby="tags-edit-title" aria-busy={running}>
        <h3 id="tags-edit-title">{t('tags.editTitle')}</h3>
        <p className="hint">
          {chosen.length === 0
            ? t('tags.tickFiles')
            : chosen.length === 1
              ? t('tags.editOne')
              : t('tags.editMany', { count: chosen.length })}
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
                <label htmlFor={`${formId}-${field}-input`}>{t(`tags.field.${field}`)}</label>
                <input
                  id={`${formId}-${field}-input`}
                  type="text"
                  inputMode={field === 'track' || field === 'year' ? 'numeric' : undefined}
                  spellCheck={false}
                  autoComplete="off"
                  disabled={chosen.length === 0 || running}
                  value={changed ? draft[field] : mixed ? '' : (current ?? '')}
                  placeholder={mixed && !changed ? t('tags.different') : undefined}
                  aria-invalid={problem ? true : undefined}
                  aria-describedby={changed || problem ? hintId : undefined}
                  onChange={(event) => type(field, event.target.value)}
                />
                {(changed || problem) && (
                  <span className="tag-change" id={hintId}>
                    <span className="hint" data-error={problem ? true : undefined}>
                      {problem ? say(problem, t) : t(draft[field]?.trim() === '' ? 'tags.willRemove' : 'tags.willSet')}
                    </span>
                    <button
                      type="button"
                      className="btn btn-quiet"
                      disabled={running}
                      aria-label={t(`tags.keepField.${field}`)}
                      onClick={() => keep(field)}
                    >
                      {t('tags.keep')}
                    </button>
                  </span>
                )}
              </div>
            );
          })}
        </div>
        <div className="tag-cover">
          <p>
            {t('tags.coverTitle')} {currentCover()} {coverChange}
          </p>
          <div className="tag-covers">
            {single !== null &&
              cover.change === 'keep' &&
              (singlePreview ? (
                <img src={singlePreview} alt={t('tags.coverOf', { name: files[single].name })} />
              ) : (
                <p className="hint">
                  {t(singlePreview === undefined ? 'tags.loadingPreview' : 'tags.noPreview')}
                </p>
              ))}
            {cover.change === 'set' &&
              chosenCover &&
              (chosenCover.preview ? (
                <img src={chosenCover.preview} alt={t('tags.newCoverAlt', { name: chosenCover.name })} />
              ) : (
                <p className="hint">{t('tags.noNewPreview')}</p>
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
              {t('tags.chooseCover')}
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
              {t('tags.removeCover')}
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
                {t('tags.keepCover')}
              </button>
            )}
          </div>
          <p role="status">{say(coverStatus, t)}</p>
        </div>
        <div className="row">
          <button type="button" className="btn" disabled={!canSave} onClick={() => void save()}>
            {running ? t('tags.saving') : t('tags.save', { count: Math.max(chosen.length, 1) })}
          </button>
          {running && (
            <button type="button" className="btn btn-quiet" disabled={cancelling} onClick={() => void stop()}>
              {t(cancelling ? 'tags.stopping' : 'tags.stop')}
            </button>
          )}
        </div>
        <p role="status">{say(saveStatus, t)}</p>
      </section>
    </div>
  );
}
