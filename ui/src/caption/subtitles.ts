import { speakerLabel } from '../shared/speakers';
import type { Speaker, SubtitleShow } from '../shared/types';
import type { Steady } from './steady';

// Movie style subtitles in turns: the newest at the bottom, and above it, dimmed, the turn another speaker said
// just before. Plain objects, not React state: partials arrive many times a second and only a few text nodes change.
const QUIET_AFTER = 6000; // ms with nothing new
const KEEP = 40; // segments remembered, so a late result of an older one is known

export type Role = 'current' | 'previous' | 'hidden';

/** One turn on screen: its original and translation lines and the speaker label before them. */
export interface Turn {
  original: Steady;
  translation: Steady;
  label(text: string | null): void;
  place(role: Role): void;
}

interface Heard {
  text: string;
  final: boolean;
}

// Segment ids are random, so `rank` is the order they were first seen. Two sources (system audio and
// microphone) interleave, and a late result of an older segment must not pull the caption back.
interface Segment {
  rank: number;
  speaker: string | null;
  original?: Heard;
  translation?: Heard;
}

// Two known speakers who differ. Unknown means the same, so a caption without speakers keeps one turn.
const differ = (a: string | null, b: string | null) => a !== null && b !== null && a !== b;
// The next voice may be another: it differs, or it is not known yet after a known one (it is told a little later).
const another = (before: string | null, next: string | null) =>
  differ(before, next) || (before !== null && next === null);
const YOU = speakerLabel({ kind: 'you' });

export function subtitles(turns: readonly [Turn, Turn], onQuiet: (quiet: boolean) => void) {
  const segments = new Map<string, Segment>();
  const voices = new Set<string>(); // speakers heard this session
  const holds = new Map<Turn, string>(); // turn -> id of the segment it shows
  let [current, previous] = turns;
  let shown: SubtitleShow = 'both';
  let timer: ReturnType<typeof setTimeout> | undefined;
  let fading: ReturnType<typeof setTimeout> | undefined;
  let seq = 0;
  let currentAt = 0; // when the bottom turn last changed

  function remember(id: string, speaker: Speaker | null): Segment {
    let segment = segments.get(id);
    if (!segment) {
      segment = { rank: ++seq, speaker: null };
      segments.set(id, segment);
      if (segments.size > KEEP) segments.delete(segments.keys().next().value as string);
    }
    if (speaker) {
      segment.speaker = speakerLabel(speaker);
      voices.add(segment.speaker);
    }
    return segment;
  }

  function held(turn: Turn): Segment | undefined {
    const id = holds.get(turn);
    return id === undefined ? undefined : segments.get(id);
  }
  const turnOf = (id: string) => turns.find((turn) => holds.get(turn) === id);

  function wake() {
    clearTimeout(timer);
    onQuiet(false);
    timer = setTimeout(() => {
      onQuiet(true);
    }, QUIET_AFTER);
  }

  function empty(turn: Turn) {
    holds.delete(turn);
    turn.original.clear();
    turn.translation.clear();
    turn.label(null);
  }

  function retire() {
    clearTimeout(fading);
    empty(previous);
    previous.place('hidden');
  }

  // The turn before stays only while it is fresh: QUIET_AFTER after its last word, it goes.
  function freshen() {
    clearTimeout(fading);
    fading = setTimeout(retire, QUIET_AFTER);
  }

  // The line on screen has its final: nothing more of this segment moves the caption on.
  function ended(segment: Segment): boolean {
    return (shown === 'translation' ? segment.translation : segment.original)?.final === true;
  }

  // A newer segment takes the bottom turn. The turn there moves up first while it is still being said (two
  // voices or sources at once) or another speaker may have said it, unless it went quiet QUIET_AFTER ago:
  // then only it goes, and a turn above still being said stays until its own fading.
  function take(id: string, segment: Segment): Turn | undefined {
    const newest = held(current);
    if (newest && segment.rank < newest.rank) return undefined;
    const quiet = Date.now() - currentAt > QUIET_AFTER;
    if (!quiet && newest && (!ended(newest) || another(newest.speaker, segment.speaker))) {
      [current, previous] = [previous, current];
      previous.place('previous');
      freshen();
    } else {
      const before = held(previous);
      if (before && ended(before) && !differ(before.speaker, segment.speaker)) retire();
    }
    empty(current);
    holds.set(current, id);
    current.place('current');
    return current;
  }

  // Your own words always say so; other labels once a second voice was heard.
  function label() {
    const labelled = voices.size > 1 || voices.has(YOU);
    for (const each of turns) each.label(labelled ? (held(each)?.speaker ?? null) : null);
  }

  function render(turn: Turn, segment: Segment) {
    if (segment.original) turn.original.write(segment.original.text, segment.original.final);
    if (segment.translation) turn.translation.write(segment.translation.text, segment.translation.final);
    label();
  }

  // The bottom turn's speaker is now known and is the one above: one person, one turn.
  function join(id: string, segment: Segment) {
    if (holds.get(current) !== id) return;
    const before = held(previous);
    if (before && ended(before) && before.speaker === segment.speaker) retire();
  }

  // With translations only, the translation moves the caption on; otherwise the original does, and the
  // translation line stays empty until this sentence's own translation.
  function update(id: string, speaker: Speaker | null, line: 'original' | 'translation', heard: Heard) {
    const learned = speaker !== null && segments.get(id)?.speaker === null;
    const segment = remember(id, speaker);
    segment[line] = heard;
    if (learned) join(id, segment);
    const hidden = line === 'original' ? 'translation' : 'original';
    if (shown === hidden) {
      // A final sent again names its speaker, on either line.
      if (turnOf(id)) label();
      return;
    }
    const turn = turnOf(id) ?? take(id, segment);
    if (!turn) return;
    if (turn === previous) freshen();
    else currentAt = Date.now();
    render(turn, segment);
    wake();
  }

  current.place('current');
  previous.place('hidden');

  return {
    follow(mode: SubtitleShow) {
      shown = mode;
    },
    heard(id: string, speaker: Speaker | null, text: string, final: boolean) {
      update(id, speaker, 'original', { text, final });
    },
    said(id: string, speaker: Speaker | null, text: string, final: boolean) {
      update(id, speaker, 'translation', { text, final });
    },
    clear() {
      clearTimeout(timer);
      retire();
      empty(current);
      segments.clear();
      voices.clear();
      onQuiet(true);
    },
    dispose() {
      clearTimeout(timer);
      clearTimeout(fading);
    },
  };
}
export type Subtitles = ReturnType<typeof subtitles>;
