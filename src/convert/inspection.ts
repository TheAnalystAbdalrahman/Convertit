/** Formatting for the inspection results shown under chosen files. */

export interface AudioTrack {
  index: number;
  codec: string | null;
  channels: number | null;
  language: string | null;
}

export interface MediaSummary {
  container: string;
  durationSeconds: number | null;
  hasVideo: boolean;
  audio: AudioTrack[];
}

export type ImageFormat = 'jpeg' | 'png' | 'webp';

/** An image's type, and its size as it is shown, after its orientation. */
export interface ImageSummary {
  format: ImageFormat;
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
  | { error: string };

export const IMAGE_FORMAT_NAMES: Record<ImageFormat, string> = { jpeg: 'JPEG', png: 'PNG', webp: 'WebP' };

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
  return { error: update.error ?? 'This file could not be read.' };
}

/** `m:ss` or `h:mm:ss`. Unknown or invalid lengths read "unknown length". */
export function formatDuration(seconds: number | null): string {
  if (seconds === null || !Number.isFinite(seconds) || seconds < 0) return 'unknown length';
  const total = Math.round(seconds);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = String(total % 60).padStart(2, '0');
  return h ? `${h}:${String(m).padStart(2, '0')}:${s}` : `${m}:${s}`;
}

export function channelLabel(channels: number | null): string | null {
  switch (channels) {
    case null:
      return null;
    case 1:
      return 'mono';
    case 2:
      return 'stereo';
    case 6:
      return '5.1';
    case 8:
      return '7.1';
    default:
      return `${channels} channels`;
  }
}

export function trackLabel(track: AudioTrack): string {
  return [
    track.codec ? track.codec.toUpperCase() : 'Unknown format',
    channelLabel(track.channels),
    track.language,
  ]
    .filter(Boolean)
    .join(' ');
}

/** Such as "JPEG · 4000 × 3000". */
export function describeImage(image: ImageSummary): string {
  return `${IMAGE_FORMAT_NAMES[image.format]} · ${image.width} × ${image.height}`;
}

/** Such as "PDF · 12 pages", noting when the file had to be repaired to be read. */
export function describePdf(pdf: PdfSummary): string {
  const pages = pdf.pages === 1 ? '1 page' : `${pdf.pages.toLocaleString('en-US')} pages`;
  return pdf.repaired ? `PDF · ${pages} · damaged, but readable` : `PDF · ${pages}`;
}

/** The line shown under a chosen file. */
/** The line shown once every chosen file has been read; each failed file says why. */
export function inspectionSummary(count: number, failed: number): string {
  const files = `${count} file${count === 1 ? '' : 's'}`;
  if (failed === 0) return `Read ${files}.`;
  if (failed >= count) return count === 1 ? 'The file could not be read.' : `None of the ${files} could be read.`;
  return `Read ${files}. ${failed} could not be read; the others are ready.`;
}

export function describeDetail(detail: FileDetail): string {
  if ('error' in detail) return detail.error;
  if ('image' in detail) return describeImage(detail.image);
  if ('pdf' in detail) return describePdf(detail.pdf);
  return describe(detail.summary);
}

/** One line per file, such as "MOV · 0:01 · video · 2 audio tracks: 1. AAC mono, 2. AAC stereo". */
export function describe(summary: MediaSummary): string {
  const parts = [summary.container.toUpperCase(), formatDuration(summary.durationSeconds)];
  if (summary.hasVideo) parts.push('video');
  const tracks = summary.audio;
  if (tracks.length === 0) {
    parts.push('no audio');
  } else {
    const label = tracks.length === 1 ? '1 audio track' : `${tracks.length} audio tracks`;
    // Numbered in stream order, so identical tracks stay distinguishable; Convert uses the
    // same numbers when it asks which track to use. The stream index itself stays in the data.
    const listed =
      tracks.length === 1
        ? trackLabel(tracks[0])
        : tracks.map((track, i) => `${i + 1}. ${trackLabel(track)}`).join(', ');
    parts.push(`${label}: ${listed}`);
  }
  return parts.join(' · ');
}
