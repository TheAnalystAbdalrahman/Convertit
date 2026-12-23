/** Convert job model: what can be converted, and how a running job reads on the page. */
import type { Message, Translate } from '../i18n/i18n';
import { IMAGE_FORMAT_NAMES, type FileDetail, type ImageFormat } from './inspection';
import { limitText } from '../merge/model';
import type { BurnPreset, ExtractSubtitlesPreset } from '../subtitles/model';

export type AudioPreset = 'mp3' | 'original' | 'm4aCopy' | 'mp3Small' | 'm4aSmall' | 'wav' | 'flac';
export type ImageQuality = 'high' | 'balanced' | 'small';

export interface ImagePreset {
  format: ImageFormat;
  quality: ImageQuality;
}

export type VideoQuality = 'balanced' | 'smaller';
/** The largest picture a video conversion makes, by its shorter side. */
export type SizeCap = '1080p' | '720p' | '480p';

/** A video converted to MP4 (H.264 and AAC); without `maxSize` the picture keeps its size. */
export interface VideoPreset {
  video: VideoQuality;
  maxSize?: SizeCap;
}

/** What a conversion makes: an audio preset's name, an image format and quality, or a
 * video conversion. */
export type Preset = AudioPreset | ImagePreset | VideoPreset;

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

/** An image's metadata removed into a new file: only its location, or all personal data. */
export interface MetadataPreset {
  metadata: 'location' | 'all';
}

/** A PDF protected with a password, and what opening it with the password allows. The
 * password itself is never recorded. */
export interface PdfProtectPreset {
  pdfProtect: { print: boolean; copy: boolean; edit: boolean };
}

/** Photos made into one PDF of at most this many bytes. */
export interface PhotosPdfPreset {
  photosPdf: number;
}

/** What a recorded job did: a conversion's preset, `'merge'` for files joined into one, a
 * part cut out of a file, pages copied out of a PDF, `'pdfOptimize'` for a PDF made
 * smaller, a change to a PDF's pages, an image's metadata removed, a PDF protected with a
 * password, `'pdfUnlock'` for a PDF's password removed, a video's subtitle track saved as
 * text, a video converted with subtitles burned in, or photos made into one PDF. */
export type JobPreset =
  | Preset
  | 'merge'
  | CutPreset
  | PdfPagesPreset
  | 'pdfOptimize'
  | PdfEditPreset
  | MetadataPreset
  | PdfProtectPreset
  | 'pdfUnlock'
  | ExtractSubtitlesPreset
  | BurnPreset
  | PhotosPdfPreset;

export function isPhotosPdfPreset(preset: JobPreset): preset is PhotosPdfPreset {
  return typeof preset === 'object' && 'photosPdf' in preset;
}

export function isCutPreset(preset: JobPreset): preset is CutPreset {
  return typeof preset === 'object' && 'part' in preset;
}

export function isPdfPagesPreset(preset: JobPreset): preset is PdfPagesPreset {
  return typeof preset === 'object' && 'pdfPages' in preset;
}

export function isPdfEditPreset(preset: JobPreset): preset is PdfEditPreset {
  return typeof preset === 'object' && 'pdfEdit' in preset;
}

export function isMetadataPreset(preset: JobPreset): preset is MetadataPreset {
  return typeof preset === 'object' && 'metadata' in preset;
}

export function isPdfProtectPreset(preset: JobPreset): preset is PdfProtectPreset {
  return typeof preset === 'object' && 'pdfProtect' in preset;
}

export function isExtractSubtitlesPreset(preset: JobPreset): preset is ExtractSubtitlesPreset {
  return typeof preset === 'object' && 'extractSubtitles' in preset;
}

export function isBurnPreset(preset: JobPreset): preset is BurnPreset {
  return typeof preset === 'object' && 'burn' in preset;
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
  return typeof preset === 'object' && 'format' in preset;
}

/** A video conversion, without subtitles burned in. */
export function isVideoPreset(preset: JobPreset): preset is VideoPreset {
  return typeof preset === 'object' && 'video' in preset && !('burn' in preset);
}

