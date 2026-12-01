// Wording that differs per system or per language, shared by every window.
import { createContext, useContext } from 'react';
import type { AppError, Platform } from './types';

export const PlatformContext = createContext<Platform | null>(null);

/** What differs per system comes from the Rust side, so the UI never guesses from the user agent. */
export function usePlatform() {
  const platform = useContext(PlatformContext);
  if (!platform) throw new Error('usePlatform needs a PlatformContext provider');
  const isMac = platform.os === 'macos';
  return {
    ...platform,
    isMac,
    trayName: isMac ? 'the menu bar' : 'the system tray',
    keyCaps: (shortcut: string) => keyCaps(shortcut, platform.os),
  };
}

const names = new Intl.DisplayNames(['en'], { type: 'language' });
export function languageName(tag: string | null): string {
  if (!tag) return 'Detect automatically';
  try {
    return names.of(tag) ?? tag;
  } catch {
    return tag;
  }
}

export const short = (tag: string | null) => (tag ? (tag.split('-')[0] ?? tag).toUpperCase() : 'AUTO');

// The keys of a shortcut such as "Ctrl+Alt+Shift+Space", named as this system names them.
const MAC_KEYS: Record<string, string> = { Ctrl: '⌃', Alt: '⌥', Shift: '⇧', Super: '⌘' };
function keyCaps(shortcut: string, os: string): string[] {
  const superKey = os === 'windows' ? 'Win' : 'Super';
  return shortcut
    .split('+')
    .map((k) => k.replace(/^(Key|Digit)(?=.)/, ''))
    .map((k) => (os === 'macos' ? (MAC_KEYS[k] ?? k) : k === 'Super' ? superKey : k));
}

const titles: Record<AppError['code'], string> = {
  permission: 'Permission needed',
  language: 'Language not supported',
  model_missing: 'Setup needed',
  config: 'Settings incomplete',
  device: 'Audio device problem',
  provider: 'Engine failed',
  graph: 'Internal error',
  paused: 'Download paused',
  cancelled: 'Download cancelled',
};
export interface Explained {
  title: string;
  detail: string;
  code?: AppError['code'];
}
export function explain(error: unknown): Explained {
  if (isAppError(error)) return { title: titles[error.code], detail: error.detail, code: error.code };
  return { title: 'Something went wrong', detail: String(error) };
}
function isAppError(e: unknown): e is AppError {
  return typeof e === 'object' && e !== null && 'code' in e && typeof e.code === 'string' && e.code in titles;
}
