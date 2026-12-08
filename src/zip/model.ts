/** Zip page model: what is chosen, and how a running zip reads. */
import type { ConvertEvent, Ending } from '../convert/job';
import type { Translate } from '../i18n/i18n';

/** One chosen file or folder, as Rust names it. Paths never leave Rust. */
export interface ZipItem {
  name: string;
  folder: boolean;
}

/** The file or folder dialog's result. `version` is sent back to zip exactly these items. */
export type ZipPick =
  | { kind: 'chosen'; items: ZipItem[]; skipped: string | null; version: number }
  | { kind: 'cancelled' };

export type ZipState =
  | { stage: 'idle' }
  | { stage: 'running'; step: 'packing' | 'checking'; fraction: number | null }
  | { stage: 'ended'; ending: Ending };

/** The zip state after `event`. Rust sends updates, then exactly one ending. */
export function zipAdvance(state: ZipState, event: ConvertEvent): ZipState {
  if (state.stage !== 'running') return state;
  switch (event.kind) {
    case 'progress':
      return { stage: 'running', step: 'packing', fraction: event.fraction };
    case 'validating':
      return { stage: 'running', step: 'checking', fraction: 1 };
    case 'finished':
    case 'cancelled':
    case 'failed':
    case 'skipped':
      return { stage: 'ended', ending: event };
    default:
      // A zip reports nothing else.
      return state;
  }
}

/** How the zip reads in the status line. `first` is the first chosen item's name, which the
 * zip is saved next to. */
export function zipStatus(state: ZipState, first: string, t: Translate): string {
  switch (state.stage) {
    case 'idle':
      return '';
    case 'running':
      if (state.step === 'checking') return t('zip.checking');
      return state.fraction === null
        ? t('zip.packing')
        : t('zip.packingPercent', { percent: Math.floor(state.fraction * 100) });
    case 'ended': {
      const { ending } = state;
      switch (ending.kind) {
        case 'finished': {
          const saved = t('zip.saved', { name: ending.name, first });
          return ending.note ? t('zip.withNote', { saved, note: ending.note }) : saved;
        }
        case 'cancelled':
          return ending.cleaned ? t('zip.cancelled') : t('zip.cancelledNotRemoved');
        case 'failed':
        case 'skipped':
          return ending.cleaned ? ending.message : t('job.notRemoved', { message: ending.message });
      }
    }
  }
}
