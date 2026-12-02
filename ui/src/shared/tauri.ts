// The only place that talks to the Rust side: one function per command, one per event.
import { invoke, type InvokeArgs } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type {
  Command,
  DownloadTarget,
  Edge,
  Events,
  Floating,
  HistoryLine,
  HistorySession,
  Origin,
  Platform,
  Settings,
  Snapshot,
  Status,
} from './types';

const call = <T>(command: Command, args?: InvokeArgs) => invoke<T>(command, args);

export const commands = {
  platform: () => call<Platform>('platform'),
  current: () => call<[Settings, Status]>('current'),
  snapshot: () => call<Snapshot>('snapshot'),
  /** Resolves to the snapshot after the change. */
  save: (settings: Settings) => call<Snapshot>('save', { settings }),
  setSecret: (provider: string, key: string, value: string) =>
    call<null>('set_secret', { provider, key, value }),
  start: () => call<null>('start'),
  stop: () => call<null>('stop'),
  pauseDownload: (target: DownloadTarget) => call<null>('pause_download', { target }),
  resumeDownload: (target: DownloadTarget) => call<null>('resume_download', { target }),
  cancelDownload: (target: DownloadTarget) => call<null>('cancel_download', { target }),
  showSettings: () => call<null>('show_settings'),
  showHistory: () => call<null>('show_history'),
  historySessions: () => call<HistorySession[]>('history_sessions'),
  historyRead: (id: string) => call<HistoryLine[]>('history_read', { id }),
  historyDelete: (id: string) => call<null>('history_delete', { id }),
  historyDeleteAll: () => call<null>('history_delete_all'),
  /** Saves `text` into the Downloads folder; resolves to where it went. */
  historyExport: (id: string, text: string) => call<string>('history_export', { id, text }),
  setVisible: (window: Floating, visible: boolean) => call<null>('set_visible', { window, visible }),
  resizeIsland: (width: number, height: number) => call<null>('resize_island', { width, height }),
  fitCaption: (height: number) => call<null>('fit_caption', { height }),
  dragStart: (window: Floating) => call<null>('drag_start', { window }),
  dragMove: (dx: number, dy: number) => call<null>('drag_move', { dx, dy }),
  dragEnd: () => call<null>('drag_end'),
  setPreset: (window: Floating, h: Edge, v: Edge) => call<null>('set_preset', { window, h, v }),
  preview: (on: boolean) => call<null>('preview', { on }),
  openPrivacy: (origin: Origin) => call<null>('open_privacy', { origin }),
};

export function on<K extends keyof Events>(
  name: K,
  handler: (payload: Events[K]) => void,
): Promise<UnlistenFn> {
  return listen<Events[K]>(name, (e) => {
    handler(e.payload);
  });
}
