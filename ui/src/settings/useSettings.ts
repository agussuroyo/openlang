// The settings window's one store: the snapshot from the Rust side and a save queue.
import { createContext, useCallback, useContext, useRef, useState } from 'react';
import { isLive } from '../shared/status';
import { commands } from '../shared/tauri';
import type { Settings, Snapshot } from '../shared/types';
import { useTauriEvents } from '../shared/useTauriEvents';

type Save = (change: Partial<Settings>) => Promise<void>;
/** Settings that are objects; a change to one keeps its other fields. */
type Section = 'subtitle' | 'history' | 'options';
type SaveIn = <K extends Section>(key: K, part: Partial<Settings[K]>) => Promise<void>;

// The snapshot reads these beyond the settings: engine readiness and languages, and whether the shortcut works.
const RELOADS = new Set<keyof Settings>([
  'stt',
  'translators',
  'options',
  'allow_network',
  'source_language',
  'target_language',
  'hotkey',
]);

export function useSettingsStore() {
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  const [loading, setLoading] = useState(true);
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

  const load = useCallback(() => {
    const asked = events.current;
    return commands.snapshot().then(
      (snap) => {
        const newer = events.current === asked ? null : latest.current;
        setSnapshot({ ...snap, settings: newer ?? take(snap.settings) });
        setLoading(false);
      },
      (e: unknown) => {
        setProblem(e);
        setLoading(false);
      },
    );
  }, [take]);

  // Saves run one after another so a slow one cannot overwrite a newer one.
  const save = useCallback<Save>(
    (change) => {
      const current = latest.current;
      if (!current) return Promise.resolve();
      const next = { ...current, ...change };
      latest.current = next;
      setSnapshot((s) => s && { ...s, settings: next });
      const keys = Object.keys(change) as (keyof Settings)[];
      const refresh = keys.some((k) => RELOADS.has(k));
      for (const k of keys) unsaved.current.set(k, (unsaved.current.get(k) ?? 0) + 1);
      queue.current = queue.current
        .then(() => commands.save(next))
        .then(
          () => {
            setProblem(null);
          },
          (e: unknown) => {
            setProblem(e);
          },
        )
        .then(async () => {
          for (const k of keys) {
            const left = (unsaved.current.get(k) ?? 1) - 1;
            if (left) unsaved.current.set(k, left);
            else unsaved.current.delete(k);
          }
          if (refresh) await load();
        });
      return queue.current;
    },
    [load],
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

  return { snapshot, loading, problem, save, saveIn, load, report };
}

interface Ready {
  snapshot: Snapshot;
  settings: Settings;
  save: Save;
  saveIn: SaveIn;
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
