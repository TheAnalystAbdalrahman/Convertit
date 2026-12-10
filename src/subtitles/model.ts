/** What the subtitle choices show: the chosen videos, their subtitle tracks, and what can
 * be done with each. */
import type { Message, Translate } from '../i18n/i18n';
import type { FileDetail, SubtitleTrack } from '../convert/inspection';
import type { SizeCap, VideoQuality } from '../convert/job';

/** A subtitle track saved as a text file, by its stream index in the video. */
export interface ExtractSubtitlesPreset {
  extractSubtitles: number;
}

/** A video converted to MP4 with subtitles burned in: one of its tracks, by stream index, or
 * the chosen subtitle file, read in `codePage` when it is not Unicode. */
export interface BurnPreset {
  video: VideoQuality;
  maxSize?: SizeCap;
  burn: { track: number } | { file: { codePage: number } };
}

/** The subtitles chosen: one of the video's tracks, by stream index, or a subtitle file. */
export type SubtitleSource = number | 'file';

/** A subtitle file chosen in the dialog, as Rust describes it. Rust keeps its path and
 * names it by `id`. */
export interface SubtitleFile {
  id: number;
  name: string;
  /** Neither UTF-8 nor UTF-16, so its code page must be chosen. */
  needsCodePage: boolean;
}

/** The chosen files that are videos, by their place in the selection, with their subtitle
 * tracks. Any video can have a subtitle file burned in. */
export function subtitleVideos(details: (FileDetail | undefined)[]): { item: number; tracks: SubtitleTrack[] }[] {
  return details.flatMap((detail, item) =>
    detail && 'summary' in detail && detail.summary.hasVideo ? [{ item, tracks: detail.summary.subtitles }] : [],
  );
}

/** Format names people know, by FFmpeg's codec name. */
const FORMATS: Record<string, string> = {
  subrip: 'SRT',
  ass: 'ASS',
  ssa: 'SSA',
  webvtt: 'WebVTT',
  hdmv_pgs_subtitle: 'PGS',
  dvd_subtitle: 'DVD',
  dvb_subtitle: 'DVB',
};

function formatName(track: SubtitleTrack, t: Translate): string {
  if (track.codec === 'mov_text') return t('subtitles.movText');
  if (track.codec) return FORMATS[track.codec] ?? track.codec.toUpperCase();
  return track.codecTag ?? t('inspect.unknownFormat');
}

/** Such as "2. ara · SRT · Forced · Default · Signs", numbered from 1 in the video. */
export function trackText(track: SubtitleTrack, number: number, t: Translate): string {
  const details = [
    track.language,
    formatName(track, t),
    track.forced ? t('subtitles.forced') : null,
    track.default ? t('subtitles.default') : null,
    track.title,
  ].filter(Boolean);
  return t('subtitles.track', { number, details: details.join(' · ') });
}

/** What can be done with a track, when it is not plain text saved as it is. */
export function trackNote(track: SubtitleTrack): Message | null {
  if (track.kind === 'picture') return { key: 'subtitles.pictureNote' };
  if (track.kind === 'unreadable') return { key: 'subtitles.unreadableNote' };
  return track.converted ? { key: 'subtitles.convertedNote', params: { format: track.format.toUpperCase() } } : null;
}

/** Why `track` cannot be saved as text, or `null` when it can. */
export function saveBlocker(track: SubtitleTrack | 'file' | undefined): Message | null {
  if (track === 'file') return { key: 'subtitles.fileNotSaved' };
  if (!track) return { key: 'subtitles.chooseTrack' };
  if (track.kind === 'picture') return { key: 'subtitles.pictureNotSaved' };
  if (track.kind === 'unreadable') return { key: 'subtitles.unreadableNotSaved' };
  return null;
}

/** Why the chosen subtitles cannot be burned in, or `null` when they can. */
export function burnBlocker(track: SubtitleTrack | 'file' | undefined, file: SubtitleFile | null): Message | null {
  if (track === 'file') return file ? null : { key: 'subtitles.chooseFile' };
  if (!track) return { key: 'subtitles.chooseTrack' };
  return track.kind === 'unreadable' ? { key: 'subtitles.unreadableNotBurned' } : null;
}

/** The code pages named in both languages; others are named by number. */
const CODE_PAGES = [1250, 1251, 1252, 1253, 1254, 1255, 1256, 1257, 1258] as const;

/** Such as "Windows-1256 (Arabic)", marked when it is Windows' own. */
export function codePageName(page: number, system: number, t: Translate): string {
  const name = (CODE_PAGES as readonly number[]).includes(page)
    ? t(`subtitles.codePages.cp${page as (typeof CODE_PAGES)[number]}`)
    : t('subtitles.codePage', { page: String(page) });
  return page === system ? t('subtitles.systemCodePage', { name }) : name;
}

/** What a burn-in starts with: the video's settings and the chosen subtitles. */
export function burnPreset(
  video: VideoQuality,
  maxSize: SizeCap | 'original',
  source: SubtitleSource,
  codePage: number,
): BurnPreset {
  return {
    video,
    ...(maxSize === 'original' ? {} : { maxSize }),
    burn: source === 'file' ? { file: { codePage } } : { track: source },
  };
}
