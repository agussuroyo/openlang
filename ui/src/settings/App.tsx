// The settings window: a labelled sidebar, the chosen view beside it.
import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import { Icon, type IconName } from '../shared/icons';
import { explain } from '../shared/platform';
import { arrowTo, gutter, navItem, pageTop, SidebarWindow } from '../shared/SidebarWindow';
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
  const page = useRef<HTMLDivElement>(null);
  const links = useRef<(HTMLAnchorElement | null)[]>([]);

  const preview = !!view?.preview;
  useEffect(() => {
    commands.preview(preview).catch(store.report);
    page.current?.scrollTo({ top: 0 });
  }, [index, preview, store.report]);

  const navKey = (e: KeyboardEvent) => {
    const next = arrowTo(e, index, VIEWS.length);
    if (next === null) return;
    links.current[next]?.focus();
    links.current[next]?.click();
  };

  const { snapshot, loading, loadProblem, problem, save, saveIn, saveOption, load, report } = store;

  const sidebar = (
    <nav aria-label="Settings" className="flex flex-col gap-0.5" onKeyDown={navKey}>
      {VIEWS.map((v, i) => (
        <a
          key={v.id}
          ref={(el) => {
            links.current[i] = el;
          }}
          href={`#${v.id}`}
          aria-current={i === index ? 'page' : undefined}
          className={`${navItem} flex h-8 items-center gap-2.5 text-sm text-text-2 no-underline aria-[current=page]:font-medium aria-[current=page]:text-text`}
        >
          <Icon name={v.icon} thin />
          {v.title}
        </a>
      ))}
    </nav>
  );

  return (
    <SidebarWindow columns="grid-cols-[clamp(172px,26vw,208px)_1fr]" title="OpenLang" sidebar={sidebar}>
      <div ref={page} className={`pane min-h-0 flex-1 overflow-y-auto ${pageTop} pb-10 ${gutter}`}>
        <div className="mx-auto flex max-w-150 flex-col gap-7">
          <Problem error={loadProblem} />
          <Problem error={problem} />
          {loading && (
            <p className="text-sm leading-normal text-muted">Loading installed languages and engines.</p>
          )}
          {snapshot && view && (
            <StoreContext
              value={{ snapshot, settings: snapshot.settings, save, saveIn, saveOption, load, report }}
            >
              <section key={view.id} aria-label={view.title} className="view flex flex-col gap-7">
                <Heading title={view.title} text={view.text} />
                <view.Body />
              </section>
            </StoreContext>
          )}
        </div>
      </div>
    </SidebarWindow>
  );
}

function Problem({ error }: { error: unknown }) {
  if (!error) return null;
  const shown = explain(error);
  return (
    <p role="alert" className="text-sm leading-normal text-warn">
      {shown.title}. {shown.detail}
    </p>
  );
}
