// One session's lines. Follows the newest line until the reader scrolls up, and again once back at the end.
import { useLayoutEffect, useRef } from 'react';
import { gutter } from '../shared/SidebarWindow';
import { speakerLabel } from '../shared/speakers';
import type { HistoryLine } from '../shared/types';
import { lineText, lineTime } from './text';

/** How close to the end, in pixels, still counts as reading the newest line. */
const END = 24;

export function Lines({ lines, copy }: { lines: HistoryLine[]; copy: (text: string) => void }) {
  const scroller = useRef<HTMLDivElement>(null);
  const following = useRef(true);

  useLayoutEffect(() => {
    const el = scroller.current;
    if (el && following.current) el.scrollTop = el.scrollHeight;
  }, [lines.length]);

  const onScroll = () => {
    const el = scroller.current;
    if (el) following.current = el.scrollHeight - el.scrollTop - el.clientHeight < END;
  };

  return (
    <div ref={scroller} onScroll={onScroll} className={`pane min-h-0 flex-1 overflow-y-auto pb-10 ${gutter}`}>
      <ol className="mx-auto flex max-w-170 flex-col">
        {lines.map((line, i) => (
          <li
            key={`${String(line.at)}-${String(i)}`}
            className="group grid grid-cols-[76px_1fr_auto] gap-x-3 border-t border-fill-2 py-3 first:border-t-0"
          >
            <time
              dateTime={new Date(line.at).toISOString()}
              className="pt-0.5 text-xs text-muted tabular-nums"
            >
              {lineTime(line)}
            </time>
            <div className="flex min-w-0 flex-col gap-1 select-text">
              {line.speaker && (
                <span className="text-xs font-semibold text-text-2">{speakerLabel(line.speaker)}</span>
              )}
              <p className="text-[15px] leading-normal break-words text-text">{line.text}</p>
              {line.translation && (
                <p className="text-[15px] leading-normal break-words text-text-2">{line.translation}</p>
              )}
            </div>
            <button
              type="button"
              aria-label={`Copy line at ${lineTime(line)}`}
              title="Copy line"
              onClick={() => {
                copy(lineText(line));
              }}
              className="h-7 self-start rounded-control px-2 text-xs font-medium text-muted opacity-0 transition-opacity duration-150 ease-out group-hover:opacity-100 focus-visible:opacity-100 active:translate-y-px [@media(hover:hover)]:hover:bg-fill-2 [@media(hover:hover)]:hover:text-text [@media(hover:none)]:opacity-100"
            >
              Copy
            </button>
          </li>
        ))}
      </ol>
    </div>
  );
}
