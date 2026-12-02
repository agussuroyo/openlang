import { speakerKey } from '../shared/speakers';
import type { Origin, Speaker, SubtitleShow } from '../shared/types';

// Which segments the caption shows, decided from what was heard and the time alone, so the screen is
// the same however the results arrived. subtitles.ts only draws the answer.
export const QUIET_AFTER = 6000; // ms with nothing new

export interface Line {
  text: string;
  final: boolean;
  settled?: number; // how much of the text the engine will not change, in UTF-16 code units
}

// Segment ids are random, so `rank` is the order they were first seen: a late result of an older
// segment never pulls the caption back.
export interface Segment {
  id: string;
  rank: number;
  origin: Origin;
  speaker: Speaker | null;
  overlaps: string[]; // ids of segments still talking when this one was first seen
  original?: Line;
  translation?: Line;
  at: number; // last time its words changed
}

export interface Screen {
  current: Segment | null;
  previous: Segment | null;
  labels: { current: Speaker | null; previous: Speaker | null };
  next: number | null; // when time alone changes the screen
}

const shownLine = (segment: Segment, mode: SubtitleShow) =>
  mode === 'translation' ? segment.translation : segment.original;
// Talking while its words are not final, whatever is shown: a translation that never ends is not a lane.
export const live = (segment: Segment) => segment.original?.final === false;

// Known to be two people: both known and different, or heard from different sides, since the
// microphone is always You and system audio never is.
function differ(a: Pick<Segment, 'origin' | 'speaker'>, b: Segment): boolean {
  if (a.speaker && b.speaker) return speakerKey(a.speaker) !== speakerKey(b.speaker);
  return a.origin !== b.origin;
}

// A sentence whose speaker is not told yet counts as said by whoever finished the sentence before it, so one
// speaker's turn above never blinks. Only for choosing that turn: its label waits for the real speaker.
// A lane that talked over it is someone else, so it never lends its speaker.
function speakerOf(current: Segment, fresh: Segment[]): Speaker | null {
  if (current.speaker !== null) return current.speaker;
  const before = fresh.find(
    (segment) =>
      segment.rank < current.rank &&
      !live(segment) &&
      !current.overlaps.includes(segment.id) &&
      segment.origin === current.origin &&
      segment.speaker !== null,
  );
  return before?.speaker ?? null;
}

/** `voices` is how many speakers were heard this session. */
export function layout(segments: Iterable<Segment>, voices: number, now: number, mode: SubtitleShow): Screen {
  const all = [...segments];
  const quiet = (segment: Segment) => now - segment.at >= QUIET_AFTER;
  // A late result keeps an older segment fresh, but it never outlives a newer one: only a lane still talking does.
  const newestQuiet = Math.max(0, ...all.filter(quiet).map((segment) => segment.rank));
  const fresh = all
    .filter((segment) => shownLine(segment, mode)?.text && !quiet(segment))
    .filter((segment) => live(segment) || segment.rank > newestQuiet)
    .sort((a, b) => b.rank - a.rank);
  const talking = fresh.filter(live);
  const current = (talking.length > 1 ? talking[0] : fresh[0]) ?? null;
  const next = fresh.length ? Math.min(...fresh.map((segment) => segment.at + QUIET_AFTER)) : null;
  if (!current) return { current, previous: null, labels: { current: null, previous: null }, next };

  // Another lane still talking stays above, and so does one that overlapped it while its speaker is
  // unknown; otherwise the newest recent turn of someone else.
  const lane =
    talking.find((segment) => segment !== current) ??
    (current.speaker === null ? fresh.find((segment) => current.overlaps.includes(segment.id)) : undefined);
  const speaker = lane ? current.speaker : speakerOf(current, fresh);
  const previous =
    lane ??
    fresh.find((segment) => segment !== current && differ({ origin: current.origin, speaker }, segment)) ??
    null;
  const you = (segment: Segment | null) => segment?.speaker?.kind === 'you';
  const labelled = voices > 1 || you(current) || you(previous);
  if (!labelled) return { current, previous, labels: { current: null, previous: null }, next };
  return {
    current,
    previous,
    labels: { current: current.speaker, previous: previous?.speaker ?? null },
    next,
  };
}
