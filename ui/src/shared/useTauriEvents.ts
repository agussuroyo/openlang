import { useEffect, useRef } from 'react';
import { on } from './tauri';
import type { Events } from './types';

type Handlers = { [K in keyof Events]?: (payload: Events[K]) => void };

/** Listens while the component is mounted, always with the latest handlers. `ready` runs once every
    listener is in place, so state read there cannot miss an event sent in between. */
export function useTauriEvents(handlers: Handlers, ready?: () => void) {
  const latest = useRef(handlers);
  const onReady = useRef(ready);
  useEffect(() => {
    latest.current = handlers;
    onReady.current = ready;
  });
  const names = Object.keys(handlers).sort().join(',');
  useEffect(() => {
    let stopped = false;
    const listening = Promise.all(
      (names.split(',') as (keyof Events)[]).map((name) =>
        on(name, (payload) => {
          (latest.current[name] as ((p: typeof payload) => void) | undefined)?.(payload);
        }),
      ),
    );
    // A hook has no place to show a problem; a window that cannot listen stays as it is.
    listening.then(() => {
      if (!stopped) onReady.current?.();
    }, console.error);
    return () => {
      stopped = true;
      // Already logged above when listening failed.
      listening.then(
        (all) => {
          all.forEach((unlisten) => {
            unlisten();
          });
        },
        () => undefined,
      );
    };
  }, [names]);
}
