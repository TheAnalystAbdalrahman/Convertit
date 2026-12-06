import { useEffect, useRef, useState } from 'react';

/** The shortest time between two progress updates read out by a screen reader. */
export const SPOKEN_INTERVAL_MS = 5000;

/** What a live region should hold: the text, and a key that changes each time it is read out. */
export interface Spoken {
  text: string;
  key: number;
}

/**
 * `text` as a screen reader should hear it. An `urgent` text, such as an ending, an error or
 * Cancelling…, is passed on at once. Progress that changes many times a second, or once per file in
 * a long queue, is passed on at most once every `interval` milliseconds, always the latest.
 *
 * It starts empty, so the live region is in place before its first text. Each new text gets a new
 * key, so the same ending twice in a row, such as a retry failing as before, is read out again.
 */
export function useSpoken(text: string, urgent: boolean, interval = SPOKEN_INTERVAL_MS): Spoken {
  const [spoken, setSpoken] = useState<Spoken>({ text: '', key: 0 });
  const last = useRef(Number.NEGATIVE_INFINITY);
  const said = useRef('');
  const previous = useRef<string | null>(null);
  // Whether the text now shown has been read out, or has nothing to say.
  const heard = useRef(true);
  useEffect(() => {
    if (previous.current !== text) {
      previous.current = text;
      // Each new text is read out, even one read out before another came between.
      heard.current = text === '' && said.current === '';
    }
    // Only `urgent` changed, after this text was read out. A text still waiting, such as an
    // ending first shown as progress and then made urgent, goes on to be read out now.
    if (heard.current) return;
    const speak = () => {
      // Emptying the region says nothing, so it does not hold back the next status.
      if (text !== '') last.current = Date.now();
      said.current = text;
      heard.current = true;
      setSpoken((current) => ({ text, key: current.key + 1 }));
    };
    const wait = urgent ? 0 : last.current + interval - Date.now();
    if (wait <= 0) {
      speak();
      return;
    }
    const timer = setTimeout(speak, wait);
    return () => clearTimeout(timer);
  }, [text, urgent, interval]);
  return spoken;
}

/**
 * A status line that shows every change and lets a screen reader hear progress without being
 * flooded: the visible line is hidden from it, and a live region beside it reads the text as
 * {@link useSpoken} passes it on. Keep it mounted while there is nothing to say, with an empty
 * `text`, so its live region is in place before the first status.
 */
export function StatusLine({
  text,
  urgent,
  ok,
  className,
}: {
  text: string;
  urgent: boolean;
  ok?: boolean;
  className?: string;
}) {
  const spoken = useSpoken(text, urgent);
  return (
    <>
      <p className={className} aria-hidden="true" data-ok={ok} hidden={text === ''}>
        {text}
      </p>
      <p role="status" className="visually-hidden">
        {/* A new node each time, so a repeated text is announced as new. */}
        <span key={spoken.key}>{spoken.text}</span>
      </p>
    </>
  );
}
