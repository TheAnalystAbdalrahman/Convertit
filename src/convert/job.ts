/** Convert job model: what can be converted, and how a running job reads on the page. */
import { IMAGE_FORMAT_NAMES, type FileDetail, type ImageFormat } from './inspection';

export type AudioPreset = 'mp3' | 'original' | 'm4aCopy' | 'mp3Small' | 'm4aSmall' | 'wav' | 'flac';
export type ImageQuality = 'high' | 'balanced' | 'small';

export interface ImagePreset {
  format: ImageFormat;
  quality: ImageQuality;
}

/** What a conversion makes: an audio preset's name, or an image format and quality. */
export type Preset = AudioPreset | ImagePreset;

/** A part of a file, in milliseconds from its start. */
export interface CutPart {
  startMs: number;
  endMs: number;
}

/** Fast copies the streams from the keyframe before the start; accurate re-encodes the audio. */
export type CutMode = 'fast' | { accurate: AudioPreset };

/** A part cut out of a file, and how. */
export interface CutPreset {
  part: CutPart;
  cut: CutMode;
}

/** Pages copied out of a PDF: `last` is `null` for every page from `first` to the end. */
export interface PdfPagesPreset {
  pdfPages: { first: number; last: number | null };
}

/** A change to a PDF's chosen pages: a clockwise turn in degrees, or deleting or
 * extracting them. */
export interface PdfEditPreset {
  pdfEdit: { rotate: 90 | 180 | 270 } | 'delete' | 'extract';
}

/** What a recorded job did: a conversion's preset, `'merge'` for files joined into one, a
 * part cut out of a file, pages copied out of a PDF, `'pdfOptimize'` for a PDF made
 * smaller, or a change to a PDF's pages. */
export type JobPreset = Preset | 'merge' | CutPreset | PdfPagesPreset | 'pdfOptimize' | PdfEditPreset;

export function isCutPreset(preset: JobPreset): preset is CutPreset {
  return typeof preset === 'object' && 'part' in preset;
}

export function isPdfPagesPreset(preset: JobPreset): preset is PdfPagesPreset {
  return typeof preset === 'object' && 'pdfPages' in preset;
}

export function isPdfEditPreset(preset: JobPreset): preset is PdfEditPreset {
  return typeof preset === 'object' && 'pdfEdit' in preset;
}

/** A time as people read it, as Rust writes it: `0:05`, `1:02:03` or `1:05.25`. */
export function clock(ms: number): string {
  const hours = Math.floor(ms / 3_600_000);
  const minutes = Math.floor(ms / 60_000) % 60;
  const seconds = Math.floor(ms / 1000) % 60;
  const two = (value: number) => String(value).padStart(2, '0');
  const whole = hours > 0 ? `${hours}:${two(minutes)}:${two(seconds)}` : `${minutes}:${two(seconds)}`;
  const rest = ms % 1000;
  return rest === 0 ? whole : `${whole}.${String(rest).padStart(3, '0').replace(/0+$/, '')}`;
}

export function isImagePreset(preset: Preset): preset is ImagePreset {
  return typeof preset === 'object';
}

export const PRESETS: { value: AudioPreset; label: string; hint: string }[] = [
  { value: 'mp3', label: 'MP3', hint: 'Plays everywhere. Re-encoded at high quality.' },
  {
    value: 'original',
    label: 'Keep original',
    hint: 'Copies the audio as it is into M4A, MP3, FLAC or WAV. Other audio is converted, and you are told.',
  },
  { value: 'mp3Small', label: 'MP3, smaller', hint: 'About 115 kbit/s. Fine for speech and casual listening.' },
  {
    value: 'm4aSmall',
    label: 'M4A, 128 kbit/s',
    hint: 'Re-encoded to AAC at a fixed 128 kbit/s.',
  },
  { value: 'wav', label: 'WAV', hint: 'Uncompressed 16-bit audio for editing. Large files.' },
  { value: 'flac', label: 'FLAC', hint: 'Lossless up to 24-bit audio; deeper audio is kept at 24 bits. Larger than MP3 or M4A.' },
];

export const IMAGE_FORMATS: { value: ImageFormat; label: string; hint: string }[] = [
  { value: 'jpeg', label: 'JPEG', hint: 'For photos. Transparent areas become white.' },
  { value: 'png', label: 'PNG', hint: 'Lossless, keeps transparency. Often larger.' },
  { value: 'webp', label: 'WebP', hint: 'Small files that keep transparency.' },
];

