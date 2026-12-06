import { type ReactNode, useState } from 'react';

/** Rows drawn beyond the visible ones, so fast scrolling does not show gaps. */
const OVERSCAN = 4;

/**
 * A scrolling list that only renders the rows in view, so a thousand rows stay cheap to
 * update. Every row is `rowHeight` pixels tall. Rows keep their place for assistive
 * technology through `aria-setsize` and `aria-posinset`.
 */
export function VirtualList({
  count,
  rowHeight,
  height,
  label,
  renderRow,
}: {
  count: number;
  rowHeight: number;
  /** The visible height in pixels. */
  height: number;
  label: string;
  renderRow: (index: number) => ReactNode;
}) {
  const [top, setTop] = useState(0);
  const first = Math.max(0, Math.floor(top / rowHeight) - OVERSCAN);
  const last = Math.min(count, Math.ceil((top + height) / rowHeight) + OVERSCAN);
  const rows: ReactNode[] = [];
  for (let index = first; index < last; index += 1) {
    rows.push(
      <li
        key={index}
        aria-setsize={count}
        aria-posinset={index + 1}
        style={{ position: 'absolute', top: index * rowHeight, height: rowHeight, left: 0, right: 0 }}
      >
        {renderRow(index)}
      </li>,
    );
  }
  return (
    <div
      className="virtual-list"
      tabIndex={0}
      role="region"
      aria-label={label}
      style={{ maxHeight: height, overflowY: 'auto' }}
      onScroll={(event) => setTop(event.currentTarget.scrollTop)}
    >
      <ul style={{ position: 'relative', height: count * rowHeight, margin: 0, padding: 0 }}>{rows}</ul>
    </div>
  );
}
