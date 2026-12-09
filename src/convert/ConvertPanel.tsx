import { Channel, invoke } from '@tauri-apps/api/core';
import { useEffect, useId, useRef, useState } from 'react';
import type { FileDetail } from './inspection';
import { trackLabel } from './inspection';
import {
  type AudioPreset,
  blocker,
  imageFormats,
  type ImageQuality,
  isImagePreset,
  isVideoPreset,
  type Preset,
  presets,
  qualities,
  type SizeCap,
  sizeCaps,
  videoPresets,
} from './job';
import type { ImageFormat } from './inspection';
import { applyEvent, type BatchEvent, batchStatus, isActive, planBatch, type Row, rowStatus } from './queue';
import { VirtualList } from './VirtualList';
import { StatusLine } from '../StatusLine';
import { type Message, say, type Translate, useI18n } from '../i18n/i18n';

const ROW_HEIGHT = 64;
const LIST_HEIGHT = ROW_HEIGHT * 6;

interface Limits {
  default: number;
  max: number;
}

/** One batch on the page. `job` is Rust's ID for it, once Start has answered. */
interface Run {
  rows: Row[];
  job: number | null;
  done: boolean;
}

/** PNG is always lossless: its qualities only change how hard it is compressed. */
function pngHint(quality: ImageQuality, t: Translate) {
  return t(quality === 'small' ? 'convert.pngSmaller' : 'convert.pngLossless');
}

/** Rust's own words for a failure, or `fallback` when it gave none. */
function errorText(error: unknown, fallback: Message): string | Message {
  return typeof error === 'string' ? error : fallback;
}

/**
 * Converts the chosen files as one batch, a few at a time, with progress, Cancel and Show
 * in folder for each file. One file reads as a single conversion.
 */
