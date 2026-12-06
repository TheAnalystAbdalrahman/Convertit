/** Job history model: the recorded conversions the Convert page lists. */
import { PRESETS, type Preset } from './job';

export type RecordState = 'queued' | 'running' | 'succeeded' | 'failed' | 'cancelled' | 'interrupted';

/** One recorded job, as Rust sends it: file names, never paths. */
export interface HistoryJob {
  id: string;
  name: string;
  preset: Preset;
  state: RecordState;
  updatedMs: number;
  message: string | null;
  /** The converted file's name, for a job that succeeded. */
  output: string | null;
  canRetry: boolean;
}

export interface HistoryView {
  /** Why an earlier history was set aside. */
  notice: string | null;
  /** Most recently changed first. */
  jobs: HistoryJob[];
}

const STATE_TEXT: Record<RecordState, string> = {
  queued: 'Waiting',
  running: 'Converting',
  succeeded: 'Converted',
  failed: 'Failed',
  cancelled: 'Cancelled',
  interrupted: 'Interrupted',
};

/** What happened to a job, such as "MP3 · Converted to song.mp3". */
export function describeJob(job: HistoryJob): string {
  const preset = PRESETS.find((item) => item.value === job.preset)?.label ?? job.preset;
  const state = STATE_TEXT[job.state];
  const outcome = job.output ? `${state} to ${job.output}` : state;
  return job.message ? `${preset} · ${outcome}. ${job.message}` : `${preset} · ${outcome}`;
}

/** Whether Clear has anything to remove. */
export function hasFinished(view: HistoryView | null): boolean {
  return !!view?.jobs.some((job) => job.state !== 'queued' && job.state !== 'running');
}
