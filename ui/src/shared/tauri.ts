// The only place that talks to the Rust side: one function per command, one per event.
import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type {
  Edge,
  Floating,
  Platform,
  PrivacyPane,
  SessionEvent,
  Settings,
  Snapshot,
  Status,
} from './types';

export const commands = {
  platform: () => invoke<Platform>('platform'),
  current: () => invoke<[Settings, Status]>('current'),
  snapshot: () => invoke<Snapshot>('snapshot'),
  save: (settings: Settings) => invoke<null>('save', { settings }),
  setSecret: (provider: string, key: string, value: string) =>
    invoke<null>('set_secret', { provider, key, value }),
  start: () => invoke<null>('start'),
  stop: () => invoke<null>('stop'),
  showSettings: () => invoke<null>('show_settings'),
  setVisible: (window: Floating, visible: boolean) => invoke<null>('set_visible', { window, visible }),
  resizeIsland: (width: number, height: number) => invoke<null>('resize_island', { width, height }),
  fitCaption: (height: number) => invoke<null>('fit_caption', { height }),
  dragStart: (window: Floating) => invoke<null>('drag_start', { window }),
  dragMove: (dx: number, dy: number) => invoke<null>('drag_move', { dx, dy }),
  dragEnd: () => invoke<null>('drag_end'),
  setPreset: (window: Floating, h: Edge, v: Edge) => invoke<null>('set_preset', { window, h, v }),
  preview: (on: boolean) => invoke<null>('preview', { on }),
  openPrivacy: (pane: PrivacyPane) => invoke<null>('open_privacy', { pane }),
};

export interface Events {
  settings: Settings;
  status: Status;
  session: SessionEvent;
  preview: boolean;
  edges: [Edge, Edge];
}

export function on<K extends keyof Events>(
  name: K,
  handler: (payload: Events[K]) => void,
): Promise<UnlistenFn> {
  return listen<Events[K]>(name, (e) => {
    handler(e.payload);
  });
}
