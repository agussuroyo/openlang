// The history window: saved sessions in a sidebar, the chosen one's lines beside it.
import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import { Button } from '../shared/Button';
import { useBlendedChrome } from '../shared/chrome';
import { Confirm } from '../shared/Confirm';
import { explain } from '../shared/platform';
import { commands } from '../shared/tauri';
import type { HistorySession } from '../shared/types';
import { Lines } from './Lines';
import { duration, sessionDate, sessionText } from './text';
import { useHistory, type Lines as LinesState } from './useHistory';

export function History() {
  useBlendedChrome();
  const h = useHistory();
  const [notice, setNotice] = useState<{ text: string; warn?: boolean } | null>(null);
  const list = useRef<HTMLElement>(null);
  const main = useRef<HTMLDivElement>(null);
  // A deleted session's buttons are gone: focus goes to the session chosen next, or the empty page's heading.
  const deleted = useRef<string | null>(null);

  useEffect(() => {
    const gone = deleted.current;
    if (!gone || h.sessions?.some((s) => s.id === gone) !== false) return;
    deleted.current = null;
    const next = list.current?.querySelector<HTMLButtonElement>('[aria-current=page]');
    (next ?? main.current?.querySelector<HTMLElement>('h2'))?.focus();
  }, [h.selected, h.sessions]);

  const session = h.sessions?.find((s) => s.id === h.selected) ?? null;
  const say = (text: string, warn = false) => {
    setNotice({ text, warn });
  };
  const fail = (e: unknown) => {
    say(explain(e).detail, true);
  };
  const copy = (text: string) => {
    navigator.clipboard.writeText(text).then(() => {
      say('Copied.');
    }, fail);
  };

  // Up and down move through the sessions like a list.
  const listKey = (e: KeyboardEvent) => {
    const move = ({ ArrowDown: 1, ArrowUp: -1 } as Record<string, number>)[e.key];
    const all = h.sessions ?? [];
    if (!move || all.length === 0) return;
    e.preventDefault();
    const at = all.findIndex((s) => s.id === h.selected);
    const next = (at + move + all.length) % all.length;
    e.currentTarget.querySelectorAll('button')[next]?.focus();
    h.open(all[next]?.id ?? null);
  };

  return (
    <div className="grid h-full grid-cols-[clamp(188px,28vw,240px)_1fr] bg-card">
      <aside data-tauri-drag-region className="side flex min-h-0 flex-col gap-3 bg-fill-1 px-2.5 py-5">
        <h1 className="pointer-events-none px-2.5 text-[15px] font-semibold tracking-[-0.01em]">History</h1>
        {!h.saving && (
          <p className="px-2.5 text-[13px] leading-snug text-muted">
            Save history is off. New sessions are not kept.
          </p>
        )}
        <nav
          ref={list}
          aria-label="Saved sessions"
          className="flex min-h-0 flex-col gap-0.5 overflow-y-auto"
          onKeyDown={listKey}
        >
          {h.sessions?.map((s) => (
            <SessionItem
              key={s.id}
              session={s}
              current={s.id === h.selected}
              live={s.id === h.live}
              onClick={() => {
                setNotice(null);
                h.open(s.id);
              }}
            />
          ))}
        </nav>
      </aside>
      <div ref={main} className="flex min-h-0 min-w-0 flex-col">
        <div data-tauri-drag-region className="strip hidden h-9.5 flex-none" />
        <Main
          sessions={h.sessions}
          listProblem={h.listProblem}
          saving={h.saving}
          lines={h.lines}
          session={session}
          notice={notice}
          copy={copy}
          exportText={(s, text) =>
            commands.historyExport(s.id, text).then((path) => {
              say(`Saved to ${path}`);
            }, fail)
          }
          remove={(id) => {
            deleted.current = id;
            return h.remove(id).catch((e: unknown) => {
              deleted.current = null;
              fail(e);
            });
          }}
        />
      </div>
    </div>
  );
}

