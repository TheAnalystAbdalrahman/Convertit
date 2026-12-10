/** What the subtitle choices show: the chosen videos with subtitle tracks, and each track. */
import type { Message, Translate } from '../i18n/i18n';
import type { FileDetail, SubtitleTrack } from '../convert/inspection';

/** A subtitle track saved as a text file, by its stream index in the video. */
export interface ExtractSubtitlesPreset {
  extractSubtitles: number;
}

/** The chosen files that are videos with at least one subtitle track, by their place in the
 * selection, with those tracks. */
export function subtitleVideos(details: (FileDetail | undefined)[]): { item: number; tracks: SubtitleTrack[] }[] {
  return details.flatMap((detail, item) =>
    detail && 'summary' in detail && detail.summary.hasVideo && detail.summary.subtitles.length > 0
      ? [{ item, tracks: detail.summary.subtitles }]
      : [],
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
export function saveBlocker(track: SubtitleTrack | undefined): Message | null {
  if (!track) return { key: 'subtitles.chooseTrack' };
  if (track.kind === 'picture') return { key: 'subtitles.pictureNotSaved' };
  if (track.kind === 'unreadable') return { key: 'subtitles.unreadableNotSaved' };
  return null;
}
