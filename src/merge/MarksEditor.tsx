import { invoke } from '@tauri-apps/api/core';
import { useEffect, useRef, useState } from 'react';
import { type Message, say, useI18n } from '../i18n/i18n';
import { StatusLine } from '../StatusLine';
import {
  addMark,
  inPage,
  type Mark,
  MOST_MARKS,
  moveMark,
  type PageMarks,
  percent,
  removeMark,
  sizeMark,
  STEP,
  turnMarks,
  UNITS,
} from './marks';

/** A small picture of a page, as Rust's `photo_preview` sends it. */
interface Preview {
  url: string;
  width: number;
  height: number;
}

// The number of the last preview asked for. Rust makes only the latest, by this number, so
// each is higher than the last, also after the page is loaded again.
let lastRequest = 0;
function nextRequest(): number {
  lastRequest = Math.max(lastRequest + 1, Date.now());
  return lastRequest;
}

/** An area being dragged: by which pointer, which area, whether it is moved or sized, and
 * where it began. */
interface Drag {
  pointer: number;
  at: number;
  size: boolean;
  fromX: number;
  fromY: number;
  from: Mark;
}

/**
 * Turns one photo's page and marks the areas of it to keep sharp (#261), on a small picture
 * of the page. Every change is told to `onChange`; nothing is written until the PDF is made.
 * Areas are buttons: the arrow keys move the one in focus, Shift and an arrow key size it,
 * and Delete removes it. A mouse drags an area, or its lower corner to size it.
 */