export function ConvertPanel({
  desktop,
  selection = 0,
  generation = null,
  names,
  details,
  unreadable = null,
  onEnded,
}: {
  desktop: boolean;
  /** Changes with every accepted pick or drop, even of files with the same names. */
  selection?: number;
  /** The native selection the details describe. Start names it, so Rust refuses to apply
   * these choices to files chosen since. */
  generation?: number | null;
  names: string[];
  details: (FileDetail | undefined)[];
  /** Why no chosen file can be read, when that is known. */
  unreadable?: string | Message | null;
  /** Called when a batch has ended, however it ended. */
  onEnded?: () => void;
}) {
  const { t } = useI18n();
  const audioPresets = presets(t);
  const formats = imageFormats(t);
  // Video choices share the radio group, so their values are told apart from audio ones.
  const videoChoices = videoPresets(t).map((item) => ({ ...item, value: `video-${item.value}`, quality: item.value }));
  const id = useId();
  const [fileIndex, setFileIndex] = useState(0);
  // The chosen format: an audio preset, or an image format used with `quality`.
  const [choice, setChoice] = useState<string>('mp3');
  const [maxSize, setMaxSize] = useState<SizeCap | 'original'>('original');
  const [quality, setQuality] = useState<ImageQuality>('balanced');
  // The audio track picked for each file; others use their first track.
  const [tracks, setTracks] = useState<ReadonlyMap<number, number>>(new Map());
  const [limits, setLimits] = useState<Limits | null>(null);
  const [atOnce, setAtOnce] = useState<number | null>(null);
  const [batch, setBatch] = useState<Run | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [stopping, setStopping] = useState<ReadonlySet<number>>(new Set());
  // Rust's words, or a message written in the language shown.
  const [notice, setNotice] = useState<string | Message>('');
  const run = useRef(0);
  // The run whose start_batch has not answered yet. A Cancel then waits for it, because
  // Rust claims the batch only when that call runs.
  const pending = useRef<{ run: number; cancel: boolean } | null>(null);

  useEffect(() => {
    if (!desktop) return;
    let live = true;
    invoke<Limits>('conversion_limits')
      .then((found) => {
        if (live) setLimits(found);
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [desktop]);

  // A new selection starts again at its first file, with every file on its first track. A
  // running batch keeps going: the panel is not remounted.
  const [shownSelection, setShownSelection] = useState(selection);
  if (selection !== shownSelection) {
    setShownSelection(selection);
    setFileIndex(0);
    setTracks(new Map());
    if (batch?.done) setBatch(null);
  }

  const detailOf = (index: number) => details[index] ?? (unreadable ? { error: unreadable } : undefined);
  const tracksOf = (index: number) => {
    const detail = detailOf(index);
    return detail && 'summary' in detail ? detail.summary.audio : [];
  };
  const trackOf = (index: number) => {
    const audio = tracksOf(index);
    const picked = tracks.get(index);
    return audio.some((item) => item.index === picked) ? (picked ?? null) : (audio[0]?.index ?? null);
  };

  const imageFormat = formats.find((item) => item.value === choice)?.value;
  const videoQuality = videoChoices.find((item) => item.value === choice)?.quality;
  const preset: Preset = imageFormat
    ? { format: imageFormat, quality }
    : videoQuality
      ? { video: videoQuality, ...(maxSize === 'original' ? {} : { maxSize }) }
      : (choice as AudioPreset);
  const forAudio = !isImagePreset(preset) && !isVideoPreset(preset);
  const index = fileIndex < names.length ? fileIndex : 0;
  const fileTracks = tracksOf(index);
  const chosenTrack = trackOf(index);
  // A video conversion keeps every audio track, so it names none.
  const plan = planBatch(names, detailOf, preset, isVideoPreset(preset) ? () => null : trackOf);
  const ready = plan.items.length;
  const running = batch !== null && !batch.done;
  const limit = limits ? Math.min(atOnce ?? limits.default, limits.max) : 1;

  function update(current: number, change: (state: Run) => Run) {
    if (current === run.current) setBatch((state) => (state ? change(state) : state));
  }

  async function start() {
    if (running || ready === 0 || generation === null) return;
    const current = ++run.current;
    const { rows, items } = plan;
    const rowOf = new Map(rows.flatMap((row, at) => (row.item === null ? [] : [[row.item, at] as const])));
    setNotice('');
    setCancelling(false);
    setStopping(new Set());
    setBatch({ rows, job: null, done: false });
    const channel = new Channel<BatchEvent>((message) => {
      if (message.kind === 'done') {
        update(current, (state) => ({ ...state, done: true }));
        if (current === run.current) onEnded?.();
        return;
      }
      const at = rowOf.get(message.item);
      if (at === undefined) return;
      update(current, (state) => ({
        ...state,
        rows: state.rows.map((row, i) => (i === at ? applyEvent(row, message.event) : row)),
      }));
    });
    const mine = { run: current, cancel: false };
    pending.current = mine;
    let job: number;
    try {
      job = await invoke<number>('start_batch', { generation, items, preset, atOnce: limit, channel });
    } catch (error) {
      if (current !== run.current) return;
      setBatch(null);
      setNotice(errorText(error, { key: 'convert.startFailed' }));
      return;
    } finally {
      // An older run answering late must not clear a newer run's pending start.
      if (pending.current === mine) pending.current = null;
    }
    update(current, (state) => ({ ...state, job }));
    if (mine.cancel && current === run.current) void sendCancel(current, job);
  }

  async function sendCancel(current: number, job: number) {
    try {
      await invoke<boolean>('cancel_conversion', { job });
    } catch (error) {
      if (current !== run.current) return;
      setCancelling(false);
      setNotice(errorText(error, { key: 'convert.cancelFailed' }));
    }
  }

  function cancelAll() {
    // Acknowledged at once; sent as soon as Rust has the batch.
    setCancelling(true);
    if (pending.current?.run === run.current) pending.current.cancel = true;
    else if (batch?.job != null) void sendCancel(run.current, batch.job);
  }

  async function cancelItem(item: number) {
    if (batch?.job == null) return;
    setStopping((items) => new Set(items).add(item));
    try {
      await invoke<boolean>('cancel_batch_item', { job: batch.job, item });
    } catch (error) {
      setNotice(errorText(error, { key: 'convert.cancelFailed' }));
    }
  }

  async function showOutput(item: number) {
    if (batch?.job == null) return;
    setNotice('');
    try {
      await invoke('show_batch_output', { job: batch.job, item });
    } catch (error) {
      setNotice(errorText(error, { key: 'convert.folderFailed' }));
    }
  }

  if (names.length === 0) return null;

  const single = batch?.rows.length === 1 ? batch.rows[0] : null;
  const reason = names.length === 1 ? blocker(detailOf(0), preset, trackOf(0)) : null;
  const skipped = names.length - ready;

  // Before a batch runs, several files that are not all convertible show what will be
  // skipped and why. A finished batch stays until the choices change.
  const preview = !batch && names.length > 1 && skipped > 0;
  const shown = batch?.rows ?? (preview ? plan.rows : null);

  function renderRow(at: number) {
    const row = shown![at];
    const item = batch ? row.item : null;
    const text =
      item !== null && stopping.has(item) && isActive(row)
        ? t('convert.cancelling')
        : !batch && row.state.stage === 'waiting'
          ? t('convert.willConvert')
          : rowStatus(row, t);
    return (
      <div className="queue-row" data-outcome={row.outcome ?? undefined}>
        <span className="file-name" title={row.name}>
          {row.name}
        </span>
        <span className="file-detail" title={text}>
          {text}
        </span>
        {item !== null && isActive(row) && (
          <button
            type="button"
            className="btn btn-quiet"
            disabled={batch?.job == null || stopping.has(item) || cancelling}
            aria-label={t('convert.cancelNamed', { name: row.name })}
            onClick={() => void cancelItem(item)}
          >
            {t('convert.cancel')}
          </button>
        )}
        {item !== null && row.outcome === 'converted' && (
          <button
            type="button"
            className="btn btn-quiet"
            aria-label={t('convert.showNamed', { name: row.name })}
            onClick={() => void showOutput(item)}
          >
            {t('convert.showInFolder')}
          </button>
        )}
      </div>
    );
  }

  return (
    <section className="convert-panel" aria-labelledby={`${id}-title`}>
      <h3 id={`${id}-title`}>{t('convert.title')}</h3>
      <div className="convert-fields">
        {forAudio && names.length > 1 && (
          <label className="field">
            <span>{t('convert.trackFor')}</span>
            <select
              value={index}
              disabled={running}
              onChange={(event) => setFileIndex(Number(event.target.value))}
            >
              {names.map((name, i) => (
                <option key={i} value={i}>
                  {name}
                </option>
              ))}
            </select>
          </label>
        )}
        <fieldset className="preset-groups" disabled={running}>
          <legend>{t('convert.format')}</legend>
          {[
            { group: t('convert.audio'), items: audioPresets },
            { group: t('convert.video'), items: videoChoices },
            { group: t('convert.image'), items: formats },
          ].map(({ group, items }) => (
            <fieldset key={group} className="presets">
              <legend>{group}</legend>
              {items.map((item) => (
                <label key={item.value} className="preset">
                  <input
                    type="radio"
                    name={`${id}-preset`}
                    value={item.value}
                    checked={choice === item.value}
                    onChange={() => {
                      setChoice(item.value);
                      if (batch?.done) setBatch(null);
                    }}
                  />
                  <span>
                    {item.label}
                    <small>{item.hint}</small>
                  </span>
                </label>
              ))}
            </fieldset>
          ))}
        </fieldset>
        {imageFormat && (
          <label className="field">
            <span>{t('convert.quality')}</span>
            <select
              value={quality}
              disabled={running}
              onChange={(event) => {
                setQuality(event.target.value as ImageQuality);
                if (batch?.done) setBatch(null);
              }}
            >
              {qualities(t).map((item) => (
                <option key={item.value} value={item.value}>
                  {t('convert.qualityOption', {
                    label: item.label,
                    hint: imageFormat === 'png' ? pngHint(item.value, t) : item.hint,
                  })}
                </option>
              ))}
            </select>
          </label>
        )}
        {videoQuality && (
          <label className="field">
            <span>{t('convert.maxSize')}</span>
            <select
              value={maxSize}
              disabled={running}
              onChange={(event) => {
                setMaxSize(event.target.value as SizeCap | 'original');
                if (batch?.done) setBatch(null);
              }}
            >
              <option value="original">{t('convert.maxSizeOriginal')}</option>
              {sizeCaps().map((size) => (
                <option key={size} value={size}>
                  {size}
                </option>
              ))}
            </select>
          </label>
        )}
        {forAudio && fileTracks.length > 1 && (
          <label className="field">
            <span>{t('convert.track')}</span>
            <select
              value={chosenTrack ?? ''}
              disabled={running}
              onChange={(event) => {
                setTracks((picked) => new Map(picked).set(index, Number(event.target.value)));
                if (batch?.done) setBatch(null);
              }}
            >
              {fileTracks.map((item, i) => (
                <option key={item.index} value={item.index}>
                  {t('convert.trackOption', { number: i + 1, track: trackLabel(item, t) })}
                </option>
              ))}
            </select>
          </label>
        )}
        {names.length > 1 && limits && limits.max > 1 && (
          <label className="field">
            <span>{t('convert.atOnce')}</span>
            <select value={limit} disabled={running} onChange={(event) => setAtOnce(Number(event.target.value))}>
              {Array.from({ length: limits.max }, (_, i) => i + 1).map((count) => (
                <option key={count} value={count}>
                  {t(count === limits.default ? 'convert.atOnceRecommended' : 'convert.atOnceCount', { count })}
                </option>
              ))}
            </select>
          </label>
        )}
      </div>

      <div className="row">
        {running ? (
          <button type="button" className="btn" disabled={cancelling} onClick={cancelAll}>
            {t(cancelling ? 'convert.cancelling' : batch.rows.length > 1 ? 'convert.cancelAll' : 'convert.cancel')}
          </button>
        ) : (
          <button
            type="button"
            className="btn"
            disabled={!desktop || ready === 0 || generation === null}
            onClick={() => void start()}
          >
            {t('convert.start')}
          </button>
        )}
        {!running && reason && <p className="hint">{say(reason, t)}</p>}
        {!running && names.length > 1 && (
          <p className="hint">
            {ready === 0
              ? t('convert.noneConvertible')
              : skipped > 0
                ? t('convert.someConvertible', { ready, count: names.length })
                : t('convert.allConvertible', { count: names.length })}
          </p>
        )}
      </div>

      {running && single && (
        <div className="job">
          <progress
            max={1}
            value={'fraction' in single.state ? (single.state.fraction ?? undefined) : undefined}
            aria-label={t('convert.progress', { name: single.name })}
          />
        </div>
      )}
      <StatusLine
        className="job-status"
        ok={batch?.done && single?.outcome ? single.outcome === 'converted' : undefined}
        text={batch ? (running && cancelling ? t('convert.cancelling') : batchStatus(batch.rows, batch.done, t)) : ''}
        urgent={!running || cancelling}
      />
      {shown && shown.length > 1 && (
        <VirtualList
          count={shown.length}
          rowHeight={ROW_HEIGHT}
          height={LIST_HEIGHT}
          label={t(batch ? 'convert.queue' : 'convert.toConvert')}
          renderRow={renderRow}
        />
      )}
      {single?.outcome === 'converted' && (
        <button type="button" className="btn btn-quiet" onClick={() => void showOutput(0)}>
          {t('convert.showInFolder')}
        </button>
      )}
      <p role="alert" className="warning" hidden={!notice}>
        {say(notice, t)}
      </p>
    </section>
  );
}
