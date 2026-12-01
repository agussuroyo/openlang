// Springs and one frame loop that sleeps when nothing moves.
export const reducedMotion = matchMedia('(prefers-reduced-motion: reduce)');
const style = getComputedStyle(document.documentElement);

type Tuning = [stiffness: number, damping: number];
interface Spring {
  x: number;
  v: number;
  t: number;
  k: number;
  c: number;
}

export const clamp = (v: number, a: number, b: number) => Math.max(a, Math.min(b, v));
export const num = (name: string) => parseFloat(style.getPropertyValue(name));
export function tuning(name: string): Tuning {
  const [k = 0, c = 0] = style.getPropertyValue(name).trim().split(/\s+/).map(Number);
  return [k, c];
}

export function spring(x: number, t: Tuning): Spring {
  const s = { x, v: 0, t: x, k: 0, c: 0 };
  tune(s, t);
  return s;
}
export function tune(s: Spring, [k, c]: Tuning) {
  s.k = k;
  s.c = reducedMotion.matches ? 2 * Math.sqrt(k) : c;
}

function step(s: Spring, dt: number) {
  s.v += (-s.k * (s.x - s.t) - s.c * s.v) * dt;
  s.x += s.v * dt;
}
function resting(s: Spring) {
  if (Math.abs(s.x - s.t) > 0.004 || Math.abs(s.v) > 0.02) return false;
  s.x = s.t;
  s.v = 0;
  return true;
}

/** A moving part: its springs, how it draws them, and an optional tick that returns true while it needs frames. */
interface Part {
  springs: Spring[];
  render: () => void;
  tick?: (dt: number) => boolean;
}
const parts = new Set<Part>();
let running = false;
let last = 0;

export function register(part: Part) {
  parts.add(part);
  wake();
  return () => {
    parts.delete(part);
  };
}
export function wake() {
  if (running) return;
  running = true;
  last = performance.now();
  requestAnimationFrame(loop);
}
function loop(now: number) {
  const dt = Math.min((now - last) / 1000, 1 / 30);
  last = now;
  let busy = false;
  for (const p of parts) if (p.tick?.(dt)) busy = true;
  for (const p of parts) {
    for (let i = 0; i < 4; i++) for (const s of p.springs) step(s, dt / 4);
    for (const s of p.springs) if (!resting(s)) busy = true;
    p.render();
  }
  running = busy;
  if (busy) requestAnimationFrame(loop);
}
