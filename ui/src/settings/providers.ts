// Reading engine lists. The first engine in a list is the one in use; the second, if any, is its fallback.
import { languageName } from '../shared/platform';
import type { ProviderInfo } from '../shared/types';

export const provider = (list: ProviderInfo[], id: string | undefined) =>
  list.find((p) => p.descriptor.id === id);

export const byName = (tags: string[]): [string, string][] =>
  tags.map((t): [string, string] => [t, languageName(t)]).sort((a, b) => a[1].localeCompare(b[1], 'en'));

export type Tone = 'ok' | 'wait' | 'bad';
interface ReadinessText {
  tone: Tone;
  label: string;
  detail: string;
}
export function readiness({ readiness: r }: ProviderInfo): ReadinessText {
  switch (r.state) {
    case 'ready':
      return { tone: 'ok', label: 'Ready', detail: '' };
    case 'needs_download':
      return {
        tone: 'wait',
        label: r.bytes ? `${Math.round(r.bytes / 1e6)} MB` : 'Download',
        detail: 'Downloads once when you press Start.',
      };
    case 'needs_action':
      return { tone: 'bad', label: 'Needs setup', detail: r.message };
    case 'unsupported':
      return { tone: 'bad', label: 'Not supported', detail: r.message };
  }
}
