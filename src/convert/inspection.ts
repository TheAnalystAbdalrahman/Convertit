/** Formatting for FFprobe inspection results shown in Convert. */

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

/** Sent by Rust while it inspects the chosen files. Indexes follow the chosen order. */
export type InspectUpdate =
  | { kind: 'started'; count: number; engineVersion: string; generation: number }
  | { kind: 'engineUnavailable'; message: string }
  | { kind: 'file'; index: number; summary: MediaSummary | null; error: string | null }
  | { kind: 'done' }
  | { kind: 'superseded' };

export type FileDetail = { summary: MediaSummary } | { error: string };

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
