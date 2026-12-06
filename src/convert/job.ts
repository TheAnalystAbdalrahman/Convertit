/** Convert job model: what can be converted, and how a running job reads on the page. */
import type { FileDetail } from './inspection';

export type Preset = 'mp3' | 'm4aCopy' | 'mp3Small' | 'm4aSmall';

export const PRESETS: { value: Preset; label: string; hint: string }[] = [
  { value: 'mp3', label: 'MP3', hint: 'Plays everywhere. Re-encoded at high quality.' },
  {
    value: 'm4aCopy',
    label: 'M4A, original quality',
    hint: 'Copies an AAC track without re-encoding.',
  },
  { value: 'mp3Small', label: 'MP3, smaller', hint: 'About 115 kbit/s. Fine for speech and casual listening.' },
  {
    value: 'm4aSmall',
    label: 'M4A, 128 kbit/s',
    hint: 'Re-encoded to AAC at a fixed 128 kbit/s.',
  },
];

export interface Progress {
  outSeconds: number | null;
  fraction: number | null;
  done: boolean;
}

/** Sent by Rust during a conversion: updates, then exactly one ending. */
export type ConvertEvent =
  | { kind: 'started'; track: number }
  | ({ kind: 'progress' } & Progress)
  | { kind: 'validating' }
  | { kind: 'finished'; name: string; larger?: boolean }
  | { kind: 'cancelled'; cleaned: boolean }
  | { kind: 'failed'; message: string; cleaned: boolean };

/** `saved` is the output's file name; Rust keeps its path for Show in folder. */
export type JobState =
  | { stage: 'idle' }
  | { stage: 'starting' | 'converting' | 'validating'; name: string; fraction: number | null }
  | { stage: 'ended'; name: string; message: string; saved: string | null; ok: boolean };

/** Why the chosen file and preset cannot be converted, or `null` when they can. */
export function blocker(detail: FileDetail | undefined, preset: Preset, track: number | null) {
  if (!detail) return 'Wait until this file has been read.';
  if ('error' in detail) return detail.error;
  const tracks = detail.summary.audio;
  if (tracks.length === 0) return 'This file has no audio track to convert.';
  const chosen = tracks.find((item) => item.index === track) ?? tracks[0];
  if (preset === 'm4aCopy' && chosen.codec !== 'aac') {
    const codec = chosen.codec ? chosen.codec.toUpperCase() : 'an unknown format';
    return `This track is ${codec}, not AAC, so it cannot be copied. Choose MP3 instead.`;
  }
  return null;
}

/** The job state after `event`. */
export function advance(state: JobState, event: ConvertEvent): JobState {
  if (state.stage === 'idle' || state.stage === 'ended') return state;
  const { name } = state;
  switch (event.kind) {
    case 'started':
      // Stays indeterminate until FFmpeg reports how far it got.
      return { stage: 'converting', name, fraction: null };
    case 'progress':
      return { stage: 'converting', name, fraction: event.fraction };
    case 'validating':
      return { stage: 'validating', name, fraction: 1 };
    case 'finished':
      return {
        stage: 'ended',
        name,
        ok: true,
        saved: event.name,
        message: event.larger
          ? `Saved ${event.name} next to the original. It is larger than the original.`
          : `Saved ${event.name} next to the original.`,
      };
    case 'cancelled':
      return {
        stage: 'ended',
        name,
        ok: false,
        saved: null,
        message: event.cleaned
          ? 'Conversion cancelled. No output was kept.'
          : 'Conversion cancelled, but a temporary file could not be removed.',
      };
    case 'failed':
      return {
        stage: 'ended',
        name,
        ok: false,
        saved: null,
        message: event.cleaned
          ? event.message
          : `${event.message} A temporary file could not be removed.`,
      };
  }
}

/** Status text for a running job, such as "Converting song.mp4: 42%". */
export function runningText(state: JobState): string {
  switch (state.stage) {
    case 'starting':
      return `Reading ${state.name}…`;
    case 'converting':
      return state.fraction === null
        ? `Converting ${state.name}…`
        : `Converting ${state.name}: ${Math.round(state.fraction * 100)}%`;
    case 'validating':
      return `Checking the result for ${state.name}…`;
    default:
      return '';
  }
}
