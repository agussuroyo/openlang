import { useEffect, useRef, type RefObject } from 'react';

/** React's onChange fires on every key or step; the native change event fires once the value is settled
    (Enter, leaving the field, letting go of a thumb). */
export function useNativeChange(ref: RefObject<HTMLInputElement | null>, handler: (value: string) => void) {
  const latest = useRef(handler);
  useEffect(() => {
    latest.current = handler;
  });
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const changed = () => {
      latest.current(el.value);
    };
    el.addEventListener('change', changed);
    return () => {
      el.removeEventListener('change', changed);
    };
  }, [ref]);
}
