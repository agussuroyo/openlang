// How saved lines read as words: on screen, when copied and when exported.
import { speakerLabel } from '../shared/speakers';
import type { HistoryLine, HistorySession } from '../shared/types';

const day = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' });
const clock = new Intl.DateTimeFormat(undefined, { timeStyle: 'medium' });

export const sessionDate = (s: HistorySession) => day.format(s.started_at);
export const lineTime = (l: HistoryLine) => clock.format(l.at);

export function duration(ms: number): string {
  const minutes = Math.round(ms / 60_000);
  if (minutes < 1) return 'Under a minute';
  if (minutes < 60) return `${String(minutes)} min`;
  return `${String(Math.floor(minutes / 60))} h ${String(minutes % 60)} min`;
}

/** One line as plain text: time, who, what was said, and the translation under it. */
export function lineText(l: HistoryLine): string {
  const who = l.speaker ? `${speakerLabel(l.speaker)}: ` : '';
  const said = `${lineTime(l)}  ${who}${l.text}`;
  return l.translation ? `${said}\n${l.translation}` : said;
}

export function sessionText(s: HistorySession, lines: HistoryLine[]): string {
  return [`OpenLang, ${sessionDate(s)}`, ...lines.map(lineText)].join('\n\n') + '\n';
}
