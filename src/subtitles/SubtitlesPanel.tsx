import { Channel, invoke } from "@tauri-apps/api/core";
import { useId, useRef, useState } from "react";
import type { FileDetail } from "../convert/inspection";
import {
  advance,
  type ConvertEvent,
  endingText,
  type JobState,
  runningText,
} from "../convert/job";
import { StatusLine } from "../StatusLine";
import { type Message, say, useI18n } from "../i18n/i18n";
import {
  type ExtractSubtitlesPreset,
  saveBlocker,
  subtitleVideos,
  trackNote,
  trackText,
} from "./model";

/** Rust's own words for a failure, or `fallback` when it gave none. */
function errorText(error: unknown, fallback: Message): string | Message {
  return typeof error === "string" ? error : fallback;
}

/**
 * The subtitle tracks of a chosen video, and saving one as a text file next to it. Shown on
 * the Convert page when a chosen video has subtitle tracks. Rust checks the track again and
 * says why it refuses it.
 */
export function SubtitlesPanel({
  desktop,
  selection = 0,
  generation = null,
  names,
  details,
  onEnded,
}: {
  desktop: boolean;
  /** Changes with every accepted pick or drop, even of files with the same names. */
  selection?: number;
  /** The native selection the details describe, so Rust refuses a video chosen since. */
  generation?: number | null;
  names: string[];
  details: (FileDetail | undefined)[];
  /** Called when a job has ended, however it ended. */
  onEnded?: () => void;
}) {
  const { t } = useI18n();
  const id = useId();
  const [videoItem, setVideoItem] = useState<number | null>(null);
  const [picked, setPicked] = useState<number | null>(null);
  const [job, setJob] = useState<JobState>({ stage: "idle" });
  // The native ID of the running job, once Rust has claimed it. Cancel names it.
  const [jobId, setJobId] = useState<number | null>(null);
  // The ID of the last job started, kept after it ends for Show in folder.
  const [lastJob, setLastJob] = useState<number | null>(null);
  const [cancelling, setCancelling] = useState(false);
  // Rust's words, or a message written in the language shown.
  const [notice, setNotice] = useState<string | Message>("");
  const runs = useRef(0);
  const running =
    job.stage === "starting" ||
    job.stage === "converting" ||
    job.stage === "validating";

  // A new selection starts again at its first video. A running job keeps going.
  const [shownSelection, setShownSelection] = useState(selection);
  if (selection !== shownSelection) {
    setShownSelection(selection);
    setVideoItem(null);
    setPicked(null);
    if (!running) setJob({ stage: "idle" });
  }

  const videos = subtitleVideos(details);
  // A job started here stays shown until it has ended and another selection is made, even
  // when the files chosen since have no subtitles, so its ending and Show in folder stay.
  if (videos.length === 0 && job.stage === "idle") return null;
  const video = videos.find((entry) => entry.item === videoItem) ?? videos[0];
  const tracks = video?.tracks ?? [];
  const track = tracks.find((entry) => entry.index === picked) ?? tracks[0];
  const blocked = saveBlocker(track);

  function choose(change: () => void) {
    change();
    if (job.stage === "ended") setJob({ stage: "idle" });
  }

  async function save() {
    if (running || generation === null || !video || !track || blocked) return;
    const current = ++runs.current;
    const name = names[video.item] ?? "";
    setNotice("");
    setJobId(null);
    setLastJob(null);
    setCancelling(false);
    setJob({ stage: "starting", name, fraction: null });
    const channel = new Channel<ConvertEvent>((event) => {
      if (current !== runs.current) return;
      setJob((state) => advance(state, event));
      if (
        event.kind === "finished" ||
        event.kind === "cancelled" ||
        event.kind === "failed" ||
        event.kind === "skipped"
      ) {
        setJobId(null);
        onEnded?.();
      }
    });
    const preset: ExtractSubtitlesPreset = { extractSubtitles: track.index };
    try {
      const claimed = await invoke<number>("start_subtitles", {
        generation,
        item: video.item,
        preset,
        subtitleFile: null,
        channel,
      });
      // Cancel shows only while the job runs, so one that already ended ignores this.
      if (current === runs.current) {
        setLastJob(claimed);
        setJobId(claimed);
      }
    } catch (error) {
      if (current !== runs.current) return;
      setJob({
        stage: "ended",
        name,
        ok: false,
        saved: null,
        ending: {
          kind: "failed",
          message: say(errorText(error, { key: "subtitles.startFailed" }), t),
          cleaned: true,
        },
      });
    }
  }

  async function cancel() {
    if (jobId === null) return;
    setCancelling(true);
    try {
      await invoke<boolean>("cancel_conversion", { job: jobId });
    } catch (error) {
      setCancelling(false);
      setNotice(errorText(error, { key: "subtitles.cancelFailed" }));
    }
  }

  async function showOutput() {
    if (lastJob === null) return;
    setNotice("");
    try {
      await invoke("show_conversion_output", { job: lastJob });
    } catch (error) {
      setNotice(errorText(error, { key: "convert.folderFailed" }));
    }
  }

  const status =
    job.stage === "ended" ? endingText(job.ending, t) : runningText(job, t);

  return (
    <section
      className="convert-panel subtitles-panel"
      aria-labelledby={`${id}-title`}
    >
      <h3 id={`${id}-title`}>{t("subtitles.title")}</h3>
      <p className="hint">{t("subtitles.about")}</p>
      {videos.length > 1 && (
        <label className="field">
          <span>{t("subtitles.video")}</span>
          <select
            value={video?.item ?? ""}
            disabled={running}
            onChange={(event) =>
              choose(() => {
                setVideoItem(Number(event.target.value));
                setPicked(null);
              })
            }
          >
            {videos.map((entry) => (
              <option key={entry.item} value={entry.item}>
                {names[entry.item]}
              </option>
            ))}
          </select>
        </label>
      )}
      {video && (
        <fieldset className="subtitle-tracks presets" disabled={running}>
          <legend>{t("subtitles.tracks")}</legend>
          {tracks.map((entry, at) => {
            const note = trackNote(entry);
            return (
              <label key={entry.index} className="preset">
                <input
                  type="radio"
                  name={`${id}-track`}
                  checked={entry.index === track?.index}
                  onChange={() => choose(() => setPicked(entry.index))}
                />
                <span>
                  {trackText(entry, at + 1, t)}
                  {note && <small>{say(note, t)}</small>}
                </span>
              </label>
            );
          })}
        </fieldset>
      )}

      {(running || video) && (
        <div className="row">
          {running ? (
            <button
              type="button"
              className="btn"
              disabled={jobId === null || cancelling}
              onClick={() => void cancel()}
            >
              {t(cancelling ? "convert.cancelling" : "convert.cancel")}
            </button>
          ) : (
            <button
              type="button"
              className="btn"
              disabled={!desktop || generation === null || blocked !== null}
              onClick={() => void save()}
            >
              {t("subtitles.save")}
            </button>
          )}
          {!running && blocked && <p className="hint">{say(blocked, t)}</p>}
        </div>
      )}

      {running && (
        <div className="job">
          <progress
            max={1}
            value={
              job.stage === "starting" ? undefined : (job.fraction ?? undefined)
            }
            aria-label={t("subtitles.progress")}
          />
        </div>
      )}
      <StatusLine
        className="job-status"
        ok={job.stage === "ended" ? job.ok : undefined}
        text={running && cancelling ? t("convert.cancelling") : status}
        urgent={!running || cancelling}
      />
      {job.stage === "ended" && job.saved && lastJob !== null && (
        <button
          type="button"
          className="btn btn-quiet"
          onClick={() => void showOutput()}
        >
          {t("convert.showInFolder")}
        </button>
      )}
      <p role="alert" className="warning" hidden={!notice}>
        {say(notice, t)}
      </p>
    </section>
  );
}