export const QUALITIES: { value: ImageQuality; label: string; hint: string }[] = [
  { value: 'high', label: 'High quality', hint: 'Hard to tell from the original.' },
  { value: 'balanced', label: 'Balanced', hint: 'Good quality at a smaller size.' },
  { value: 'small', label: 'Small size', hint: 'Smallest files; detail may soften.' },
];

/** Such as "MP3", "WebP, small size", "Merge", "Split 0:02.5 to 0:04.5, fast",
 * "Pages 1-3", "Rotate pages 90°" or "Delete pages". */
export function presetLabel(preset: JobPreset): string {
  if (preset === 'merge') return 'Merge';
  if (preset === 'pdfOptimize') return 'Optimize PDF';
  if (isPdfEditPreset(preset)) {
    const { pdfEdit } = preset;
    if (pdfEdit === 'delete') return 'Delete pages';
    if (pdfEdit === 'extract') return 'Extract pages';
    return `Rotate pages ${pdfEdit.rotate}°`;
  }
  if (isPdfPagesPreset(preset)) {
    const { first, last } = preset.pdfPages;
    if (last === null) return `Pages ${first} to the end`;
    return first === last ? `Page ${first}` : `Pages ${first}-${last}`;
  }
  if (isCutPreset(preset)) {
    const { part, cut } = preset;
    const how = cut === 'fast' ? 'fast' : `accurate, ${presetLabel(cut.accurate)}`;
    return `Split ${clock(part.startMs)} to ${clock(part.endMs)}, ${how}`;
  }
  // "M4A, original quality" is no longer offered, but older jobs in the history used it.
  if (preset === 'm4aCopy') return 'M4A, original quality';
  if (!isImagePreset(preset)) return PRESETS.find((item) => item.value === preset)?.label ?? preset;
  const quality = QUALITIES.find((item) => item.value === preset.quality)?.label ?? preset.quality;
  return `${IMAGE_FORMAT_NAMES[preset.format] ?? preset.format}, ${quality.toLowerCase()}`;
}

export interface Progress {
  outSeconds: number | null;
  fraction: number | null;
  done: boolean;
}

/** Sent by Rust during a conversion: updates, then exactly one ending. */
export type ConvertEvent =
  | { kind: 'started'; track: number }
  | { kind: 'merging' }
  | { kind: 'cutting' }
  | { kind: 'optimizing' }
  | { kind: 'cutAt'; startMs: number; endMs: number }
  | ({ kind: 'progress' } & Progress)
  | { kind: 'validating' }
  | { kind: 'finished'; name: string; larger?: boolean; sizes?: { before: number; after: number }; note?: string }
  | { kind: 'cancelled'; cleaned: boolean }
  | { kind: 'failed'; message: string; cleaned: boolean }
  | { kind: 'skipped'; message: string; cleaned: boolean };

/** `saved` is the output's file name; Rust keeps its path for Show in folder. */
export type JobState =
  | { stage: 'idle' }
  | { stage: 'starting' | 'converting' | 'validating'; name: string; fraction: number | null }
  | { stage: 'ended'; name: string; message: string; saved: string | null; ok: boolean };

/** Why the chosen file and preset cannot be converted, or `null` when they can. */
export function blocker(detail: FileDetail | undefined, preset: Preset, track: number | null) {
  if (!detail) return 'Wait until this file has been read.';
  if ('error' in detail) return detail.error;
  if ('image' in detail) {
    return isImagePreset(preset) ? null : 'This is an image. Choose JPEG, PNG or WebP.';
  }
  if ('pdf' in detail) return 'This is a PDF. Convert works with audio, video and image files.';
  if (isImagePreset(preset)) return 'This is not an image. Choose an audio format.';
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
    case 'merging':
    case 'cutting':
    case 'optimizing':
      // Stays indeterminate until FFmpeg reports how far it got.
      return { stage: 'converting', name, fraction: null };
    case 'progress':
      return { stage: 'converting', name, fraction: event.fraction };
    case 'validating':
      return { stage: 'validating', name, fraction: 1 };
    case 'cutAt':
      // The Split page shows where a fast cut starts; elsewhere the ending says enough.
      return state;
    case 'finished':
      return {
        stage: 'ended',
        name,
        ok: true,
        saved: event.name,
        message: [
          `Saved ${event.name} next to the original.`,
          event.larger ? 'It is larger than the original.' : null,
          event.note ?? null,
        ]
          .filter(Boolean)
          .join(' '),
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
    case 'skipped':
      // The file was left as it is on purpose, such as a PDF that would not get smaller.
      return {
        stage: 'ended',
        name,
        ok: true,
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
