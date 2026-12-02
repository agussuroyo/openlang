// Drag a floating window from anywhere on it. A press that does not travel stays a click.
import { useEffect } from 'react';
import { commands } from './tauri';
import type { Floating } from './types';

const SLOP = 4;

/** Shared by windows that may have no place to show a problem, so failures go to the console. */
export function useDrag(name: Floating) {
  useEffect(() => {
    let from: { x: number; y: number; id: number } | null = null;
    let dragging = false;
    let swallow = false;
    let queued: [number, number] | null = null;

    const flush = () => {
      if (!queued) return;
      const [dx, dy] = queued;
      queued = null;
      commands.dragMove(dx, dy).catch(console.error);
    };
    const down = (e: PointerEvent) => {
      if (e.button === 0) from = { x: e.screenX, y: e.screenY, id: e.pointerId };
      swallow = false;
    };
    const move = (e: PointerEvent) => {
      if (!from || e.pointerId !== from.id) return;
      const dx = e.screenX - from.x;
      const dy = e.screenY - from.y;
      if (!dragging) {
        if (Math.hypot(dx, dy) < SLOP) return;
        dragging = swallow = true;
        document.documentElement.setPointerCapture(from.id);
        document.body.classList.add('dragging');
        commands.dragStart(name).catch(console.error);
      }
      if (!queued) requestAnimationFrame(flush);
      queued = [dx, dy];
    };
    const end = () => {
      from = null;
      if (!dragging) return;
      dragging = false;
      document.body.classList.remove('dragging');
      flush();
      commands.dragEnd().catch(console.error);
    };
    const click = (e: MouseEvent) => {
      if (!swallow) return;
      swallow = false;
      e.stopPropagation();
      e.preventDefault();
    };
    addEventListener('pointerdown', down);
    addEventListener('pointermove', move);
    addEventListener('pointerup', end);
    addEventListener('pointercancel', end);
    addEventListener('click', click, true);
    return () => {
      removeEventListener('pointerdown', down);
      removeEventListener('pointermove', move);
      removeEventListener('pointerup', end);
      removeEventListener('pointercancel', end);
      removeEventListener('click', click, true);
    };
  }, [name]);
}
