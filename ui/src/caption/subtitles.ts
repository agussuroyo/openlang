import type { SubtitleShow } from '../shared/types';

// Movie style subtitles: only the newest segment, its original above its translation.
// Plain objects, not React state: partials arrive many times a second and only two text nodes change.
const QUIET_AFTER = 6000; // ms with nothing new
const KEEP = 40; // segments remembered, so a late result of an older one is known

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
  let shown: SubtitleShow = 'both';
  let timer: ReturnType<typeof setTimeout> | undefined;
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
    follow(mode: SubtitleShow) {
      shown = mode;
    },
    heard(id: string, text: string) {
      originals.set(id, text);
      if (originals.size > KEEP) originals.delete(originals.keys().next().value as string);
      // Shown at once when the original is visible; the translation line stays empty until this
      // sentence's own translation. With translations only, the translation moves the caption on.
      if (shown !== 'translation' && !older(id)) show(id);
    },
    said(id: string, text: string) {
      if (shown === 'original' || older(id)) return;
      show(id);
      translation.textContent = text;
    },
    clear() {
      clearTimeout(timer);
      current = null;
      originals.clear();
      order.clear();
      original.textContent = translation.textContent = '';
      onQuiet(true);
    },
    dispose() {
      clearTimeout(timer);
    },
  };
}
export type Subtitles = ReturnType<typeof subtitles>;
