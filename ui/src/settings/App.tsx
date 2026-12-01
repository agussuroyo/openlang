// The settings window: a labelled sidebar, the chosen view beside it.
import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import { useBlendedChrome } from '../shared/chrome';
import { explain } from '../shared/platform';
import { commands } from '../shared/tauri';
import { Heading } from './components/Layout';
import { StoreContext, useSettingsStore } from './useSettings';
import { Controls } from './views/Controls';
import { Engines } from './views/Engines';
import { History } from './views/History';
import { Listen } from './views/Listen';
import { Subtitles } from './views/Subtitles';
import { Translate } from './views/Translate';

const icon = (d: string) => (
  <svg
    viewBox="0 0 24 24"
    aria-hidden="true"
    className="size-4 flex-none fill-none stroke-current stroke-[1.8] [stroke-linecap:round] [stroke-linejoin:round]"
  >
    <path d={d} />
  </svg>
);

interface View {
  id: string;
  title: string;
  text: string;
  icon: ReactNode;
  Body: () => ReactNode;
  /** A sample subtitle shows where the real one will be while this view is open. */
  preview?: boolean;
}
// Every area of the settings, in sidebar order. Sidebar, headings and routing all come from here.
const VIEWS: View[] = [
  {
    id: 'translate',
    title: 'Translate',
    text: 'What you hear and what you read.',
    Body: Translate,
    icon: icon(
      'M3 6h9M7.5 3.5V6M10.5 6c-.8 4-3.3 7-7 9M5 9c1.2 2.7 3.2 4.6 6 5.8M12.5 20.5l4-10 4 10M14 17h5',
    ),
  },
  {
    id: 'listen',
    title: 'Listen',
    text: 'What OpenLang listens to. Audio is never saved.',
    Body: Listen,
    icon: icon('M4 10v4M8 7v10M12 4v16M16 8v8M20 10.5v3'),
  },
  {
    id: 'subtitles',
    title: 'Subtitles',
    text: 'How subtitles look and where they sit.',
    Body: Subtitles,
    preview: true,
    icon: icon('M4 19 10 5l6 14M6.2 14h7.6M16 19l3-7 3 7M17 17h4'),
  },
  {
    id: 'controls',
    title: 'Controls',
    text: 'The floating controls and the shortcut.',
    Body: Controls,
    icon: icon('M7 8h10a4 4 0 0 1 0 8H7a4 4 0 0 1 0-8zM8 12h.01'),
  },
  {
    id: 'history',
    title: 'History',
    text: 'What was said, kept on this computer.',
    Body: History,
    icon: icon('M3.5 12a8.5 8.5 0 1 0 2.5-6L3.5 8.5M3.5 4v4.5H8M12 7.5V12l3 2'),
  },
  {
    id: 'engines',
    title: 'Engines',
    text: 'The engines that hear and translate.',
    Body: Engines,
    icon: icon('M7 7h10v10H7zM10 3v4M14 3v4M10 17v4M14 17v4M3 10h4M3 14h4M17 10h4M17 14h4'),
  },
];

const fromHash = () =>
  Math.max(
    0,
    VIEWS.findIndex((v) => v.id === location.hash.slice(1)),
  );

function useHashView() {
  const [index, setIndex] = useState(fromHash);
  useEffect(() => {
    const changed = () => {
      setIndex(fromHash());
    };
    addEventListener('hashchange', changed);
    return () => {
      removeEventListener('hashchange', changed);
    };
  }, []);
  return index;
}

export function App() {
  const store = useSettingsStore();
  const index = useHashView();
  const view = VIEWS[index] ?? VIEWS[0];
  const main = useRef<HTMLElement>(null);
  const links = useRef<(HTMLAnchorElement | null)[]>([]);

  useBlendedChrome();

  const preview = !!view?.preview;
  useEffect(() => {
    void commands.preview(preview);
    main.current?.scrollTo({ top: 0 });
  }, [index, preview]);

  // Up and down move through the sidebar like a list.
  const navKey = (e: KeyboardEvent) => {
    const move = ({ ArrowDown: 1, ArrowUp: -1 } as Record<string, number>)[e.key];
    if (!move) return;
    e.preventDefault();
    const next = links.current[(index + move + VIEWS.length) % VIEWS.length];
    next?.focus();
    next?.click();
  };

  const { snapshot, loading, problem, save, load, report } = store;
  const shown = problem ? explain(problem) : null;

  return (
    <div className="grid h-full grid-cols-[clamp(172px,26vw,208px)_1fr] bg-card">
      <aside
        data-tauri-drag-region
        className="side flex flex-col gap-3 overflow-y-auto bg-fill-1 px-2.5 py-5"
      >
        <p className="pointer-events-none px-2.5 text-[15px] font-semibold tracking-[-0.01em]">OpenLang</p>
        <nav aria-label="Settings" className="flex flex-col gap-0.5" onKeyDown={navKey}>
          {VIEWS.map((v, i) => (
            <a
              key={v.id}
              ref={(el) => {
                links.current[i] = el;
              }}
              href={`#${v.id}`}
              aria-current={i === index ? 'page' : undefined}
              className="flex h-8 items-center gap-2.5 rounded-control px-2.5 text-sm text-text-2 no-underline transition-colors duration-150 ease-out aria-[current=page]:bg-fill-3 aria-[current=page]:font-medium aria-[current=page]:text-text [@media(hover:hover)]:hover:bg-fill-2"
            >
              {v.icon}
              {v.title}
            </a>
          ))}
        </nav>
      </aside>
      <div className="flex min-h-0 min-w-0 flex-col">
        <div data-tauri-drag-region className="strip hidden h-9.5 flex-none" />
        <main ref={main} className="pane min-h-0 flex-1 overflow-y-auto px-8 pt-7 pb-10 max-[700px]:px-5">
          <div className="mx-auto flex max-w-150 flex-col gap-7">
            {shown && (
              <p role="alert" className="text-sm leading-normal text-warn">
                {shown.title}. {shown.detail}
              </p>
            )}
            {loading && (
              <p className="text-sm leading-normal text-muted">Loading installed languages and engines.</p>
            )}
            {snapshot && view && (
              <StoreContext value={{ snapshot, settings: snapshot.settings, save, load, report }}>
                <section key={view.id} aria-label={view.title} className="view flex flex-col gap-7">
                  <Heading title={view.title} text={view.text} />
                  <view.Body />
                </section>
              </StoreContext>
            )}
          </div>
        </main>
      </div>
    </div>
  );
}
