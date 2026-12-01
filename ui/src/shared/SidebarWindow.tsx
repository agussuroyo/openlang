// The frame Settings and History share: a titled sidebar to drag the window by, the page beside it.
import type { KeyboardEvent, ReactNode } from 'react';
import { useBlendedChrome } from './chrome';

/** Room at the sides of a page, less in a narrow window. */
export const gutter = 'px-8 max-[700px]:px-5';
/** Room above a page's first content. On macOS the strip for the window buttons takes most of it. */
export const pageTop = 'pt-7 in-data-[chrome=blend]:pt-1';
export const pageTitle = 'text-[22px] leading-tight font-semibold tracking-[-0.02em]';
/** What every sidebar entry shares; the current one has `aria-current="page"`. */
export const navItem =
  'rounded-control px-2.5 transition-colors duration-150 ease-out aria-[current=page]:bg-fill-3 [@media(hover:hover)]:hover:bg-fill-2';

/** Up and down move through a sidebar like a list: the index to go to, or null for any other key. */
export function arrowTo(e: KeyboardEvent, at: number, count: number): number | null {
  const move = ({ ArrowDown: 1, ArrowUp: -1 } as Record<string, number>)[e.key];
  if (!move || count === 0) return null;
  e.preventDefault();
  return (at + move + count) % count;
}

/** The page beside the sidebar is the window's main landmark; its own heading is its h1. */
export function SidebarWindow(props: {
  /** The grid-cols class that sizes the sidebar. */
  columns: string;
  title: string;
  sidebar: ReactNode;
  children: ReactNode;
}) {
  useBlendedChrome();
  return (
    <div className={`grid h-full ${props.columns} bg-card`}>
      <aside
        data-tauri-drag-region
        className="side flex min-h-0 flex-col gap-3 overflow-y-auto bg-fill-1 px-2.5 py-5"
      >
        <p className="pointer-events-none px-2.5 text-[15px] font-semibold tracking-[-0.01em]">
          {props.title}
        </p>
        {props.sidebar}
      </aside>
      <main className="flex min-h-0 min-w-0 flex-col">
        <div data-tauri-drag-region className="strip hidden h-9.5 flex-none" />
        {props.children}
      </main>
    </div>
  );
}
