// One turn on screen: its two line slots and who said it. A turn that becomes the one before slides up into
// place while it dims; nothing moves under prefers-reduced-motion.
import { newestLines } from './newestLines';
import { steady } from './steady';
import type { Role } from './subtitles';

const RISE = 150; // ms
const reduced = matchMedia('(prefers-reduced-motion: reduce)');

function line(root: HTMLElement, selector: string): HTMLElement {
  const span = root.querySelector<HTMLElement>(selector);
  if (!span) throw new Error(`a turn needs ${selector}`);
  return span;
}

// Runs after the other turn has moved too, so `from` and the new place are both whole layouts.
function rise(root: HTMLElement, from: number) {
  const by = from - root.getBoundingClientRect().top;
  if (reduced.matches || by <= 0) return;
  const style = getComputedStyle(root);
  const easing = style.getPropertyValue('--ease-out') || 'ease-out';
  root.animate(
    [
      { transform: `translateY(${by}px)`, opacity: 1 },
      { transform: 'none', opacity: style.opacity },
    ],
    { duration: RISE, easing },
  );
}

export function turn(root: HTMLElement, onLayout: () => void) {
  const original = line(root, '.original > span');
  const translation = line(root, '.translation > span');
  const stops = [newestLines(original), newestLines(translation)];
  let role: Role | null = null;

  return {
    original: steady(original),
    translation: steady(translation),
    // Set on both lines; caption.css shows it before the first line on screen.
    label(text: string | null) {
      if ((original.dataset.label ?? null) === text) return;
      for (const span of [original, translation]) {
        if (text) span.dataset.label = text;
        else delete span.dataset.label;
      }
    },
    place(next: Role) {
      if (next === role) return;
      const from = root.getBoundingClientRect().top;
      const rises = role === 'current' && next === 'previous';
      role = next;
      root.dataset.role = next;
      root.hidden = next === 'hidden';
      if (next === 'previous') root.parentElement?.prepend(root);
      if (next === 'current') root.parentElement?.append(root);
      onLayout();
      if (rises)
        queueMicrotask(() => {
          rise(root, from);
        });
    },
    stop() {
      stops.forEach((stop) => {
        stop();
      });
    },
  };
}
