// Movie style subtitles: only the newest segment, its original above its translation.
// Plain objects, not React state: partials arrive many times a second and only two text nodes change.
const QUIET_AFTER = 6000; // ms with nothing new
const KEEP = 40; // originals kept while their translation is on the way
const WAIT_TRANSLATION = 1500; // ms a newer original waits for its translation before it is shown alone

interface Lines {
  original: HTMLElement;
  translation: HTMLElement;
}

export function subtitles({ original, translation }: Lines, onQuiet: (quiet: boolean) => void) {
  const originals = new Map<string, string>(); // segment id -> original text
  // Segment ids are random, so their order is the order they were first seen. Two sources (system audio
  // and microphone) interleave, and a late result of an older segment must not pull the caption back.
  const order = new Map<string, number>(); // segment id -> sequence number
  let current: string | null = null;
  let lead: 'original' | 'translation' = 'translation';
  let timer: ReturnType<typeof setTimeout> | undefined;
  let waiting: ReturnType<typeof setTimeout> | undefined;
  let latest: string | null = null;
  let seq = 0;

  function rank(id: string): number {
    let n = order.get(id);
    if (n === undefined) {
      n = ++seq;
      order.set(id, n);
      if (order.size > KEEP) order.delete(order.keys().next().value as string);
    }
    return n;
  }
  const older = (id: string) => rank(id) < (current === null ? 0 : (order.get(current) ?? 0));

  function wake() {
    clearTimeout(timer);
    onQuiet(false);
    timer = setTimeout(() => {
      onQuiet(true);
    }, QUIET_AFTER);
  }

  function show(id: string) {
    if (id !== current) {
      current = id;
      translation.textContent = '';
    }
    original.textContent = originals.get(id) ?? '';
    wake();
  }

  return {
    /** Translation leads unless only the original is shown, so both lines stay on the same sentence. */
    follow(mode: string) {
      lead = mode === 'original' ? 'original' : 'translation';
    },
    heard(id: string, text: string) {
      originals.set(id, text);
      if (originals.size > KEEP) originals.delete(originals.keys().next().value as string);
      if (older(id)) return;
      if (lead === 'original' || id === current) {
        show(id);
        return;
      }
      // A slow or failed translation must not leave the caption on the previous sentence.
      latest = id;
      waiting ??= setTimeout(() => {
        waiting = undefined;
        if (latest !== null && latest !== current && !older(latest)) show(latest);
      }, WAIT_TRANSLATION);
    },
    said(id: string, text: string) {
      if (lead === 'original' || older(id)) return;
      if (latest === null || rank(id) >= (order.get(latest) ?? 0)) {
        clearTimeout(waiting);
        waiting = undefined;
      }
      show(id);
      translation.textContent = text;
    },
    clear() {
      clearTimeout(timer);
      clearTimeout(waiting);
      waiting = undefined;
      latest = current = null;
      originals.clear();
      order.clear();
      original.textContent = translation.textContent = '';
      onQuiet(true);
    },
    dispose() {
      clearTimeout(timer);
      clearTimeout(waiting);
    },
  };
}
export type Subtitles = ReturnType<typeof subtitles>;
