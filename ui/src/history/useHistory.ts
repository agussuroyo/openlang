// The history window's state: saved sessions, the chosen one's lines, and lines saved while it is open.
import { useCallback, useEffect, useRef, useState } from 'react';
import { explain } from '../shared/platform';
import { isLive } from '../shared/status';
import { commands } from '../shared/tauri';
import type { HistoryLine, HistorySession, SavedLine } from '../shared/types';
import { useTauriEvents } from '../shared/useTauriEvents';

export type Lines =
  { state: 'loading' } | { state: 'ready'; lines: HistoryLine[] } | { state: 'error'; detail: string };

const same = (a: HistoryLine, b: HistoryLine) => a.at === b.at && a.text === b.text;
const detail = (e: unknown) => explain(e).detail;

/** Lanes finish at different speeds, so a line goes after every line spoken at or before it. */
function inOrder(lines: HistoryLine[], line: HistoryLine): HistoryLine[] {
  const after = lines.findIndex((l) => l.at > line.at);
  if (after === -1) return [...lines, line];
  return [...lines.slice(0, after), line, ...lines.slice(after)];
}

/** `fail` shows a failure that has no place of its own on the page. */
export function useHistory(fail: (e: unknown) => void) {
  const [sessions, setSessions] = useState<HistorySession[] | null>(null);
  const [listProblem, setListProblem] = useState<string | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [lines, setLines] = useState<Lines>({ state: 'loading' });
  const [saving, setSaving] = useState(true);
  const [live, setLive] = useState<string | null>(null);
  const chosen = useRef<string | null>(null);
  // Lines saved while the chosen session is being read; added once the read is done.
  const arrived = useRef<HistoryLine[]>([]);
  // Set at once by `open`, so a line that comes before the next render is not lost.
  const loading = useRef(false);
  const lists = useRef(0); // reads of the list asked, so an older answer never replaces a newer one

  const open = useCallback((id: string | null) => {
    chosen.current = id;
    arrived.current = [];
    setSelected(id);
    loading.current = id !== null;
    if (!id) return;
    setLines({ state: 'loading' });
    commands.historyRead(id).then(
      (read) => {
        if (chosen.current !== id) return;
        loading.current = false;
        const extra = arrived.current.filter((l) => !read.some((r) => same(r, l)));
        arrived.current = [];
        setLines({ state: 'ready', lines: extra.reduce(inOrder, read) });
      },
      (e: unknown) => {
        if (chosen.current !== id) return;
        loading.current = false;
        setLines({ state: 'error', detail: detail(e) });
      },
    );
  }, []);

  /** Reads the list again; keeps the chosen session when it is still there, else the newest. */
  const refresh = useCallback(
    (prefer?: string) => {
      const asked = ++lists.current;
      return commands.historySessions().then(
        (all) => {
          if (asked !== lists.current) return;
          setSessions(all);
          setListProblem(null);
          const want = prefer ?? chosen.current;
          const keep = all.find((s) => s.id === want) ?? all[0];
          if (keep?.id !== chosen.current) open(keep?.id ?? null);
        },
        (e: unknown) => {
          if (asked !== lists.current) return;
          setSessions([]);
          setListProblem(detail(e));
        },
      );
    },
    [open],
  );

  // Sessions deleted elsewhere, such as Delete all in Settings, are gone when this window is back in front.
  useEffect(() => {
    const again = () => void refresh();
    window.addEventListener('focus', again);
    return () => {
      window.removeEventListener('focus', again);
    };
  }, [refresh]);

  const onLine = ({ session, line }: SavedLine) => {
    setLive(session);
    const known = sessions?.some((s) => s.id === session) ?? false;
    if (!known) {
      // A new session: follow it when the newest one was being read, as it is the one going on.
      const newest = !chosen.current || sessions?.[0]?.id === chosen.current;
      void refresh(newest ? session : undefined);
      return;
    }
    setSessions(
      (all) =>
        all?.map((s) =>
          s.id === session
            ? { ...s, lines: s.lines + 1, length_ms: Math.max(s.length_ms, line.at - s.started_at) }
            : s,
        ) ?? null,
    );
    if (session !== chosen.current) return;
    if (loading.current) arrived.current.push(line);
    else setLines((l) => (l.state === 'ready' ? { ...l, lines: inOrder(l.lines, line) } : l));
  };

  useTauriEvents(
    {
      history_line: onLine,
      settings: (s) => {
        setSaving(s.history.save);
      },
      status: (s) => {
        if (!isLive(s)) setLive(null);
      },
    },
    () => {
      void refresh();
      commands.current().then(([s]) => {
        setSaving(s.history.save);
      }, fail);
    },
  );

  const remove = (id: string) =>
    commands.historyDelete(id).then(() => {
      if (live === id) setLive(null);
      return refresh();
    });

  return { sessions, listProblem, selected, lines, saving, live, open, remove };
}
