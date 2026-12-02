// Writes one subtitle line so it reads steadily: words a partial may still rewrite are dimmed, so the eye rests
// on the words that stay. A word is settled once two revisions in a row agree on it, when `agree`; a final
// settles them all, and so does `fixed`, the length of the line's start the engine will not change. A
// translation does not settle by agreement: two partial translations may agree on words the next one rewrites.
// Only the two text nodes that changed are written, and an empty line leaves its span :empty.
export function steady(span: HTMLElement, agree: boolean) {
  const settled = document.createTextNode('');
  const unsettled = document.createElement('span');
  unsettled.className = 'unsettled';
  let previous = '';
  let shown = 0; // how much of `previous` is written settled

  function put(node: Node, text: string) {
    if (node.textContent !== text) node.textContent = text;
  }

  return {
    write(text: string, final: boolean, fixed = 0) {
      if (!text) {
        this.clear();
        return;
      }
      const again = !final && text === previous; // the same revision again, not a second one agreeing
      const agreed = again ? shown : agree ? settledLength(previous, text) : 0;
      const at = final ? text.length : Math.max(fixed, agreed);
      if (again && at === shown) return;
      previous = final ? '' : text;
      shown = at;
      if (settled.parentNode !== span) span.replaceChildren(settled, unsettled);
      put(settled, text.slice(0, at));
      put(unsettled, text.slice(at));
    },
    // A new segment: nothing of the old one counts as agreement.
    clear() {
      previous = '';
      shown = 0;
      span.replaceChildren();
    },
  };
}
export type Steady = ReturnType<typeof steady>;

const space = /\s/;

// The units a line settles by, each with where it ends: words compared by their letters and digits in lowercase,
// so a new comma or capital is the same word; characters as written in text without spaces (Chinese, Japanese).
function units(text: string): { end: number; key: string }[] {
  let end = 0;
  if (!space.test(text)) return Array.from(text, (char) => ({ end: (end += char.length), key: char }));
  return [...text.matchAll(/\S+/g)].map((word) => ({
    end: word.index + word[0].length,
    key: word[0].replace(/[^\p{Alphabetic}\p{N}]/gu, '').toLowerCase(),
  }));
}

// How much of `next` the previous revision already said, in whole units.
function settledLength(previous: string, next: string): number {
  const before = units(previous);
  const after = units(next);
  let n = 0;
  while (n < after.length && before[n]?.key === after[n]?.key) n++;
  return after[n - 1]?.end ?? 0;
}
