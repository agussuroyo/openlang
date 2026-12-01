import type { ReactNode } from 'react';

const line = (d: string) => <path d={d} />;

const paths = {
  settings: (
    <>
      <path d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z" />
      <circle cx="12" cy="12" r="3" />
    </>
  ),
  history: line('M3.5 12a8.5 8.5 0 1 0 2.5-6L3.5 8.5M3.5 4v4.5H8M12 7.5V12l3 2'),
  start: <path fill="currentColor" stroke="none" d="M8 5.5v13l10.5-6.5z" />,
  stop: <rect fill="currentColor" stroke="none" x="6.5" y="6.5" width="11" height="11" rx="2" />,
  pause: (
    <>
      <rect fill="currentColor" stroke="none" x="6.5" y="6" width="4" height="12" rx="1" />
      <rect fill="currentColor" stroke="none" x="13.5" y="6" width="4" height="12" rx="1" />
    </>
  ),
  close: line('M7 7l10 10M17 7 7 17'),
  chevron: line('m9 6 6 6-6 6'),
  check: line('m5 12.5 4.5 4.5L19 7'),
  arrow: line('M5 12h14M13 6l6 6-6 6'),
  translate: line(
    'M3 6h9M7.5 3.5V6M10.5 6c-.8 4-3.3 7-7 9M5 9c1.2 2.7 3.2 4.6 6 5.8M12.5 20.5l4-10 4 10M14 17h5',
  ),
  listen: line('M4 10v4M8 7v10M12 4v16M16 8v8M20 10.5v3'),
  subtitles: line('M4 19 10 5l6 14M6.2 14h7.6M16 19l3-7 3 7M17 17h4'),
  controls: line('M7 8h10a4 4 0 0 1 0 8H7a4 4 0 0 1 0-8zM8 12h.01'),
  engines: line('M7 7h10v10H7zM10 3v4M14 3v4M10 17v4M14 17v4M3 10h4M3 14h4M17 10h4M17 14h4'),
} satisfies Record<string, ReactNode>;

export type IconName = keyof typeof paths;

/** `thin` draws the sidebar's lighter line. */
export function Icon({
  name,
  className = '',
  thin = false,
}: {
  name: IconName;
  className?: string;
  thin?: boolean;
}) {
  return (
    <svg
      viewBox="0 0 24 24"
      aria-hidden="true"
      className={`size-4 flex-none fill-none stroke-current [stroke-linecap:round] [stroke-linejoin:round] ${thin ? 'stroke-[1.8]' : 'stroke-2'} ${className}`}
    >
      {paths[name]}
    </svg>
  );
}
