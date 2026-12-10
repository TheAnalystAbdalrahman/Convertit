import { Channel, invoke } from "@tauri-apps/api/core";
import { useEffect, useId, useRef, useState } from "react";
import type { FileDetail } from "../convert/inspection";
import {
  advance,
  type ConvertEvent,
  endingText,
  type JobState,
  runningText,
  type SizeCap,
  sizeCaps,
  type VideoQuality,
  videoPresets,
} from "../convert/job";
import { StatusLine } from "../StatusLine";
import { type Message, say, useI18n } from "../i18n/i18n";
import {
  burnBlocker,
  burnPreset,
  codePageName,
  type ExtractSubtitlesPreset,
  saveBlocker,
  type SubtitleFile,
  type SubtitleSource,
  subtitleVideos,
  trackNote,
  trackText,
} from "./model";

/** Rust's own words for a failure, or `fallback` when it gave none. */
function errorText(error: unknown, fallback: Message): string | Message {
  return typeof error === "string" ? error : fallback;
}

type Pick = { kind: "cancelled" } | ({ kind: "chosen" } & SubtitleFile);

/**
 * The subtitles of a chosen video: saving one of its tracks as a text file next to it, or
 * burning a track or a subtitle file into an MP4 copy. Shown on the Convert page when a
 * video is chosen. Rust checks the choice again and says why it refuses it.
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
  const [picked, setPicked] = useState<SubtitleSource | null>(null);
  // The subtitle file chosen last, which Rust names by its ID.
  const [file, setFile] = useState<SubtitleFile | null>(null);
  const [codePages, setCodePages] = useState<{
    system: number;
    choices: number[];
  } | null>(null);
  const [codePage, setCodePage] = useState<number | null>(null);
  const [quality, setQuality] = useState<VideoQuality>("balanced");
  const [maxSize, setMaxSize] = useState<SizeCap | "original">("original");
  const [job, setJob] = useState<JobState>({ stage: "idle" });
  // The native ID of the running job, once Rust has claimed it. Cancel names it.
  const [jobId, setJobId] = useState<number | null>(null);
  // The ID of the last job started, kept after it ends for Show in folder.
  const [lastJob, setLastJob] = useState<number | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [picking, setPicking] = useState(false);
  // Rust's words, or a message written in the language shown.
  const [notice, setNotice] = useState<string | Message>("");
  const runs = useRef(0);
  const running =
    job.stage === "starting" ||
    job.stage === "converting" ||
    job.stage === "validating";

  useEffect(() => {
    if (!desktop) return;
    let live = true;
    invoke<{ system: number; choices: number[] } | undefined>(
      "subtitle_code_pages",
    )
      .then((found) => {
        if (live && found) setCodePages(found);
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [desktop]);

  // A new selection starts again at its first video. A running job keeps going, and a
  // chosen subtitle file stays, so it can be burned into another video.
  const [shownSelection, setShownSelection] = useState(selection);
  if (selection !== shownSelection) {
    setShownSelection(selection);
    setVideoItem(null);
    setPicked((current) => (current === "file" ? current : null));
    if (!running) setJob({ stage: "idle" });
  }

  const videos = subtitleVideos(details);
  // A job started here stays shown until it has ended and another selection is made, even
  // when the files chosen since have no video, so its ending and Show in folder stay.
  if (videos.length === 0 && job.stage === "idle") return null;
  const video = videos.find((entry) => entry.item === videoItem) ?? videos[0];
  const tracks = video?.tracks ?? [];
  const source: SubtitleSource | undefined =
    picked === "file" || tracks.some((entry) => entry.index === picked)
      ? (picked ?? undefined)
      : (tracks[0]?.index ?? "file");
  const chosen =
    source === "file" ? "file" : tracks.find((entry) => entry.index === source);
  const page = codePage ?? codePages?.system ?? null;
  const saveBlocked = saveBlocker(chosen);
  const burnBlocked = burnBlocker(chosen, file);
  const idle = !desktop || generation === null || running;

  function choose(change: () => void) {
    change();
    if (job.stage === "ended") setJob({ stage: "idle" });
  }

  async function chooseFile() {
    setPicking(true);
    setNotice("");
    try {
      const pick = await invoke<Pick>("choose_subtitle_file");
      if (pick?.kind === "chosen") {
        choose(() => {
          setFile({
            id: pick.id,
            name: pick.name,
            needsCodePage: pick.needsCodePage,
          });
          setPicked("file");
        });
      }
    } catch (error) {
      setNotice(errorText(error, { key: "subtitles.chooseFailed" }));
    } finally {
      setPicking(false);
    }
  }

  async function start(
    preset: ExtractSubtitlesPreset | ReturnType<typeof burnPreset>,
    subtitleFile: number | null,
  ) {
    if (running || generation === null || !video) return;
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
    try {
      const claimed = await invoke<number>("start_subtitles", {
        generation,
        item: video.item,
        preset,
        subtitleFile,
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

  function save() {
    if (saveBlocked || typeof source !== "number") return;
    void start({ extractSubtitles: source }, null);
  }

  function burn() {
    if (burnBlocked || source === undefined) return;
    // A Unicode file is read as Unicode whatever the code page; Windows' own is sent then.
    if (source === "file" && page === null) return;
    const preset = burnPreset(quality, maxSize, source, page ?? 0);
    void start(preset, source === "file" ? (file?.id ?? null) : null);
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
  // A file that is not Unicode needs its code page chosen. Rust checks the code page sent
  // with any file, so a file is burned in once Rust has listed them.
  const needsPage = source === "file" && file?.needsCodePage === true;
  const burnReady =
    burnBlocked === null && (source !== "file" || page !== null);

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
                setPicked((current) => (current === "file" ? current : null));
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
        <>
          <fieldset className="subtitle-tracks presets" disabled={running}>
            <legend>{t("subtitles.tracks")}</legend>
            {tracks.map((entry, at) => {
              const note = trackNote(entry);
              return (
                <label key={entry.index} className="preset">
                  <input
                    type="radio"
                    name={`${id}-track`}
                    checked={entry.index === source}
                    onChange={() => choose(() => setPicked(entry.index))}
                  />
                  <span>
                    {trackText(entry, at + 1, t)}
                    {note && <small>{say(note, t)}</small>}
                  </span>
                </label>
              );
            })}
            <label className="preset">
              <input
                type="radio"
                name={`${id}-track`}
                checked={source === "file"}
                onChange={() => choose(() => setPicked("file"))}
              />
              <span>
                {t("subtitles.file")}
                {file && <small>{file.name}</small>}
              </span>
            </label>
          </fieldset>
          {source === "file" && (
            <div className="row">
              <button
                type="button"
                className="btn btn-quiet"
                disabled={idle || picking}
                onClick={() => void chooseFile()}
              >
                {t("subtitles.chooseFileButton")}
              </button>
              {needsPage && codePages && (
                <label className="field">
                  <span>{t("subtitles.encoding")}</span>
                  <select
                    value={page ?? ""}
                    disabled={running}
                    aria-describedby={`${id}-encoding`}
                    onChange={(event) =>
                      choose(() => setCodePage(Number(event.target.value)))
                    }
                  >
                    {codePages.choices.map((choice) => (
                      <option key={choice} value={choice}>
                        {codePageName(choice, codePages.system, t)}
                      </option>
                    ))}
                  </select>
                  <small id={`${id}-encoding`} className="hint">
                    {t("subtitles.encodingHint")}
                  </small>
                </label>
              )}
            </div>
          )}

          <fieldset className="presets subtitle-burn" disabled={running}>
            <legend>{t("subtitles.burnSettings")}</legend>
            <label className="field">
              <span>{t("convert.quality")}</span>
              <select
                value={quality}
                onChange={(event) =>
                  choose(() => setQuality(event.target.value as VideoQuality))
                }
              >
                {videoPresets(t).map((item) => (
                  <option key={item.value} value={item.value}>
                    {t("convert.qualityOption", {
                      label: item.label,
                      hint: item.hint,
                    })}
                  </option>
                ))}
              </select>
            </label>
            <label className="field">
              <span>{t("convert.maxSize")}</span>
              <select
                value={maxSize}
                onChange={(event) =>
                  choose(() =>
                    setMaxSize(event.target.value as SizeCap | "original"),
                  )
                }
              >
                <option value="original">{t("convert.maxSizeOriginal")}</option>
                {sizeCaps().map((size) => (
                  <option key={size} value={size}>
                    {size}
                  </option>
                ))}
              </select>
            </label>
            <p className="hint">{t("subtitles.burnHint")}</p>
          </fieldset>
        </>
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
            <>
              <button
                type="button"
                className="btn"
                disabled={idle || saveBlocked !== null}
                onClick={save}
              >
                {t("subtitles.save")}
              </button>
              <button
                type="button"
                className="btn"
                disabled={idle || !burnReady}
                onClick={burn}
              >
                {t("subtitles.burn")}
              </button>
            </>
          )}
        </div>
      )}
      {!running && video && (saveBlocked || burnBlocked) && (
        <p className="hint">
          {[saveBlocked, burnBlocked]
            .filter((reason): reason is Message => reason !== null)
            .map((reason) => say(reason, t))
            .join(" ")}
        </p>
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
