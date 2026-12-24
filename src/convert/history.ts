/** Job history model: the recorded conversions the Convert page lists. */
import type { Translate } from '../i18n/i18n';
import {
  isCutPreset,
  isMetadataPreset,
  isPdfEditPreset,
  isPdfPagesPreset,
  isPdfProtectPreset,
  isPhotosPdfPreset,
  isExtractSubtitlesPreset,
  presetLabel,
  type JobPreset,
} from './job';

export type RecordState = 'queued' | 'running' | 'succeeded' | 'failed' | 'cancelled' | 'interrupted';

/** One recorded job, as Rust sends it: file names, never paths. */
export interface HistoryJob {
  id: string;
  name: string;
  preset: JobPreset;
  /** How many files a merge joined after `name`; 0 for a conversion. */
  also: number;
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

/** What happened to a job, such as "MP3 · Converted to song.mp3" or "Merge with 2 more
 * files · Merged to song joined.m4a". */
export function describeJob(job: HistoryJob, t: Translate): string {
  const merge = job.preset === 'merge';
  const preset = merge ? t('history.mergeWith', { count: job.also }) : presetLabel(job.preset, t);
  const saved =
    isCutPreset(job.preset) ||
    isPdfPagesPreset(job.preset) ||
    isPdfEditPreset(job.preset) ||
    isMetadataPreset(job.preset) ||
    isPdfProtectPreset(job.preset) ||
    job.preset === 'pdfUnlock' ||
    isPhotosPdfPreset(job.preset) ||
    isExtractSubtitlesPreset(job.preset);
  const done = merge ? t('history.merged') : saved ? t('history.saved') : null;
  const state = done && job.state === 'succeeded' ? done : t(`history.state.${job.state}`);
  const outcome = job.output ? t('history.outcomeTo', { state, file: job.output }) : state;
  return job.message
    ? t('history.lineWithMessage', { preset, outcome, message: job.message })
    : t('history.line', { preset, outcome });
}

/** Whether Clear has anything to remove. */
export function hasFinished(view: HistoryView | null): boolean {
  return !!view?.jobs.some((job) => job.state !== 'queued' && job.state !== 'running');
}
