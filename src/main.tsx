import { Channel, invoke, isTauri } from '@tauri-apps/api/core';
import { StrictMode, useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { flushSync } from 'react-dom';
import { createRoot } from 'react-dom/client';
import { ChecksumsPanel } from './checksums/ChecksumsPanel';
import { UnzipPanel } from './zip/UnzipPanel';
import { ZipPanel } from './zip/ZipPanel';
import { CompressPanel } from './compress/CompressPanel';
import { ConvertPanel } from './convert/ConvertPanel';
import { DuplicatesPanel } from './duplicates/DuplicatesPanel';
import { JobHistory } from './convert/JobHistory';
import {
  describeDetail,
  detailOf,
  inspectionSummary,
  type FileDetail,
  type InspectUpdate,
} from './convert/inspection';
import { MergePanel } from './merge/MergePanel';
import { MetadataPanel } from './metadata/MetadataPanel';
import { RenameWorkspace } from './rename/RenameWorkspace';
import { PagesPanel } from './pages/PagesPanel';
import { PasswordsPanel } from './passwords/PasswordsPanel';
import { SplitPanel } from './split/SplitPanel';
import { SubtitlesPanel } from './subtitles/SubtitlesPanel';
import { TagsPanel } from './tags/TagsPanel';
import { StatusLine } from './StatusLine';
import {
  I18nProvider,
  languageName,
  type Locale,
  LOCALES,
  type Message,
  pickLocale,
  say,
  textDirection,
  useI18n,
} from './i18n/i18n';
import './styles.css';

interface AppInfo {
  name: string;
  version: string;
}

/** The tools, in the order they are shown. Each one's name and plan are in the catalogue. */
const TOOLS = [
  'convert',
  'compress',
  'merge',
  'split',
  'pages',
  'passwords',
  'metadata',
  'rename',
  'checksums',
  'tags',
  'duplicates',
  'archives',
] as const;

type Tool = (typeof TOOLS)[number];

/**
 * Sent by Rust for native drops. Paths never leave Rust; only names, counts and a skip summary.
 * Rust commits a selection before sending `accepted`, and only if no newer picker run, drop or
 * workspace change has happened since the drop began.
 */
type DropUpdate =
  | { kind: 'enter' | 'leave' | 'ignored' | 'filesWaiting' }
  | { kind: 'checking'; count: number; opened?: boolean }
  | { kind: 'accepted'; names: string[]; skipped: string | null; generation: number; opened?: boolean }
  | { kind: 'rejected'; message: string };

/** The file dialog's result. `stale` means the workspace changed while it was open. */
type PickOutcome =
  | { kind: 'chosen'; names: string[]; skipped: string | null; generation: number }
  | { kind: 'cancelled' | 'stale' };

const IGNORED_DROP: Message = { key: 'shell.ignoredDrop' };
const OPEN_FAILED: Message = { key: 'shell.openFailed' };
const ACTIVATE_FAILED: Message = { key: 'shell.activateFailed' };
const LEAVE_FAILED: Message = { key: 'shell.leaveFailed' };

/** The tools that share the chosen files; other tools have their own. */
const INPUT_TOOLS = ['convert', 'compress', 'merge', 'split', 'pages', 'passwords', 'metadata'] as const;
type InputTool = (typeof INPUT_TOOLS)[number];

/** The tool when it shares the chosen files, or `null`. */
function inputTool(tool: Tool): InputTool | null {
  return (INPUT_TOOLS as readonly Tool[]).includes(tool) ? (tool as InputTool) : null;
}

function usesInputs(tool: Tool) {
  return inputTool(tool) !== null;
}

/** "3 files chosen." or, with what Rust skipped, "3 files chosen. 1 item skipped: 1 folder." */
function chosenMessage(
  count: number,
  skipped: string | null,
  plain: 'shell.chosen' | 'shell.opened' | 'shell.dropped',
): Message {
  return skipped ? { key: `${plain}Skipped`, params: { count, skipped } } : { key: plain, params: { count } };
}

function InputPicker({
  desktop,
  tool,
  ready,
  onDropNotice,
  onFilesWaiting,
  onJobEnded,
}: {
  desktop: boolean;
  /** The tool showing. Merge lists the chosen files in the order they will be joined, and
   * Split, Pages and Passwords show the file they change, and Metadata what each file holds, so only
   * Convert lists them here. */
  tool: InputTool;
  /** True only once Rust has acknowledged that Convert is the active workspace. */
  ready: boolean;
  /** Workspace-level notice for drops that Rust ignored; `''` clears it. Must be stable. */
  onDropNotice: (message: string | Message) => void;
  /** Rust holds files Convertit was started with, or started again with. Must be stable. */
  onFilesWaiting: () => void;
  /** Called when a conversion ends. */
  onJobEnded: () => void;
}) {
  const { t } = useI18n();
  const [names, setNames] = useState<string[]>([]);
  const [picking, setPicking] = useState(false);
  const [dragging, setDragging] = useState(false);
  // Kept as a message, since the drop subscription below sets it with no translator.
  const [status, setStatus] = useState<string | Message>({ key: desktop ? 'shell.noFiles' : 'shell.desktopOnly' });
  const [details, setDetails] = useState<(FileDetail | undefined)[]>([]);
  // Kept as a message, not text, so it follows the language. `inspect` itself uses no
  // translator, since the drop subscription below keeps the first `inspect` it was given.
  const [inspectStatus, setInspectStatus] = useState<string | Message>('');
  // While files are being read, their count is read out at most every few seconds.
  const [reading, setReading] = useState(false);
  // Set when no file can be read at all, so Convert says why instead of waiting.
  const [unreadable, setUnreadable] = useState<string | Message | null>(null);
  // Counts accepted selections, so Convert can tell a new pick from the same names.
  const [selection, setSelection] = useState(0);
  // The native selection the details describe; Convert starts only from that one.
  const [generation, setGeneration] = useState<number | null>(null);
  const inspectRun = useRef(0);

  /** Reads selection `selected`: media with FFprobe, images and PDFs without it. Updates
   * from an older run are ignored, and Rust refuses the run if another selection was
   * committed first. */
  function inspect(count: number, selected: number) {
    const run = ++inspectRun.current;
    setSelection(run);
    setGeneration(null);
    setDetails([]);
    setUnreadable(null);
    setInspectStatus({ key: 'shell.reading', params: { count } });
    setReading(true);
    let read = 0;
    let failed = 0;
    const channel = new Channel<InspectUpdate>((update) => {
      if (run !== inspectRun.current) return;
      switch (update.kind) {
        case 'file': {
          read += 1;
          const detail: FileDetail = detailOf(update);
          if ('error' in detail) failed += 1;
          setDetails((previous) => {
            const next = [...previous];
            next[update.index] = detail;
            return next;
          });
          setInspectStatus({ key: 'shell.readOf', params: { read, count } });
          break;
        }
        case 'done':
          setReading(false);
          setInspectStatus(inspectionSummary(count, failed));
          break;
        case 'started':
          setGeneration(update.generation);
          break;
        case 'superseded':
          break;
      }
    });
    invoke('inspect_inputs', { generation: selected, channel }).catch((error) => {
      if (run === inspectRun.current) {
        const message: string | Message = typeof error === 'string' ? error : { key: 'shell.readFailed' };
        setInspectStatus(message);
        setReading(false);
        setUnreadable(message);
      }
    });
  }

  useEffect(() => {
    if (!desktop) return;
    // Rust keeps only the latest channel, so a StrictMode re-run simply replaces it.
    const channel = new Channel<DropUpdate>((update) => {
      setDragging(update.kind === 'enter');
      switch (update.kind) {
        case 'enter':
          onDropNotice('');
          break;
        case 'checking':
          onDropNotice('');
          setStatus({
            key: update.opened ? 'shell.checkingOpen' : 'shell.checkingDrop',
            params: { count: update.count },
          });
          break;
        case 'accepted':
          setNames(update.names);
          inspect(update.names.length, update.generation);
          setStatus(
            chosenMessage(update.names.length, update.skipped, update.opened ? 'shell.opened' : 'shell.dropped'),
          );
          break;
        case 'filesWaiting':
          onFilesWaiting();
          break;
        case 'rejected':
          setStatus({ key: 'shell.selectionKept', params: { error: update.message } });
          break;
        case 'ignored':
          onDropNotice(IGNORED_DROP);
          break;
        case 'leave':
          break;
      }
    });
    invoke('watch_input_drops', { channel }).catch(() =>
      setStatus({ key: 'shell.dropUnavailable' }),
    );
  }, [desktop, onDropNotice, onFilesWaiting]);

  async function chooseFiles() {
    if (picking) return;
    setPicking(true);
    setStatus({ key: 'shell.waiting' });
    try {
      const outcome = await invoke<PickOutcome>('choose_input_files');
      switch (outcome.kind) {
        case 'cancelled':
          setStatus(
            names.length ? { key: 'shell.stillChosen', params: { count: names.length } } : { key: 'shell.noneChosen' },
          );
          break;
        case 'stale':
          setStatus({ key: 'shell.stale' });
          break;
        case 'chosen':
          setNames(outcome.names);
          inspect(outcome.names.length, outcome.generation);
          setStatus(chosenMessage(outcome.names.length, outcome.skipped, 'shell.chosen'));
          break;
      }
    } catch (error) {
      const failed: string | Message = typeof error === 'string' ? error : { key: 'shell.chooseFailed' };
      setStatus({ key: 'shell.selectionKept', params: { error: failed } });
    } finally {
      setPicking(false);
    }
  }

  return (
    <section className="picker" aria-labelledby="picker-title">
      <h3 id="picker-title">{t('shell.inputTitle')}</h3>
      <div className="dropzone" data-dragging={dragging || undefined} aria-busy={picking}>
        <p>{t(dragging ? 'shell.release' : `shell.dropHint.${tool}`)}</p>
        <button
          type="button"
          className="btn"
          disabled={!desktop || !ready || picking}
          onClick={chooseFiles}
        >
          {t(picking ? 'shell.choosing' : 'shell.choose')}
        </button>
      </div>
      <p role="status">{say(status, t)}</p>
      {/* Always mounted, so its live region is in place before the first file is read. */}
      <StatusLine text={names.length > 0 ? say(inspectStatus, t) : ''} urgent={!reading} />
      {names.length > 0 && tool === 'convert' && (
        <ol className="files" tabIndex={0} aria-label={t('shell.chosenList', { count: names.length })}>
          {names.map((name, index) => {
            const detail = details[index];
            return (
              <li key={index}>
                <span className="file-name">{name}</span>
                {detail && (
                  <span className="file-detail" data-error={'error' in detail || undefined}>
                    {describeDetail(detail, t)}
                  </span>
                )}
              </li>
            );
          })}
        </ol>
      )}
      {/* All stay mounted, so a running job keeps its progress when the tool changes. */}
      <div hidden={tool !== 'convert'}>
        <ConvertPanel
          desktop={desktop}
          selection={selection}
          generation={generation}
          names={names}
          details={details}
          unreadable={unreadable}
          onEnded={onJobEnded}
        />
        <SubtitlesPanel
          desktop={desktop}
          selection={selection}
          generation={generation}
          names={names}
          details={details}
          onEnded={onJobEnded}
        />
      </div>
      <div hidden={tool !== 'compress'}>
        <CompressPanel
          desktop={desktop}
          selection={selection}
          generation={generation}
          names={names}
          details={details}
          unreadable={unreadable}
          onEnded={onJobEnded}
        />
      </div>
      <div hidden={tool !== 'merge'}>
        <MergePanel
          desktop={desktop}
          selection={selection}
          generation={generation}
          names={names}
          details={details}
          unreadable={unreadable}
          onEnded={onJobEnded}
        />
      </div>
      <div hidden={tool !== 'split'}>
        <SplitPanel
          desktop={desktop}
          selection={selection}
          generation={generation}
          names={names}
          details={details}
          unreadable={unreadable}
          onEnded={onJobEnded}
        />
      </div>
      <div hidden={tool !== 'pages'}>
        <PagesPanel
          desktop={desktop}
          selection={selection}
          generation={generation}
          names={names}
          details={details}
          unreadable={unreadable}
          onEnded={onJobEnded}
        />
      </div>
      <div hidden={tool !== 'passwords'}>
        <PasswordsPanel
          desktop={desktop}
          selection={selection}
          generation={generation}
          names={names}
          details={details}
          unreadable={unreadable}
          onEnded={onJobEnded}
        />
      </div>
      <div hidden={tool !== 'metadata'}>
        <MetadataPanel
          desktop={desktop}
          selection={selection}
          generation={generation}
          names={names}
          onEnded={onJobEnded}
        />
      </div>
    </section>
  );
}

function App({ locale, onLocale }: { locale: Locale; onLocale: (locale: Locale) => void }) {
  const { t } = useI18n();
  const desktop = isTauri();
  const [checking, setChecking] = useState(false);
  const [status, setStatus] = useState<Message>({
    key: desktop ? 'shell.unchecked' : 'shell.connectionDesktopOnly',
  });
  const [active, setActive] = useState<Tool>(TOOLS[0]);
  const [dropNotice, setDropNotice] = useState<string | Message>('');
  // Rust says when files Convertit was started with, or started again with, are waiting,
  // and says it again until the page has taken them.
  const [filesWaiting, setFilesWaiting] = useState(false);
  const onFilesWaiting = useCallback(() => setFilesWaiting(true), []);
  // Bumped when a conversion ends, so the job history reloads.
  const [jobsEnded, setJobsEnded] = useState(0);
  const jobEnded = useCallback(() => setJobsEnded((count) => count + 1), []);
  // Whether Rust has acknowledged Convert as the active workspace. The browser preview has no
  // backend, so it is never ready and the picker stays disabled there as before.
  const [ready, setReady] = useState(false);
  // A workspace transition (startup included) is awaiting Rust. The ref serializes clicks
  // synchronously; the state mirrors it for rendering.
  const transitionRef = useRef(desktop);
  const [transitioning, setTransitioning] = useState(desktop);
  const input = inputTool(active);
  const hasInputs = input !== null;
  const isRename = active === 'rename';
  const isChecksums = active === 'checksums';
  const isTags = active === 'tags';
  const isDuplicates = active === 'duplicates';
  const isArchives = active === 'archives';
  const note = input ?? (isArchives ? 'archives' : null);

  function beginTransition() {
    transitionRef.current = true;
    setTransitioning(true);
  }

  function endTransition() {
    transitionRef.current = false;
    setTransitioning(false);
  }

  // Rust accepts drops only while Convert is showing, so a drop elsewhere can't silently replace
  // the Convert selection. Rust starts by ignoring drops; startup in Convert enables them here.
  // The `current` flag drops results from a StrictMode-discarded run, so they can't overwrite
  // the outcome of the run that stays mounted (both send the same idempotent `true`).
  useEffect(() => {
    if (!desktop) return;
    let current = true;
    beginTransition();
    invoke('set_input_workspace', { convert: true })
      .then(() => {
        if (current) setReady(true);
      })
      .catch(() => {
        if (current) setDropNotice(ACTIVATE_FAILED);
      })
      .finally(() => {
        if (current) endTransition();
      });
    return () => {
      current = false;
    };
  }, [desktop]);

  async function selectTool(tool: Tool) {
    // Ignore clicks while Rust has not answered, so invokes can never arrive out of order.
    if (transitionRef.current || tool === active) return;
    const entering = usesInputs(tool);
    // Rust accepts drops in Convert, Compress, Merge, Split, Pages, Passwords and Metadata, so moving between them changes nothing there.
    if (!desktop || hasInputs === entering) {
      setActive(tool);
      setDropNotice('');
      return;
    }
    beginTransition();
    setReady(false);
    if (entering) {
      // Show the tool first, then let Rust accept drops; the picker unlocks on acknowledgement.
      flushSync(() => {
        setActive(tool);
        setDropNotice('');
      });
      try {
        await invoke('set_input_workspace', { convert: true });
        setReady(true);
      } catch {
        setDropNotice(ACTIVATE_FAILED);
      } finally {
        endTransition();
      }
      return;
    }
    // Leaving Convert, Compress, Merge, Split, Pages, Passwords or Metadata: only show the other tool once Rust has stopped accepting drops.
    // On failure stay (picker disabled) so a drop can't land behind another tool.
    try {
      await invoke('set_input_workspace', { convert: false });
      setActive(tool);
      setDropNotice('');
    } catch {
      setDropNotice(LEAVE_FAILED);
    } finally {
      endTransition();
    }
  }

  // Waiting files open in the tool showing when it takes files, otherwise in Convert. Runs
  // after every render; the checks keep it from acting twice.
  useEffect(() => {
    if (!filesWaiting || transitioning) return;
    if (!hasInputs) {
      void selectTool(TOOLS[0]);
      return;
    }
    if (!ready) return;
    setFilesWaiting(false);
    invoke('open_launch_files').catch(() => setDropNotice(OPEN_FAILED));
  });

  async function checkDesktopConnection() {
    setChecking(true);
    setStatus({ key: 'shell.checking' });
    try {
      const info = await invoke<AppInfo>('get_app_info');
      setStatus({ key: 'shell.connected', params: { name: info.name, version: info.version } });
    } catch {
      setStatus({ key: 'shell.connectFailed' });
    } finally {
      setChecking(false);
    }
  }

  return (
    <div className="app">
      <header className="topbar">
        <h1 className="brand">
          <span className="mark" aria-hidden="true" />
          Convertit
        </h1>
        <section className="connection" aria-labelledby="connection-title">
          <div>
            <h2 id="connection-title">{t('shell.connectionTitle')}</h2>
            <p role="status">{say(status, t)}</p>
          </div>
          <button
            type="button"
            className="btn"
            disabled={!desktop || checking}
            onClick={checkDesktopConnection}
          >
            {t('shell.checkConnection')}
          </button>
        </section>
        <label className="field language">
          <span>{t('shell.language')}</span>
          <select value={locale} onChange={(event) => onLocale(event.target.value as Locale)}>
            {LOCALES.map((option) => (
              <option key={option} value={option} lang={option}>
                {languageName(option)}
              </option>
            ))}
          </select>
        </label>
      </header>

      {/* A landmark, so screen reader users can jump to the tools. */}
      <nav className="tools" aria-label={t('shell.tools')}>
        {TOOLS.map((tool) => (
          <button
            key={tool}
            type="button"
            className="tool"
            data-tool={tool}
            aria-pressed={tool === active}
            aria-disabled={transitioning || undefined}
            onClick={() => void selectTool(tool)}
          >
            {t(`shell.tool.${tool}`)}
          </button>
        ))}
      </nav>

      <main className="workspace" data-tool={active}>
        <h2>{t(`shell.tool.${active}`)}</h2>
        <p className="plan">{t('shell.planned', { plan: t(`shell.plan.${active}`) })}</p>
        <div hidden={!hasInputs}>
          <InputPicker
            desktop={desktop}
            tool={input ?? 'convert'}
            ready={ready}
            onDropNotice={setDropNotice}
            onFilesWaiting={onFilesWaiting}
            onJobEnded={jobEnded}
          />
          <JobHistory desktop={desktop} refresh={jobsEnded} />
        </div>
        <div hidden={!isRename}>
          <RenameWorkspace desktop={desktop} visible={isRename} />
        </div>
        <div hidden={!isChecksums}>
          <ChecksumsPanel desktop={desktop} />
        </div>
        <div hidden={!isTags}>
          <TagsPanel desktop={desktop} />
        </div>
        <div hidden={!isDuplicates}>
          <DuplicatesPanel desktop={desktop} />
        </div>
        <div hidden={!isArchives}>
          <ZipPanel desktop={desktop} />
          <UnzipPanel desktop={desktop} />
        </div>
        <p className="drop-notice" role="status">
          {say(dropNotice, t)}
        </p>
        {note && <p className="note">{t(`shell.note.${note}`)}</p>}
      </main>
    </div>
  );
}

// Rust receives dropped files natively; never let the webview open a dropped file.
for (const type of ['dragover', 'drop'] as const) {
  window.addEventListener(type, (event) => event.preventDefault());
}

const root = document.getElementById('root');
if (!root) throw new Error('Missing app root');

/** Where the chosen language is kept, in the WebView's own storage. */
const LANGUAGE_KEY = 'convertit.language';

/** The language chosen before, else the first of Windows' languages Convertit has. */
function startingLocale(): Locale {
  let saved: string | null = null;
  try {
    saved = localStorage.getItem(LANGUAGE_KEY);
  } catch {
    // No storage: use Windows' languages.
  }
  return LOCALES.find((locale) => locale === saved) ?? pickLocale(navigator.languages);
}

/** The app in the chosen language, which can change at any time without a restart. */
function Root() {
  const [locale, setLocale] = useState<Locale>(startingLocale);
  // Before paint, so the page never shows one language laid out the other way.
  useLayoutEffect(() => {
    document.documentElement.lang = locale;
    document.documentElement.dir = textDirection(locale);
  }, [locale]);
  const choose = useCallback((next: Locale) => {
    setLocale(next);
    try {
      localStorage.setItem(LANGUAGE_KEY, next);
    } catch {
      // Not kept for next time, but this session still changes.
    }
  }, []);
  return (
    <I18nProvider locale={locale}>
      <App locale={locale} onLocale={choose} />
    </I18nProvider>
  );
}

createRoot(root).render(
  <StrictMode>
    <Root />
  </StrictMode>,
);