const AUDIO_PRESETS = ['mp3', 'original', 'mp3Small', 'm4aSmall', 'wav', 'flac'] as const satisfies AudioPreset[];
const IMAGE_FORMATS = ['jpeg', 'png', 'webp'] as const satisfies ImageFormat[];
const QUALITIES = ['high', 'balanced', 'small'] as const satisfies ImageQuality[];
const VIDEO_QUALITIES = ['balanced', 'smaller'] as const satisfies VideoQuality[];
const SIZE_CAPS = ['1080p', '720p', '480p'] as const satisfies SizeCap[];

/** The audio presets Convert offers, in order. */
export function presets(t: Translate): { value: AudioPreset; label: string; hint: string }[] {
  return AUDIO_PRESETS.map((value) => ({
    value,
    label: t(`preset.audio.${value}.label`),
    hint: t(`preset.audio.${value}.hint`),
  }));
}

export function imageFormats(t: Translate): { value: ImageFormat; label: string; hint: string }[] {
  return IMAGE_FORMATS.map((value) => ({ value, label: IMAGE_FORMAT_NAMES[value], hint: t(`preset.imageHint.${value}`) }));
}

export function qualities(t: Translate): { value: ImageQuality; label: string; hint: string }[] {
  return QUALITIES.map((value) => ({
    value,
    label: t(`preset.quality.${value}.label`),
    hint: t(`preset.quality.${value}.hint`),
  }));
}

/** The video presets Convert offers, in order. */
export function videoPresets(t: Translate): { value: VideoQuality; label: string; hint: string }[] {
  return VIDEO_QUALITIES.map((value) => ({
    value,
    label: t(`preset.video.${value}.label`),
    hint: t(`preset.video.${value}.hint`),
  }));
}

/** The largest-picture choices, after keeping the original size. */
export function sizeCaps(): SizeCap[] {
  return [...SIZE_CAPS];
}

const isAudioPreset = (preset: string): preset is (typeof AUDIO_PRESETS)[number] =>
  (AUDIO_PRESETS as readonly string[]).includes(preset);

/** Such as "MP3", "WebP, small size", "Merge", "Split 0:02.5 to 0:04.5, fast",
 * "Pages 1-3", "Rotate pages 90°", "Delete pages" or "Remove location". */
