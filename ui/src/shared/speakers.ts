// Who said a line, in words. Every window names speakers through this one function.
import type { Speaker } from './types';

export function speakerLabel(speaker: Speaker): string {
  return speaker.kind === 'you' ? 'You' : `Speaker ${String(speaker.number)}`;
}