function SessionItem(props: {
  session: HistorySession;
  current: boolean;
  live: boolean;
  onClick: () => void;
}) {
  const s = props.session;
  const about = s.problem ? 'Cannot be read' : `${duration(s.length_ms)}, ${String(s.lines)} lines`;
  return (
    <button
      type="button"
      aria-current={props.current ? 'page' : undefined}
      onClick={props.onClick}
      className="flex flex-col gap-0.5 rounded-control px-2.5 py-2 text-left transition-colors duration-150 ease-out aria-[current=page]:bg-fill-3 [@media(hover:hover)]:hover:bg-fill-2"
    >
      <span className="flex items-baseline justify-between gap-2 text-sm font-medium">
        {sessionDate(s)}
        {props.live && <span className="text-xs font-semibold text-live">Live</span>}
      </span>
      <span className={`text-xs ${s.problem ? 'text-warn' : 'text-muted'}`}>{about}</span>
    </button>
  );
}

function Main(props: {
  sessions: HistorySession[] | null;
  listProblem: string | null;
  saving: boolean;
  session: HistorySession | null;
  lines: LinesState;
  notice: { text: string; warn?: boolean } | null;
  copy: (text: string) => void;
  exportText: (s: HistorySession, text: string) => Promise<void>;
  remove: (id: string) => Promise<unknown>;
}) {
  if (props.listProblem)
    return <Message title="Saved sessions cannot be listed" text={props.listProblem} warn />;
  if (!props.sessions) return <Message title="Loading saved sessions" />;
  if (!props.session) return <Empty saving={props.saving} />;

  const s = props.session;
  const ready = props.lines.state === 'ready' ? props.lines.lines : null;
  const all = ready ? sessionText(s, ready) : '';
  return (
    <>
      <header className="flex flex-none flex-wrap items-end justify-between gap-x-4 gap-y-3 px-8 pt-7 pb-4 max-[700px]:px-5">
        <div className="min-w-0">
          <h2 className="text-[22px] leading-tight font-semibold tracking-[-0.02em]">{sessionDate(s)}</h2>
          <p className="mt-1 text-sm text-muted">
            {duration(s.length_ms)}, {s.lines} lines. Kept on this computer only.
          </p>
        </div>
        <div className="flex flex-wrap gap-1.5">
          <Button
            disabled={!ready}
            onClick={() => {
              props.copy(all);
            }}
          >
            Copy all
          </Button>
          <Button disabled={!ready} onClick={() => void props.exportText(s, all)}>
            Export .txt
          </Button>
          <Confirm
            key={s.id}
            label="Delete"
            confirm="Delete this session"
            onConfirm={() => props.remove(s.id)}
          />
        </div>
      </header>
      <p
        role="status"
        className={`min-h-5 flex-none truncate px-8 pb-1 text-[13px] max-[700px]:px-5 ${props.notice?.warn ? 'text-warn' : 'text-muted'}`}
      >
        {props.notice?.text}
      </p>
      <SessionLines key={s.id} lines={props.lines} problem={s.problem} copy={props.copy} />
    </>
  );
}

function SessionLines(props: { lines: LinesState; problem: string | null; copy: (text: string) => void }) {
  if (props.lines.state === 'loading') return <Message title="Loading lines" />;
  if (props.lines.state === 'error')
    return (
      <Message
        title="This session cannot be read"
        text={`${props.lines.detail}. Other sessions are not affected; this one can still be deleted.`}
        warn
      />
    );
  return <Lines lines={props.lines.lines} copy={props.copy} />;
}

function Empty({ saving }: { saving: boolean }) {
  if (!saving)
    return (
      <Message
        title="Save history is off"
        text="Turn it on in Settings, under History, to keep what is said and its translation."
      >
        <Button onClick={() => void commands.showSettings()}>Open Settings</Button>
      </Message>
    );
  return (
    <Message
      title="No saved sessions yet"
      text="Start OpenLang and each finished sentence is kept here with its translation, on this computer only."
    />
  );
}

function Message(props: { title: string; text?: string; warn?: boolean; children?: ReactNode }) {
  return (
    <div
      role={props.warn ? 'alert' : 'status'}
      className="flex flex-col items-start gap-2 px-8 pt-7 max-[700px]:px-5"
    >
      <h2 tabIndex={-1} className={`text-[17px] font-semibold ${props.warn ? 'text-warn' : ''}`}>
        {props.title}
      </h2>
      {props.text && <p className="max-w-120 text-sm leading-normal text-muted">{props.text}</p>}
      {props.children}
    </div>
  );
}
