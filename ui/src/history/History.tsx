// The history window: saved sessions in a sidebar, the chosen one's lines beside it.
import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import { Button } from '../shared/Button';
import { Confirm } from '../shared/Confirm';
import { explain } from '../shared/platform';
import { arrowTo, gutter, navItem, pageTitle, pageTop, SidebarWindow } from '../shared/SidebarWindow';
import { commands } from '../shared/tauri';
import type { HistorySession } from '../shared/types';
import { Lines } from './Lines';
import { duration, sessionDate, sessionText } from './text';
import { useHistory, type Lines as LinesState } from './useHistory';

type Notice = { text: string; warn?: boolean } | null;

export function History() {
  const [notice, setNotice] = useState<Notice>(null);
  const say = (text: string, warn = false) => {
    setNotice({ text, warn });
  };
  const fail = (e: unknown) => {
    say(explain(e).detail, true);
  };
  const h = useHistory(fail);
  const list = useRef<HTMLElement>(null);
  // A deleted session's buttons are gone: focus goes to the session chosen next, or the empty page's heading.
  const deleted = useRef<string | null>(null);

  useEffect(() => {
    const gone = deleted.current;
    if (!gone || h.sessions?.some((s) => s.id === gone) !== false) return;
    deleted.current = null;
    const next = list.current?.querySelector<HTMLButtonElement>('[aria-current=page]');
    (next ?? document.querySelector<HTMLElement>('main h1'))?.focus();
  }, [h.selected, h.sessions]);

  const session = h.sessions?.find((s) => s.id === h.selected) ?? null;
  const copy = (text: string) => {
    navigator.clipboard.writeText(text).then(() => {
      say('Copied.');
    }, fail);
  };

  const listKey = (e: KeyboardEvent) => {
    const all = h.sessions ?? [];
    const next = arrowTo(
      e,
      all.findIndex((s) => s.id === h.selected),
      all.length,
    );
    if (next === null) return;
    e.currentTarget.querySelectorAll('button')[next]?.focus();
    h.open(all[next]?.id ?? null);
  };

  const sidebar = (
    <>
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
    </>
  );

  return (
    <SidebarWindow columns="grid-cols-[clamp(188px,28vw,240px)_1fr]" title="History" sidebar={sidebar}>
      <Main
        sessions={h.sessions}
        listProblem={h.listProblem}
        saving={h.saving}
        lines={h.lines}
        session={session}
        notice={notice}
        fail={fail}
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
    </SidebarWindow>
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
      className={`${navItem} flex flex-col gap-0.5 py-2 text-left`}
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
  notice: Notice;
  fail: (e: unknown) => void;
  copy: (text: string) => void;
  exportText: (s: HistorySession, text: string) => Promise<void>;
  remove: (id: string) => Promise<unknown>;
}) {
  if (props.listProblem)
    return <Message title="Saved sessions cannot be listed" text={props.listProblem} warn />;
  if (!props.sessions) return <Message title="Loading saved sessions" />;
  if (!props.session) return <Empty saving={props.saving} notice={props.notice} fail={props.fail} />;

  const s = props.session;
  const ready = props.lines.state === 'ready' ? props.lines.lines : null;
  const all = ready ? sessionText(s, ready) : '';
  return (
    <>
      <header
        className={`flex flex-none flex-wrap items-end justify-between gap-x-4 gap-y-3 ${pageTop} pb-4 ${gutter}`}
      >
        <div className="min-w-0">
          <h1 className={pageTitle}>{sessionDate(s)}</h1>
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
      <NoticeLine notice={props.notice} className={`flex-none pb-1 ${gutter}`} />
      <SessionLines key={s.id} lines={props.lines} problem={s.problem} copy={props.copy} />
    </>
  );
}

function SessionLines(props: { lines: LinesState; problem: string | null; copy: (text: string) => void }) {
  if (props.lines.state === 'loading') return <Message title="Loading lines" belowHeader />;
  if (props.lines.state === 'error')
    return (
      <Message
        belowHeader
        title="This session cannot be read"
        text={`${props.lines.detail}. Other sessions are not affected; this one can still be deleted.`}
        warn
      />
    );
  return <Lines lines={props.lines.lines} copy={props.copy} />;
}

function NoticeLine({ notice, className }: { notice: Notice; className: string }) {
  return (
    <p
      role="status"
      className={`min-h-5 truncate text-[13px] ${className} ${notice?.warn ? 'text-warn' : 'text-muted'}`}
    >
      {notice?.text}
    </p>
  );
}

function Empty({ saving, notice, fail }: { saving: boolean; notice: Notice; fail: (e: unknown) => void }) {
  if (!saving)
    return (
      <Message
        title="Save history is off"
        text="Turn it on in Settings, under History, to keep what is said and its translation."
      >
        <Button onClick={() => void commands.showSettings().catch(fail)}>Open Settings</Button>
        <NoticeLine notice={notice} className="max-w-120" />
      </Message>
    );
  return (
    <Message
      title="No saved sessions yet"
      text="Start OpenLang and each finished sentence is kept here with its translation, on this computer only."
    >
      <NoticeLine notice={notice} className="max-w-120" />
    </Message>
  );
}

function Message(props: {
  title: string;
  text?: string;
  warn?: boolean;
  /** Under a session's header, not at the top of the page. */
  belowHeader?: boolean;
  children?: ReactNode;
}) {
  const top = props.belowHeader ? 'pt-7' : pageTop;
  return (
    <div
      role={props.warn ? 'alert' : 'status'}
      className={`flex flex-col items-start gap-2 ${top} ${gutter}`}
    >
      <h1 tabIndex={-1} className={`text-[17px] font-semibold ${props.warn ? 'text-warn' : ''}`}>
        {props.title}
      </h1>
      {props.text && <p className="max-w-120 text-sm leading-normal text-muted">{props.text}</p>}
      {props.children}
    </div>
  );
}
