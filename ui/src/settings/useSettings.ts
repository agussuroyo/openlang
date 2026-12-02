// The settings window's one store: the snapshot from the Rust side and a save queue.
import { createContext, useCallback, useContext, useRef, useState } from 'react';
import { isLive } from '../shared/status';
import { commands } from '../shared/tauri';
import type { Settings, Snapshot } from '../shared/types';
import { useTauriEvents } from '../shared/useTauriEvents';

type Save = (change: Partial<Settings>) => Promise<void>;
/** Settings that are objects; a change to one keeps its other fields. */
type Section = 'subtitle' | 'history';
type SaveIn = <K extends Section>(key: K, part: Partial<Settings[K]>) => Promise<void>;
type SaveOption = (engine: string, key: string, value: string) => Promise<void>;

export function useSettingsStore() {
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  const [loading, setLoading] = useState(true);
  // Kept apart, so a save that works never hides a snapshot that failed.
  const [loadProblem, setLoadProblem] = useState<unknown>(null);
  const [problem, setProblem] = useState<unknown>(null);
  const latest = useRef<Settings | null>(null);
  const queue = useRef(Promise.resolve());
  // Fields this window changed whose saves have not finished yet. Settings that arrive meanwhile (a
  // snapshot, the echo of an older save, a window dragged or resized) are taken whole except these, so a
  // newer choice is never undone and nothing the Rust side changed is written back stale.
  const unsaved = useRef(new Map<keyof Settings, number>());

  const take = useCallback((incoming: Settings) => {
    const current = latest.current;
    const next = { ...incoming };
    if (current) for (const key of unsaved.current.keys()) Object.assign(next, { [key]: current[key] });
    latest.current = next;
    return next;
  }, []);

  // Counts settings events. A snapshot is computed off the main thread and can take a while; if settings
  // arrived after it was asked for, they are newer than its copy, which is then not used.
  const events = useRef(0);
  const apply = useCallback(
    (snap: Snapshot, asked: number) => {
      const newer = events.current === asked ? null : latest.current;
      setSnapshot({ ...snap, settings: newer ?? take(snap.settings) });
    },
    [take],
  );

  const load = useCallback(() => {
    const asked = events.current;
    return commands.snapshot().then(
      (snap) => {
        apply(snap, asked);
        setLoadProblem(null);
        setLoading(false);
      },
      (e: unknown) => {
        setLoadProblem(e);
        setLoading(false);
      },
    );
  }, [apply]);

  // Saves run one after another so a slow one cannot overwrite a newer one.
  const save = useCallback<Save>(
    (change) => {
      const current = latest.current;
      if (!current) return Promise.resolve();
      const next = { ...current, ...change };
      latest.current = next;
      setSnapshot((s) => s && { ...s, settings: next });
      const keys = Object.keys(change) as (keyof Settings)[];
      for (const k of keys) unsaved.current.set(k, (unsaved.current.get(k) ?? 0) + 1);
      // A save answers with a new snapshot: engine readiness and the shortcut may change with it.
      queue.current = queue.current
        .then(() => {
          const asked = events.current;
          return commands.save(next).then((snap) => {
            apply(snap, asked);
          });
        })
        .then(
          () => {
            setProblem(null);
          },
          (e: unknown) => {
            setProblem(e);
          },
        )
        .then(() => {
          for (const k of keys) {
            const left = (unsaved.current.get(k) ?? 1) - 1;
            if (left) unsaved.current.set(k, left);
            else unsaved.current.delete(k);
          }
        });
      return queue.current;
    },
    [apply],
  );

  const saveIn = useCallback<SaveIn>(
    (key, part) => {
      const current = latest.current;
      if (!current) return Promise.resolve();
      const change: Partial<Settings> = {};
      change[key] = { ...current[key], ...part };
      return save(change);
    },
    [save],
  );

  // Merged into the newest options, so two quick edits of one engine both stay.
  const saveOption = useCallback<SaveOption>(
    (engine, key, value) => {
      const current = latest.current;
      if (!current) return Promise.resolve();
      const options = { ...current.options, [engine]: { ...current.options[engine], [key]: value } };
      return save({ options });
    },
    [save],
  );

  const report = useCallback((e: unknown) => {
    setProblem(e);
  }, []);

  useTauriEvents(
    {
      settings: (incoming) => {
        events.current++;
        if (!latest.current) return;
        const next = take(incoming);
        setSnapshot((snap) => snap && { ...snap, settings: next });
      },
      // A model may have been downloaded while this window was in the background.
      status: (status) => {
        if (isLive(status)) void load();
      },
    },
    () => void load(),
  );

  return { snapshot, loading, loadProblem, problem, save, saveIn, saveOption, load, report };
}

interface Ready {
  snapshot: Snapshot;
  settings: Settings;
  save: Save;
  saveIn: SaveIn;
  saveOption: SaveOption;
  load: () => Promise<void>;
  report: (e: unknown) => void;
}

export const StoreContext = createContext<Ready | null>(null);
/** Views only render once the snapshot is there. */
export function useStore(): Ready {
  const store = useContext(StoreContext);
  if (!store) throw new Error('useStore needs a loaded StoreContext');
  return store;
}
