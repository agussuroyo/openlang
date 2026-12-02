// The one place a speaker gets its words, for the caption, the history and the settings preview.
import type { Speaker } from './types';

export function speakerLabel(speaker: Speaker): string {
  return speaker.kind === 'you' ? 'You' : `Speaker ${speaker.number}`;
}

/** Who a speaker is, as a value two equal speakers share. */
export function speakerKey(speaker: Speaker): string {
  return speaker.kind === 'you' ? 'you' : `person ${speaker.number}`;
}
