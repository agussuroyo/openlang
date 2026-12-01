// The settings window: a labelled sidebar, the chosen view beside it.
import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import { useBlendedChrome } from '../shared/chrome';
import { Icon, type IconName } from '../shared/icons';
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

interface View {
  id: string;
  title: string;
  text: string;
  icon: IconName;
  Body: () => ReactNode;
  /** A sample subtitle shows where the real one will be while this view is open. */
  preview?: boolean;
}
// Every area of the settings, in sidebar order. Sidebar, headings and routing all come from here.
const VIEWS: View[] = [
  {
    id: 'translate',
    icon: 'translate',
    title: 'Translate',
    text: 'What you hear and what you read.',
    Body: Translate,
  },
  {
    id: 'listen',
    icon: 'listen',
    title: 'Listen',
    text: 'What OpenLang listens to. Audio is never saved.',
    Body: Listen,
  },
  {
    id: 'subtitles',
    icon: 'subtitles',
    title: 'Subtitles',
    text: 'How subtitles look and where they sit.',
    Body: Subtitles,
    preview: true,
  },
  {
    id: 'controls',
    icon: 'controls',
    title: 'Controls',
    text: 'The floating controls and the shortcut.',
    Body: Controls,
  },
  {
    id: 'history',
    icon: 'history',
    title: 'History',
    text: 'What was said, kept on this computer.',
    Body: History,
  },
  {
    id: 'engines',
    icon: 'engines',
    title: 'Engines',
    text: 'The engines that hear and translate.',
    Body: Engines,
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
              <Icon name={v.icon} thin />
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
