import { invoke, isTauri } from '@tauri-apps/api/core';
import { StrictMode, useState } from 'react';
import { createRoot } from 'react-dom/client';
import './styles.css';

interface AppInfo {
  name: string;
  version: string;
}

function App() {
  const desktop = isTauri();
  const [checking, setChecking] = useState(false);
  const [status, setStatus] = useState(
    desktop ? 'Connection unchecked.' : 'Open the desktop app to check the connection.',
  );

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
    <main className="app">
      <header className="title">
        <h1>Convertit</h1>
      </header>
      <section className="connection" aria-labelledby="connection-title">
        <h2 id="connection-title">Desktop connection</h2>
        <p role="status">{status}</p>
        <button type="button" disabled={!desktop || checking} onClick={checkDesktopConnection}>
          Check connection
        </button>
      </section>
    </main>
  );
}

const root = document.getElementById('root');
if (!root) throw new Error('Missing app root');

createRoot(root).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
