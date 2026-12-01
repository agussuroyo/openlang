import { speakerLabel } from '../shared/speakers';
import type { SubtitleShow } from '../shared/types';

// Which segments the caption shows, decided from what was heard and the time alone, so the screen is
// the same however the results arrived. subtitles.ts only draws the answer.
export const QUIET_AFTER = 6000; // ms with nothing new
const YOU = speakerLabel({ kind: 'you' });

export interface Line {
  text: string;
  final: boolean;
}

// Segment ids are random, so `rank` is the order they were first seen: a late result of an older
// segment never pulls the caption back.
export interface Segment {
  id: string;
  rank: number;
  speaker: string | null;
  original?: Line;
  translation?: Line;
  at: number; // last time its words changed
}

export interface Screen {
  current: Segment | null;
  previous: Segment | null;
  labels: { current: string | null; previous: string | null };
  next: number | null; // when time alone changes the screen
}

const shownLine = (segment: Segment, mode: SubtitleShow) =>
  mode === 'translation' ? segment.translation : segment.original;
const live = (segment: Segment, mode: SubtitleShow) => shownLine(segment, mode)?.final === false;

// Known to be two people: both known and different, or one is You and the other unknown, since the
// microphone is always You and system audio never is.
export function differ(a: string | null, b: string | null): boolean {
  if (a !== null && b !== null) return a !== b;
  return (a === YOU) !== (b === YOU);
}

// A sentence whose speaker is not told yet counts as said by whoever finished the sentence before it, so one
// speaker's turn above never blinks. Only for choosing that turn: its label waits for the real speaker.
function speakerOf(current: Segment, fresh: Segment[], mode: SubtitleShow): string | null {
  if (current.speaker !== null) return current.speaker;
  const before = fresh.find(
    (segment) =>
      segment.rank < current.rank &&
      !live(segment, mode) &&
      segment.speaker !== null &&
      segment.speaker !== YOU,
  );
  return before?.speaker ?? null;
}

/** `voices` is how many speakers were heard this session. */
export function layout(segments: Iterable<Segment>, voices: number, now: number, mode: SubtitleShow): Screen {
  const fresh = [...segments]
    .filter((segment) => shownLine(segment, mode)?.text && now - segment.at < QUIET_AFTER)
    .sort((a, b) => b.rank - a.rank);
  const talking = fresh.filter((segment) => live(segment, mode));
  const current = (talking.length > 1 ? talking[0] : fresh[0]) ?? null;
  const next = fresh.length ? Math.min(...fresh.map((segment) => segment.at + QUIET_AFTER)) : null;
  if (!current) return { current, previous: null, labels: { current: null, previous: null }, next };

  // Another lane still talking stays above; otherwise the newest recent turn of someone else.
  const lane = talking.find((segment) => segment !== current);
  const speaker = lane ? current.speaker : speakerOf(current, fresh, mode);
  const previous =
    lane ?? fresh.find((segment) => segment !== current && differ(speaker, segment.speaker)) ?? null;
  const labelled = voices > 1 || current.speaker === YOU || previous?.speaker === YOU;
  if (!labelled) return { current, previous, labels: { current: null, previous: null }, next };
  return {
    current,
    previous,
    labels: { current: current.speaker, previous: previous?.speaker ?? null },
    next,
  };
}
