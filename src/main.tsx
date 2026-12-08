import { Channel, invoke, isTauri } from '@tauri-apps/api/core';
import { StrictMode, useCallback, useEffect, useRef, useState } from 'react';
import { flushSync } from 'react-dom';
import { createRoot } from 'react-dom/client';
import { ChecksumsPanel } from './checksums/ChecksumsPanel';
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
import { SplitPanel } from './split/SplitPanel';
import { TagsPanel } from './tags/TagsPanel';
import { StatusLine } from './StatusLine';
import { type Message, say, useI18n } from './i18n/i18n';
import './styles.css';

interface AppInfo {
  name: string;
  version: string;
}

const TOOLS = [
  { name: 'Convert', plan: 'Convert audio, video, images and documents between formats.' },
  { name: 'Compress', plan: 'Shrink audio, video, images and PDFs using quality presets.' },
  { name: 'Merge', plan: 'Join PDFs, audio tracks or compatible video clips in your order.' },
  { name: 'Split', plan: 'Cut PDFs by page range, and audio or video by time.' },
  { name: 'Pages', plan: 'Rotate, delete or extract PDF pages without re-rendering them.' },
  { name: 'Metadata', plan: 'Remove the location, or all personal data, from photos without changing them.' },
  { name: 'Rename', plan: 'Rename many files with patterns, numbering and a preview first.' },
  { name: 'Checksums', plan: 'Calculate SHA-256 checksums and compare them with an expected value.' },
  { name: 'Tags', plan: 'Edit the title, artist, album and cover of music files, one or many at once.' },
  { name: 'Duplicates', plan: 'Find files with the same content and move extra copies to the Recycle Bin.' },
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

const IGNORED_DROP =
  'Dropped files were ignored. Files can only be dropped in Convert, Compress, Merge, Split, Pages or Metadata, and the chosen files are unchanged.';

const OPEN_FAILED = 'The files Convertit was asked to open could not be opened. Choose them instead.';

const ACTIVATE_FAILED =
  'Could not enable dropping or choosing files. Switch tools and back to try again.';
const LEAVE_FAILED =
  'Could not leave this tool safely, so it is still showing. Try again, or restart Convertit.';

/** The tools that share the chosen files; other tools have their own. */
type InputTool = 'convert' | 'compress' | 'merge' | 'split' | 'pages' | 'metadata';

/** The tool's name when it shares the chosen files, or `null`. */
function inputTool(tool: Tool): InputTool | null {
  switch (tool.name) {
    case 'Convert':
      return 'convert';
    case 'Compress':
      return 'compress';
    case 'Merge':
      return 'merge';
    case 'Split':
      return 'split';
    case 'Pages':
      return 'pages';
    case 'Metadata':
      return 'metadata';
    default:
      return null;
  }
}

function usesInputs(tool: Tool) {
  return inputTool(tool) !== null;
}

const DROP_HINTS: Record<InputTool, string> = {
  convert: 'Drop MP4, M4A or WAV files, or JPEG, PNG or WebP images, here, or',
  compress: 'Drop the PDF files to compress here, or',
  merge: 'Drop the MP4, M4A, WAV or PDF files to merge here, or',
  split: 'Drop the MP4, M4A, WAV or PDF file to split here, or',
  pages: 'Drop the PDF file to change here, or',
  metadata: 'Drop the JPEG, PNG or WebP photos to clean here, or',
};

function countLabel(count: number) {
  return `${count} file${count === 1 ? '' : 's'}`;
}

function itemLabel(count: number) {
  return `${count} item${count === 1 ? '' : 's'}`;
}

function skippedSuffix(skipped: string | null) {
  return skipped ? ` ${skipped}.` : '';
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
   * Split and Pages show the file they change, and Metadata what each file holds, so only
   * Convert lists them here. */
  tool: InputTool;
  /** True only once Rust has acknowledged that Convert is the active workspace. */
  ready: boolean;
  /** Workspace-level notice for drops that Rust ignored; `''` clears it. Must be stable. */
  onDropNotice: (message: string) => void;
  /** Rust holds files Convertit was started with, or started again with. Must be stable. */
  onFilesWaiting: () => void;
  /** Called when a conversion ends. */
  onJobEnded: () => void;
}) {
  const { t } = useI18n();
  const [names, setNames] = useState<string[]>([]);
  const [picking, setPicking] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [status, setStatus] = useState(
    desktop ? 'No files chosen.' : 'Open the desktop app to choose files.',
  );
  const [details, setDetails] = useState<(FileDetail | undefined)[]>([]);
  // Kept as a message, not text, so it follows the language. `inspect` itself uses no
  // translator, since the drop subscription below keeps the first `inspect` it was given.
  const [inspectStatus, setInspectStatus] = useState<string | Message>('');
  // While files are being read, their count is read out at most every few seconds.
  const [reading, setReading] = useState(false);
  // Set when no file can be read at all, so Convert says why instead of waiting.
  const [unreadable, setUnreadable] = useState<string | null>(null);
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
    setInspectStatus(`Reading ${countLabel(count)}…`);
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
          setInspectStatus(`Read ${read} of ${countLabel(count)}…`);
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
        const message = typeof error === 'string' ? error : 'Files could not be read.';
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
          setStatus(
            update.opened
              ? `Checking ${itemLabel(update.count)} to open…`
              : `Checking ${itemLabel(update.count)} from the drop…`,
          );
          break;
        case 'accepted':
          setNames(update.names);
          inspect(update.names.length, update.generation);
          setStatus(
            `${countLabel(update.names.length)} ${update.opened ? 'opened' : 'chosen from the drop'}.${skippedSuffix(update.skipped)}`,
          );
          break;
        case 'filesWaiting':
          onFilesWaiting();
          break;
        case 'rejected':
          setStatus(`${update.message} Previous selection kept.`);
          break;
        case 'ignored':
          onDropNotice(IGNORED_DROP);
          break;
        case 'leave':
          break;
      }
    });
    invoke('watch_input_drops', { channel }).catch(() =>
      setStatus('Dropping files is unavailable. Use Choose files instead.'),
    );
  }, [desktop, onDropNotice, onFilesWaiting]);

  async function chooseFiles() {
    if (picking) return;
    setPicking(true);
    setStatus('Waiting for the file dialog…');
    try {
      const outcome = await invoke<PickOutcome>('choose_input_files');
      switch (outcome.kind) {
        case 'cancelled':
          setStatus(
            names.length
              ? `Dialog cancelled. Still ${countLabel(names.length)} chosen.`
              : 'Dialog cancelled. No files chosen.',
          );
          break;
        case 'stale':
          setStatus('You left Convert before the dialog closed. Previous selection kept.');
          break;
        case 'chosen':
          setNames(outcome.names);
          inspect(outcome.names.length, outcome.generation);
          setStatus(`${countLabel(outcome.names.length)} chosen.${skippedSuffix(outcome.skipped)}`);
          break;
      }
    } catch (error) {
      setStatus(
        `${typeof error === 'string' ? error : 'Could not choose files.'} Previous selection kept.`,
      );
    } finally {
      setPicking(false);
    }
  }

  return (
    <section className="picker" aria-labelledby="picker-title">
      <h3 id="picker-title">Input files</h3>
      <div className="dropzone" data-dragging={dragging || undefined} aria-busy={picking}>
        <p>{dragging ? 'Release to add the dropped files.' : DROP_HINTS[tool]}</p>
        <button
          type="button"
          className="btn"
          disabled={!desktop || !ready || picking}
          onClick={chooseFiles}
        >
          {picking ? 'Choosing…' : 'Choose files'}
        </button>
      </div>
      <p role="status">{status}</p>
      {/* Always mounted, so its live region is in place before the first file is read. */}
      <StatusLine text={names.length > 0 ? say(inspectStatus, t) : ''} urgent={!reading} />
      {names.length > 0 && tool === 'convert' && (
        <ol className="files" tabIndex={0} aria-label={`Chosen files, ${countLabel(names.length)}`}>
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

function App() {
  const desktop = isTauri();
  const [checking, setChecking] = useState(false);
  const [status, setStatus] = useState(
    desktop ? 'Connection unchecked.' : 'Open the desktop app to check the connection.',
  );
  const [active, setActive] = useState<Tool>(TOOLS[0]);
  const [dropNotice, setDropNotice] = useState('');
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
  const isConvert = active.name === 'Convert';
  const isCompress = active.name === 'Compress';
  const isMerge = active.name === 'Merge';
  const isSplit = active.name === 'Split';
  const isPages = active.name === 'Pages';
  const isMetadata = active.name === 'Metadata';
  const hasInputs = usesInputs(active);
  const isRename = active.name === 'Rename';
  const isChecksums = active.name === 'Checksums';
  const isTags = active.name === 'Tags';
  const isDuplicates = active.name === 'Duplicates';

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
    // Rust accepts drops in Convert, Compress, Merge, Split, Pages and Metadata, so moving between them changes nothing there.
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
    // Leaving Convert, Compress, Merge, Split, Pages or Metadata: only show the other tool once Rust has stopped accepting drops.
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
    setStatus('Checking connection…');
    try {
      const info = await invoke<AppInfo>('get_app_info');
      setStatus(`Connected to ${info.name} ${info.version}.`);
    } catch {
      setStatus('Could not connect to the desktop runtime. Try again.');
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
            <h2 id="connection-title">Desktop connection</h2>
            <p role="status">{status}</p>
          </div>
          <button
            type="button"
            className="btn"
            disabled={!desktop || checking}
            onClick={checkDesktopConnection}
          >
            Check connection
          </button>
        </section>
      </header>

      {/* A landmark, so screen reader users can jump to the tools. */}
      <nav className="tools" aria-label="Tools">
        {TOOLS.map((tool) => (
          <button
            key={tool.name}
            type="button"
            className="tool"
            data-tool={tool.name.toLowerCase()}
            aria-pressed={tool === active}
            aria-disabled={transitioning || undefined}
            onClick={() => void selectTool(tool)}
          >
            {tool.name}
          </button>
        ))}
      </nav>

      <main className="workspace" data-tool={active.name.toLowerCase()}>
        <h2>{active.name}</h2>
        <p className="plan">Planned: {active.plan}</p>
        <div hidden={!hasInputs}>
          <InputPicker
            desktop={desktop}
            tool={inputTool(active) ?? 'convert'}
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
        <p className="drop-notice" role="status">
          {dropNotice}
        </p>
        {!isRename && !isChecksums && !isTags && !isDuplicates && (
          <p className="note">
            {isConvert
              ? 'Converted files are saved next to the originals, which are never changed.'
              : isCompress
                ? 'Smaller copies are saved next to the originals, which are never changed.'
                : isMerge
                  ? 'The merged file is saved next to the first file. The originals are never changed.'
                  : isSplit
                    ? 'Each part is saved next to the original, which is never changed.'
                    : isPages
                      ? 'The new PDF is saved next to the original, which is never changed.'
                    : isMetadata
                      ? 'Each new file is saved next to the original, which is never changed.'
                    : 'Not available in this build. Convertit does not open, change or save any files yet.'}
          </p>
        )}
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

createRoot(root).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
