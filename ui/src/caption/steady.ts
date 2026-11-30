// Writes one subtitle line so it reads steadily: words a partial may still rewrite are dimmed, so the eye rests
// on the words that stay. A word is settled once two revisions in a row agree on it; a final settles them all.
// Only the two text nodes that changed are written, and an empty line leaves its span :empty.
export function steady(span: HTMLElement) {
  const settled = document.createTextNode('');
  const unsettled = document.createElement('span');
  unsettled.className = 'unsettled';
  let previous = '';

  function put(node: Node, text: string) {
    if (node.textContent !== text) node.textContent = text;
  }

  return {
    write(text: string, final: boolean) {
      if (!text) {
        this.clear();
        return;
      }
      if (!final && text === previous) return; // the same revision again, not a second one agreeing
      const at = final ? text.length : settledLength(previous, text);
      previous = final ? '' : text;
      if (settled.parentNode !== span) span.replaceChildren(settled, unsettled);
      put(settled, text.slice(0, at));
      put(unsettled, text.slice(at));
    },
    // A new segment: nothing of the old one counts as agreement.
    clear() {
      previous = '';
      span.replaceChildren();
    },
  };
}
export type Steady = ReturnType<typeof steady>;

const space = /\s/;

// How much of `next` the previous revision already said. Text with spaces settles whole words only;
// text without (Chinese, Japanese) settles character by character.
function settledLength(previous: string, next: string): number {
  const max = Math.min(previous.length, next.length);
  let n = 0;
  while (n < max && previous[n] === next[n]) n++;
  if (!space.test(next)) return n;
  const ends = (text: string) => n === text.length || space.test(text.charAt(n));
  if (ends(previous) && ends(next)) return n;
  let cut = n;
  while (cut > 0 && !space.test(next.charAt(cut - 1))) cut--;
  return cut;
}