export function presetLabel(preset: JobPreset, t: Translate): string {
  if (preset === 'merge') return t('preset.merge');
  if (preset === 'pdfOptimize') return t('preset.optimizePdf');
  if (isPhotosPdfPreset(preset)) return t('preset.photosPdf', { limit: limitText(preset.photosPdf) });
  if (isMetadataPreset(preset)) {
    return preset.metadata === 'location' ? t('preset.removeLocation') : t('preset.removePersonalData');
  }
  if (isPdfProtectPreset(preset)) return t('preset.protectPdf');
  if (preset === 'pdfUnlock') return t('preset.unlockPdf');
  if (isExtractSubtitlesPreset(preset)) return t('preset.saveSubtitles');
  if (isPdfEditPreset(preset)) {
    const { pdfEdit } = preset;
    if (pdfEdit === 'delete') return t('preset.deletePages');
    if (pdfEdit === 'extract') return t('preset.extractPages');
    return t('preset.rotatePages', { degrees: pdfEdit.rotate });
  }
  if (isPdfPagesPreset(preset)) {
    const { first, last } = preset.pdfPages;
    // Page numbers in a range are written as typed, never grouped ("1000", not "1,000").
    if (last === null) return t('preset.pagesToEnd', { first: String(first) });
    return first === last
      ? t('preset.page', { first: String(first) })
      : t('preset.pages', { first: String(first), last: String(last) });
  }
  if (isCutPreset(preset)) {
    const { part, cut } = preset;
    const times = { start: clock(part.startMs), end: clock(part.endMs) };
    return cut === 'fast'
      ? t('preset.splitFast', times)
      : t('preset.splitAccurate', { ...times, preset: presetLabel(cut.accurate, t) });
  }
  if (isVideoPreset(preset) || isBurnPreset(preset)) {
    const quality = (VIDEO_QUALITIES as readonly string[]).includes(preset.video)
      ? t(`preset.video.${preset.video}.label`)
      : `MP4, ${preset.video}`;
    const label = preset.maxSize ? t('preset.videoUpTo', { preset: quality, size: preset.maxSize }) : quality;
    return isBurnPreset(preset) ? t('preset.burnSubtitles', { preset: label }) : label;
  }
  if (preset === 'm4aCopy') return t('preset.m4aCopy');
  if (!isImagePreset(preset)) return isAudioPreset(preset) ? t(`preset.audio.${preset}.label`) : preset;
  const format = IMAGE_FORMAT_NAMES[preset.format] ?? preset.format;
  return (QUALITIES as readonly string[]).includes(preset.quality)
    ? t(`preset.quality.${preset.quality}.preset`, { format })
    : `${format}, ${preset.quality}`;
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

/** How a job ended, as Rust said. */
export type Ending = Extract<ConvertEvent, { kind: 'finished' | 'cancelled' | 'failed' | 'skipped' }>;

/** `saved` is the output's file name; Rust keeps its path for Show in folder. An ended job
 * keeps how it ended, so its text is written in the language chosen when it is shown. */
export type JobState =
  | { stage: 'idle' }
  | { stage: 'starting' | 'converting' | 'validating'; name: string; fraction: number | null }
  | { stage: 'ended'; name: string; ending: Ending; saved: string | null; ok: boolean };

/** Why the chosen file and preset cannot be converted, or `null` when they can: Rust's own
 * words for a file it could not read, or a message. */
export function blocker(detail: FileDetail | undefined, preset: Preset, track: number | null): string | Message | null {
  if (!detail) return { key: 'job.notRead' };
  if ('error' in detail) return detail.error;
  if ('image' in detail) {
    return isImagePreset(preset) ? null : { key: 'job.isImage' };
  }
  if ('pdf' in detail) return { key: 'job.isPdf' };
  if (isImagePreset(preset)) return { key: 'job.notImage' };
  if (isVideoPreset(preset)) return detail.summary.hasVideo ? null : { key: 'job.noVideo' };
  const tracks = detail.summary.audio;
  if (tracks.length === 0) return { key: 'job.noAudio' };
  const chosen = tracks.find((item) => item.index === track) ?? tracks[0];
  if (preset === 'm4aCopy' && chosen.codec !== 'aac') {
    const codec = chosen.codec ? chosen.codec.toUpperCase() : { key: 'job.unknownCodec' as const };
    return { key: 'job.notAac', params: { codec } };
  }
  return null;
}

/** What an ended job says, such as "Saved song.mp3 next to the original." */
export function endingText(ending: Ending, t: Translate): string {
  const cleanedUp = (message: string, cleaned: boolean) => (cleaned ? message : t('job.notRemoved', { message }));
  switch (ending.kind) {
    case 'finished':
      return [t('job.saved', { name: ending.name }), ending.larger ? t('job.larger') : null, ending.note ?? null]
        .filter(Boolean)
        .join(' ');
    case 'cancelled':
      return ending.cleaned ? t('job.cancelled') : t('job.cancelledNotRemoved');
    case 'failed':
    case 'skipped':
      // A skipped file was left as it is on purpose, such as a PDF that would not get smaller.
      return cleanedUp(ending.message, ending.cleaned);
  }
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
      return { stage: 'ended', name, ok: true, saved: event.name, ending: event };
    case 'cancelled':
    case 'failed':
      return { stage: 'ended', name, ok: false, saved: null, ending: event };
    case 'skipped':
      return { stage: 'ended', name, ok: true, saved: null, ending: event };
  }
}

/** Status text for a running job, such as "Converting song.mp4: 42%". */
export function runningText(state: JobState, t: Translate): string {
  switch (state.stage) {
    case 'starting':
      return t('job.reading', { name: state.name });
    case 'converting':
      return state.fraction === null
        ? t('job.converting', { name: state.name })
        : t('job.convertingPercent', { name: state.name, percent: Math.round(state.fraction * 100) });
    case 'validating':
      return t('job.checking', { name: state.name });
    default:
      return '';
  }
}