export function MarksEditor({
  generation,
  index,
  name,
  marks,
  disabled = false,
  onChange,
  onClose,
}: {
  /** The native selection the photo is in. */
  generation: number;
  /** The photo's place in that selection. */
  index: number;
  name: string;
  marks: PageMarks;
  disabled?: boolean;
  onChange: (marks: PageMarks) => void;
  onClose: () => void;
}) {
  const { t } = useI18n();
  // The picture for these turns; `undefined` while it loads, a message if it cannot be shown.
  const [preview, setPreview] = useState<Preview | { error: string | Message } | undefined>(undefined);
  const [selected, setSelected] = useState<number | null>(null);
  const page = useRef<HTMLDivElement>(null);
  const add = useRef<HTMLButtonElement>(null);
  const drag = useRef<Drag | null>(null);
  // The area to put keyboard focus on once it is drawn.
  const focus = useRef<number | 'add' | null>(null);

  const { turns } = marks;
  useEffect(() => {
    let current = true;
    // A drag begun on the page as it was does not go on over another photo or turn.
    drag.current = null;
    setPreview(undefined);
    invoke<Preview>('photo_preview', { generation, index, turns, request: nextRequest() })
      .then((shown) => {
        if (current) setPreview(shown);
      })
      .catch((error: unknown) => {
        if (current) setPreview({ error: typeof error === 'string' ? error : { key: 'marks.previewFailed' } });
      });
    return () => {
      current = false;
    };
  }, [generation, index, turns]);

  useEffect(() => {
    const target = focus.current;
    focus.current = null;
    if (target === null) return;
    const found =
      target === 'add'
        ? add.current
        : page.current?.querySelectorAll<HTMLButtonElement>('button.area-mark')[target];
    // An area asked for while the page's picture loads is focused once it is drawn.
    if (found && !found.disabled) found.focus();
    else if (target !== 'add' || !add.current) focus.current = target;
  });

  // A job that starts while an area is dragged leaves the area where it was sent.
  useEffect(() => {
    if (disabled) drag.current = null;
  }, [disabled]);

  const count = marks.areas.length;
  const chosen = selected !== null && selected < count ? selected : null;

  function remove(at: number) {
    // The areas after it take new places: a drag under way must not follow one of them.
    drag.current = null;
    onChange(removeMark(marks, at));
    // Focus stays with the areas while there is one, else goes to Add area.
    focus.current = count > 1 ? Math.min(at, count - 2) : 'add';
    setSelected(count > 1 ? Math.min(at, count - 2) : null);
  }

  function onKey(event: React.KeyboardEvent, at: number) {
    if (disabled) return;
    if (event.key === 'Delete' || event.key === 'Backspace') {
      event.preventDefault();
      remove(at);
      return;
    }
    const steps: Record<string, [number, number]> = {
      ArrowLeft: [-STEP, 0],
      ArrowRight: [STEP, 0],
      ArrowUp: [0, -STEP],
      ArrowDown: [0, STEP],
    };
    const step = steps[event.key];
    if (!step) return;
    event.preventDefault();
    onChange(event.shiftKey ? sizeMark(marks, at, step[0], step[1]) : moveMark(marks, at, step[0], step[1]));
  }

  function startDrag(event: React.PointerEvent, at: number, size: boolean) {
    if (disabled || event.button !== 0) return;
    event.stopPropagation();
    setSelected(at);
    // One drag at a time: a second finger does not take over the first one's area.
    if (drag.current) return;
    drag.current = {
      pointer: event.pointerId,
      at,
      size,
      fromX: event.clientX,
      fromY: event.clientY,
      from: marks.areas[at],
    };
    event.currentTarget.setPointerCapture?.(event.pointerId);
  }

  function onDrag(event: React.PointerEvent) {
    if (disabled) drag.current = null;
    const moving = drag.current;
    const box = page.current?.getBoundingClientRect();
    if (!moving || moving.pointer !== event.pointerId) return;
    if (!box || box.width === 0 || box.height === 0 || moving.at >= count) return;
    const right = ((event.clientX - moving.fromX) / box.width) * UNITS;
    const down = ((event.clientY - moving.fromY) / box.height) * UNITS;
    const { from } = moving;
    const next = moving.size
      ? inPage({
          ...from,
          width: Math.min(UNITS - from.x, from.width + right),
          height: Math.min(UNITS - from.y, from.height + down),
        })
      : inPage({ ...from, x: from.x + right, y: from.y + down });
    onChange({ ...marks, areas: marks.areas.map((mark, at) => (at === moving.at ? next : mark)) });
  }

  /** Ends the drag when the pointer that began it is let go, cancelled or lost. */
  function endDrag(event: React.PointerEvent) {
    if (drag.current?.pointer === event.pointerId) drag.current = null;
  }

  const shown = preview && 'url' in preview ? preview : null;
  const area = chosen === null ? null : marks.areas[chosen];
  const status = area
    ? t('marks.areaIs', {
        at: (chosen ?? 0) + 1,
        width: percent(area.width),
        height: percent(area.height),
        left: percent(area.x),
        top: percent(area.y),
      })
    : t('marks.count', { count });

  return (
    <div className="marks-editor" role="group" aria-label={t('marks.title', { name })}>
      <p className="hint">{t('marks.about')}</p>
      <div className="row">
        <button
          type="button"
          className="btn btn-quiet"
          disabled={disabled}
          onClick={() => onChange(turnMarks(marks, false))}
        >
          {t('marks.turnLeft')}
        </button>
        <button
          type="button"
          className="btn btn-quiet"
          disabled={disabled}
          onClick={() => onChange(turnMarks(marks, true))}
        >
          {t('marks.turnRight')}
        </button>
        <button
          type="button"
          className="btn btn-quiet"
          ref={add}
          disabled={disabled || count >= MOST_MARKS}
          onClick={() => {
            onChange(addMark(marks));
            focus.current = count;
            setSelected(count);
          }}
        >
          {t('marks.add')}
        </button>
        <button
          type="button"
          className="btn btn-quiet"
          disabled={disabled || chosen === null}
          onClick={() => chosen !== null && remove(chosen)}
        >
          {t('marks.remove')}
        </button>
        <button type="button" className="btn btn-quiet" onClick={onClose}>
          {t('marks.done')}
        </button>
      </div>
      {count >= MOST_MARKS && <p className="hint">{t('marks.most', { count: MOST_MARKS })}</p>}

      {shown ? (
        <div
          className="marks-page"
          ref={page}
          style={{ aspectRatio: `${shown.width} / ${shown.height}` }}
          onPointerMove={onDrag}
          onPointerUp={endDrag}
          onPointerCancel={endDrag}
          onLostPointerCapture={endDrag}
        >
          <img src={shown.url} alt={t('marks.pageOf', { name })} draggable={false} />
          {marks.areas.map((mark, at) => (
            <button
              type="button"
              key={at}
              className="area-mark"
              data-selected={at === chosen || undefined}
              disabled={disabled}
              aria-label={t('marks.area', { at: at + 1, count })}
              style={{
                left: `${mark.x / 100}%`,
                top: `${mark.y / 100}%`,
                width: `${mark.width / 100}%`,
                height: `${mark.height / 100}%`,
              }}
              onFocus={() => setSelected(at)}
              onKeyDown={(event) => onKey(event, at)}
              onPointerDown={(event) => startDrag(event, at, false)}
            >
              <span aria-hidden="true">{at + 1}</span>
              <span className="area-mark-size" aria-hidden="true" onPointerDown={(event) => startDrag(event, at, true)} />
            </button>
          ))}
        </div>
      ) : (
        <p className="hint" data-error={preview !== undefined || undefined}>
          {preview === undefined ? t('marks.loading') : say((preview as { error: string | Message }).error, t)}
        </p>
      )}
      <StatusLine className="job-status" text={status} urgent />
    </div>
  );
}
