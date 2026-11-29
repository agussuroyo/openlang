// Keeps the newest whole lines of a line's text in view. The text slides up when a line is added and jumps
// back without sliding when it gets shorter, so a new sentence never comes down from above.
export function newestLines(span: HTMLElement) {
  const slot = span.parentElement;
  if (!slot) throw new Error('a subtitle line needs its slot');
  let shift = 0;
  const fit = () => {
    const line = parseFloat(getComputedStyle(span).lineHeight);
    const lines = Math.floor(slot.getBoundingClientRect().height / line + 0.05);
    slot.classList.toggle('cramped', lines < 1);
    const next = Math.max(0, span.offsetHeight - Math.max(1, lines) * line);
    if (next === shift) return;
    span.style.transition = next > shift ? '' : 'none';
    span.style.transform = next ? `translateY(${-next}px)` : '';
    shift = next;
  };
  const watch = new ResizeObserver(fit);
  watch.observe(span);
  watch.observe(slot);
  return () => {
    watch.disconnect();
  };
}
