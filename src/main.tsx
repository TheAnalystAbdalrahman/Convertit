import { invoke, isTauri } from '@tauri-apps/api/core';
import { StrictMode, useState } from 'react';
import { createRoot } from 'react-dom/client';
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
  { name: 'Rename', plan: 'Rename many files with patterns, numbering and a preview first.' },
] as const;

type Tool = (typeof TOOLS)[number];

function countLabel(count: number) {
  return `${count} file${count === 1 ? '' : 's'}`;
}

function InputPicker({ desktop }: { desktop: boolean }) {
  const [names, setNames] = useState<string[]>([]);
  const [picking, setPicking] = useState(false);
  const [status, setStatus] = useState(
    desktop ? 'No files chosen.' : 'Open the desktop app to choose files.',
  );

  async function chooseFiles() {
    if (picking) return;
    setPicking(true);
    setStatus('Waiting for the file dialog…');
    try {
      const chosen = await invoke<string[] | null>('choose_input_files');
      if (chosen === null) {
        setStatus(
          names.length
            ? `Dialog cancelled. Still ${countLabel(names.length)} chosen.`
            : 'Dialog cancelled. No files chosen.',
        );
      } else {
        setNames(chosen);
        setStatus(`${countLabel(chosen.length)} chosen.`);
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
    <section className="picker" aria-labelledby="picker-title" aria-busy={picking}>
      <div className="picker-head">
        <h3 id="picker-title">Input files</h3>
        <button
          type="button"
          className="btn"
          disabled={!desktop || picking}
          onClick={chooseFiles}
        >
          {picking ? 'Choosing…' : 'Choose files'}
        </button>
      </div>
      <p role="status">{status}</p>
      {names.length > 0 && (
        <ol className="files" tabIndex={0} aria-label={`Chosen files, ${countLabel(names.length)}`}>
          {names.map((name, index) => (
            <li key={index}>{name}</li>
          ))}
        </ol>
      )}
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

  const isConvert = active.name === 'Convert';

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

      <div className="tools" role="group" aria-label="Tools">
        {TOOLS.map((tool) => (
          <button
            key={tool.name}
            type="button"
            className="tool"
            data-tool={tool.name.toLowerCase()}
            aria-pressed={tool === active}
            onClick={() => setActive(tool)}
          >
            {tool.name}
          </button>
        ))}
      </div>

      <main className="workspace" data-tool={active.name.toLowerCase()}>
        <h2>{active.name}</h2>
        <p className="plan">Planned: {active.plan}</p>
        <div hidden={!isConvert}>
          <InputPicker desktop={desktop} />
        </div>
        <p className="note">
          {isConvert
            ? 'Conversion is not available yet.'
            : 'Not available in this build. Convertit does not open, change or save any files yet.'}
        </p>
      </main>
    </div>
  );
}

const root = document.getElementById('root');
if (!root) throw new Error('Missing app root');

createRoot(root).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
