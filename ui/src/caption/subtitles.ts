import { speakerKey, speakerLabel } from '../shared/speakers';
import type { Segment as Said, Speaker, SubtitleShow } from '../shared/types';
import { layout, live, QUIET_AFTER, type Line, type Screen, type Segment } from './layout';
import type { Steady } from './steady';
import type { Role } from './turn';

// Movie style subtitles in turns: the newest at the bottom, and above it, dimmed, the turn before. layout.ts
// decides what is shown; this only draws it. Plain objects, not React state: partials arrive many times a second.
const KEEP = 40; // segments remembered, so a late result of an older one is known

/** What the caption needs of a transcript's or translation's segment. */
export type Heard = Pick<Said, 'id' | 'origin' | 'speaker' | 'is_final'>;

/** One turn on screen: its original and translation lines and the speaker label before them. */
export interface Turn {
  original: Steady;
  translation: Steady;
  label(text: string | null): void;
  place(role: Role): void;
}

export function subtitles(turns: readonly [Turn, Turn], onQuiet: (quiet: boolean) => void) {
  const segments = new Map<string, Segment>();
  const voices = new Set<string>(); // keys of the speakers heard this session
  const holds = new Map<Turn, string>(); // turn -> id of the segment it shows
  let bottom = turns[0];
  let mode: SubtitleShow = 'both';
  let quiet = true;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let seq = 0;

  const other = (turn: Turn) => (turn === turns[0] ? turns[1] : turns[0]);
  const turnOf = (id: string) => turns.find((turn) => holds.get(turn) === id);

  function remember({ id, origin, speaker }: Heard, now: number): Segment {
    let segment = segments.get(id);
    if (!segment) {
      const talking = [...segments.values()].filter((other) => live(other) && now - other.at < QUIET_AFTER);
      segment = {
        id,
        rank: ++seq,
        origin,
        speaker: null,
        overlaps: talking.map((other) => other.id),
        at: now,
      };
      segments.set(id, segment);
      if (segments.size > KEEP) segments.delete(segments.keys().next().value as string);
    }
    if (speaker) {
      segment.speaker = speaker;
      voices.add(speakerKey(speaker));
    }
    return segment;
  }

  // New words keep a segment fresh, except a late result of one that already ended and went quiet.
  function update(said: Heard, line: 'original' | 'translation', heard: Line) {
    const now = Date.now();
    const segment = remember(said, now);
    const before = segment[line];
    const changed = before?.text !== heard.text || before.final !== heard.final;
    const gone = segment.original?.final === true && now - segment.at >= QUIET_AFTER;
    segment[line] = heard;
    if (changed && !gone) segment.at = now;
    draw();
  }

  function setQuiet(next: boolean) {
    if (next === quiet) return;
    quiet = next;
    onQuiet(next);
  }

  // A turn rewrites its lines from empty only when it gets another segment.
  function fill(turn: Turn, segment: Segment | null, speaker: Speaker | null) {
    if (holds.get(turn) !== segment?.id) {
      turn.original.clear();
      turn.translation.clear();
      if (segment) holds.set(turn, segment.id);
      else holds.delete(turn);
    }
    if (segment?.original) turn.original.write(segment.original.text, segment.original.final);
    const translation = segment?.translation;
    if (translation) turn.translation.write(translation.text, translation.final, translation.settled);
    turn.label(speaker && speakerLabel(speaker));
  }

  // The turn that showed a segment keeps it, so the bottom one moving up slides into place.
  function show(current: Segment, { previous, labels }: Screen) {
    const top = previous ? turnOf(previous.id) : undefined;
    bottom = turnOf(current.id) ?? (top ? other(top) : bottom);
    const above = other(bottom);
    fill(above, previous, labels.previous);
    above.place(previous ? 'previous' : 'hidden');
    fill(bottom, current, labels.current);
    bottom.place('current');
  }

  // When quiet the window fades out with its last words, which the next sentence replaces.
  function draw() {
    clearTimeout(timer);
    const now = Date.now();
    const screen = layout(segments.values(), voices.size, now, mode);
    if (screen.next !== null) timer = setTimeout(draw, screen.next - now);
    setQuiet(screen.current === null);
    if (screen.current) show(screen.current, screen);
  }

  bottom.place('current');
  other(bottom).place('hidden');

  return {
    follow(next: SubtitleShow) {
      mode = next;
      draw();
    },
    heard(segment: Heard, text: string) {
      update(segment, 'original', { text, final: segment.is_final });
    },
    said(segment: Heard, text: string, settled = 0) {
      update(segment, 'translation', { text, final: segment.is_final, settled });
    },
    clear() {
      clearTimeout(timer);
      segments.clear();
      voices.clear();
      for (const turn of turns) fill(turn, null, null);
      other(bottom).place('hidden');
      setQuiet(true);
    },
    dispose() {
      clearTimeout(timer);
    },
  };
}
export type Subtitles = ReturnType<typeof subtitles>;
