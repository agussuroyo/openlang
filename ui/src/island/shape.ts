// Morph island. Width is stiffer than height, so a change lands sideways first, then drops.
import { clamp, num, register, spring, tune, tuning, wake } from '../shared/motion';
import type { Status } from '../shared/types';

/** One shape per status, and the panel opened from listening. A new status needs a size and content. */
export type View = Status['state'] | 'panel';

const SIZE: Record<View, [number, number]> = {
  idle: [120, 36],
  starting: [196, 28],
  stopping: [110, 28],
  listening: [128, 28],
  panel: [310, 44],
  preparing: [250, 44],
  paused: [250, 44],
  error: [344, 44],
};
const INSET = 8; // room between the content and the island edge, 4 on each side
const EDGE = 24; // room around a wide view's content, 12 on each side

/** The width a wide view lays its content across, so its smallest shape stays the one source. */
export const innerWidth = (view: View) => SIZE[view][0] - EDGE;

export function shape(island: HTMLElement, onSize: (size: [number, number]) => void) {
  const w = tuning('--island-w');
  const h = tuning('--island-h');
  const radius = num('--island-radius');
  const W = spring(SIZE.idle[0], w);
  const H = spring(SIZE.idle[1], h);
  const press = spring(1, tuning('--press'));
  let view: View | null = null;

  // SIZE is the smallest shape. Longer text, such as "AUTO to ID", makes it wider.
  function measure(name: View): [number, number] {
    const [sw, sh] = SIZE[name];
    const content = island.querySelector<HTMLElement>(`[data-s="${name}"]`);
    return [Math.max(sw, Math.ceil(content?.offsetWidth ?? 0) + INSET), sh];
  }

  function go(next: View) {
    if (next === view) {
      refit();
      return;
    }
    const [tw, th] = measure(next);
    const grow = tw * th > W.t * H.t;
    tune(H, [h[0] * (grow ? 1 : 1.3), h[1]]);
    W.t = tw;
    H.t = th;
    if (view) press.v -= grow ? 1.6 : 1;
    view = next;
    onSize([tw, th]);
    wake();
  }

  function refit() {
    if (!view) return;
    const [tw, th] = measure(view);
    if (tw === W.t) return;
    W.t = tw;
    onSize([tw, th]);
    wake();
  }

  const down = () => {
    press.t = 0.96;
    wake();
  };
  const up = () => {
    press.t = 1;
    wake();
  };
  island.addEventListener('pointerdown', down);
  addEventListener('pointerup', up);

  // Text that changes inside one view, such as the clock reaching 100:00, widens the island too.
  const resized = new ResizeObserver(refit);
  for (const content of island.querySelectorAll('[data-s]')) resized.observe(content);

  const unregister = register({
    springs: [W, H, press],
    render() {
      const height = Math.max(H.x, 20);
      const give = clamp(-H.v / 7000, -0.05, 0.05);
      island.style.width = `${W.x * (1 + give)}px`;
      island.style.height = `${height}px`;
      island.style.borderRadius = `${Math.min(height / 2, radius)}px`;
      island.style.transform = `scale(${press.x})`;
    },
  });

  return {
    go,
    dispose() {
      unregister();
      resized.disconnect();
      island.removeEventListener('pointerdown', down);
      removeEventListener('pointerup', up);
    },
  };
}
export type Shape = ReturnType<typeof shape>;
