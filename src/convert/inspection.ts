/** Formatting for the inspection results shown under chosen files. */
import { type Message, say, type Translate } from '../i18n/i18n';

export interface AudioTrack {
  index: number;
  codec: string | null;
  channels: number | null;
  language: string | null;
}

/** A text subtitle file Convertit writes. */
export type TextFormat = 'srt' | 'ass' | 'vtt';

/** One subtitle track, and what can be done with it: text can be saved or burned in,
 * pictures (PGS, DVD, DVB) only burned in, and other formats neither. `converted` text
 * loses its styling when saved, as MP4's `mov_text` does. */
export type SubtitleTrack = {
  index: number;
  codec: string | null;
  /** The container's tag, for a track FFmpeg reads as data with no codec, such as `wvtt`. */
  codecTag: string | null;
  language: string | null;
  title: string | null;
  default: boolean;
  forced: boolean;
} & ({ kind: 'text'; format: TextFormat; converted: boolean } | { kind: 'picture' } | { kind: 'unreadable' });

export interface MediaSummary {
  container: string;
  durationSeconds: number | null;
  hasVideo: boolean;
  audio: AudioTrack[];
  subtitles: SubtitleTrack[];
}

/** The image formats Convertit writes. */
export type ImageFormat = 'jpeg' | 'png' | 'webp';
/** The image formats Convertit reads: those it writes, and HEIC and AVIF. */
export type SourceImageFormat = ImageFormat | 'heic' | 'avif';

/** An image's type, and its size as it is shown, after its orientation. */
export interface ImageSummary {
  format: SourceImageFormat;
  width: number;
  height: number;
}

/** A PDF's page count. `repaired` means the PDF engine had to repair the file to read it. */
export interface PdfSummary {
  pages: number;
  repaired: boolean;
}

/** Sent by Rust while it inspects the chosen files. Indexes follow the chosen order. */
export type InspectUpdate =
  | { kind: 'started'; count: number; generation: number }
  | {
      kind: 'file';
      index: number;
      summary: MediaSummary | null;
      image?: ImageSummary | null;
      pdf?: PdfSummary | null;
      error: string | null;
    }
  | { kind: 'done' }
  | { kind: 'superseded' };

export type FileDetail =
  | { summary: MediaSummary }
  | { image: ImageSummary }
  | { pdf: PdfSummary }
  /** Rust's own reason, or a message when it gave none. */
  | { error: string | Message };

export const IMAGE_FORMAT_NAMES: Record<SourceImageFormat, string> = {
  jpeg: 'JPEG',
  png: 'PNG',
  webp: 'WebP',
  heic: 'HEIC',
  avif: 'AVIF',
};

/** What one inspection update says about its file. */
export function detailOf(update: {
  summary: MediaSummary | null;
  image?: ImageSummary | null;
  pdf?: PdfSummary | null;
  error: string | null;
}): FileDetail {
  if (update.summary) return { summary: update.summary };
  if (update.image) return { image: update.image };
  if (update.pdf) return { pdf: update.pdf };
  return { error: update.error ?? { key: 'inspect.unreadable' } };
}

/** `m:ss` or `h:mm:ss`. Unknown or invalid lengths read "unknown length". */
export function formatDuration(seconds: number | null, t: Translate): string {
  if (seconds === null || !Number.isFinite(seconds) || seconds < 0) return t('inspect.unknownLength');
  const total = Math.round(seconds);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = String(total % 60).padStart(2, '0');
  return h ? `${h}:${String(m).padStart(2, '0')}:${s}` : `${m}:${s}`;
}

export function channelLabel(channels: number | null, t: Translate): string | null {
  switch (channels) {
    case null:
      return null;
    case 1:
      return t('inspect.mono');
    case 2:
      return t('inspect.stereo');
    case 6:
      return '5.1';
    case 8:
      return '7.1';
    default:
      return t('inspect.channels', { count: channels });
  }
}

export function trackLabel(track: AudioTrack, t: Translate): string {
  return [
    track.codec ? track.codec.toUpperCase() : t('inspect.unknownFormat'),
    channelLabel(track.channels, t),
    track.language,
  ]
    .filter(Boolean)
    .join(' ');
}

/** Such as "JPEG · 4000 × 3000". */
export function describeImage(image: ImageSummary, t: Translate): string {
  // Sizes are written without grouping, as image tools write them.
  return t('inspect.image', {
    format: IMAGE_FORMAT_NAMES[image.format],
    width: String(image.width),
    height: String(image.height),
  });
}

/** Such as "PDF · 12 pages", noting when the file had to be repaired to be read. */
export function describePdf(pdf: PdfSummary, t: Translate): string {
  return t(pdf.repaired ? 'inspect.pdfRepaired' : 'inspect.pdf', { count: pdf.pages });
}

/** The line shown once every chosen file has been read; each failed file says why. */
export function inspectionSummary(count: number, failed: number): Message {
  if (failed === 0) return { key: 'inspect.read', params: { count } };
  if (failed >= count) return count === 1 ? { key: 'inspect.oneUnreadable' } : { key: 'inspect.noneRead', params: { count } };
  return { key: 'inspect.someUnreadable', params: { count, failed } };
}

/** The line shown under a chosen file. */
export function describeDetail(detail: FileDetail, t: Translate): string {
  if ('error' in detail) return say(detail.error, t);
  if ('image' in detail) return describeImage(detail.image, t);
  if ('pdf' in detail) return describePdf(detail.pdf, t);
  return describe(detail.summary, t);
}

/** One line per file, such as "MOV · 0:01 · video · 2 audio tracks: 1. AAC mono, 2. AAC stereo". */
export function describe(summary: MediaSummary, t: Translate): string {
  const parts = [summary.container.toUpperCase(), formatDuration(summary.durationSeconds, t)];
  if (summary.hasVideo) parts.push(t('inspect.video'));
  const tracks = summary.audio;
  if (tracks.length === 0) {
    parts.push(t('inspect.noAudio'));
  } else {
    // Numbered in stream order, so identical tracks stay distinguishable; Convert uses the
    // same numbers when it asks which track to use. The stream index itself stays in the data.
    const list =
      tracks.length === 1
        ? trackLabel(tracks[0], t)
        : tracks
            .map((track, i) => t('inspect.trackNumbered', { number: i + 1, track: trackLabel(track, t) }))
            .join(t('queue.separator'));
    parts.push(t('inspect.tracks', { count: tracks.length, list }));
  }
  if (summary.subtitles.length > 0) parts.push(t('inspect.subtitles', { count: summary.subtitles.length }));
  return parts.join(' · ');
}
