import { useEffect, useRef, useState } from 'react';

/** The shortest time between two progress updates read out by a screen reader. */
export const SPOKEN_INTERVAL_MS = 5000;

/**
 * `text` as a screen reader should hear it. An `urgent` text, such as an ending, an error or
 * Cancelling…, is passed on at once. Progress that changes many times a second, or once per file in
 * a long queue, is passed on at most once every `interval` milliseconds, always the latest.
 */
export function useSpoken(text: string, urgent: boolean, interval = SPOKEN_INTERVAL_MS): string {
  const [spoken, setSpoken] = useState(text);
  const last = useRef(Number.NEGATIVE_INFINITY);
  useEffect(() => {
    const speak = () => {
      last.current = Date.now();
      setSpoken(text);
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
 * {@link useSpoken} passes it on.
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
      <p className={className} aria-hidden="true" data-ok={ok}>
        {text}
      </p>
      <p role="status" className="visually-hidden">
        {spoken}
      </p>
    </>
  );
}
