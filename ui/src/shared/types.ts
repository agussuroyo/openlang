// The shapes the Rust side sends and accepts, as serde writes them. Each names its source.

/** `crates/core/src/error.rs` `Error` */
export type ErrorCode =
  | 'permission'
  | 'language'
  | 'model_missing'
  | 'needs_action'
  | 'config'
  | 'device'
  | 'provider'
  | 'graph'
  | 'paused'
  | 'cancelled';
export type AppError =
  { code: 'permission'; detail: Origin } | { code: Exclude<ErrorCode, 'permission'>; detail: string };

/** `app/src/placement.rs` `Edge`, `Place` */
export type Edge = 'start' | 'middle' | 'end';
export type Place =
  | { kind: 'preset'; h: Edge; v: Edge; monitor: string | null }
  | { kind: 'custom'; x: number; y: number; h: Edge; v: Edge };

/** `app/src/windows.rs` `Floating` */
export type Floating = 'caption' | 'island';

/** `app/src/settings.rs` `SubtitleShow`, `SubtitleStyle`, `IslandMode`, `HistorySettings`, `Settings` */
export type SubtitleShow = 'both' | 'translation' | 'original';
export interface SubtitleStyle {
  show: SubtitleShow;
  text_size: number;
  font: string | null;
  color: string;
  backdrop: boolean;
}
export type IslandMode = 'always' | 'hide_listening' | 'problems';
export interface HistorySettings {
  save: boolean;
  keep_days: number;
}
export interface Settings {
  sources: string[];
  source_language: string | null;
  heard_language: string | null;
  target_language: string;
  stt: string[];
  translators: string[];
  options: Record<string, Record<string, string>>;
  allow_network: boolean;
  subtitle: SubtitleStyle;
  click_through: boolean;
  caption_place: Place;
  caption_size: [number, number];
  island_place: Place;
  island_mode: IslandMode;
  sound_bars: boolean;
  hotkey: string;
  speakers: Speakers;
  history: HistorySettings;
}

/** `openlang_core::domain::Speakers` */
export type Speakers = 'off' | 'labels' | 'separate';

/** `app/src/engine.rs` `Status` */
export type Status =
  | { state: 'idle' }
  | { state: 'starting' }
  | { state: 'preparing'; name: string; progress: number; can_halt: boolean }
  | { state: 'paused'; name: string; progress: number }
  | { state: 'listening' }
  | { state: 'stopping' }
  | { state: 'error'; error: AppError };

/** `app/src/engine.rs` `Download`: a model that downloads while captions go on, with `error` once it failed */
export interface Download {
  name: string;
  progress: number;
  error: AppError | null;
  paused: boolean;
}

/** `app/src/engine.rs` `DownloadTarget` */
export type DownloadTarget = 'start' | 'speakers';

/** `crates/core/src/ports.rs` `Location`, `Descriptor`, `Field`, `FieldKind`, `Readiness`, `Languages` */
export type Location = 'on_device' | 'network';
export type FieldKind =
  { type: 'text' } | { type: 'secret' } | { type: 'choice'; choices: { value: string; label: string }[] };
export interface Field {
  key: string;
  label: string;
  kind: FieldKind;
  default: string;
}
export interface Descriptor {
  id: string;
  name: string;
  summary: string;
  fields: Field[];
}
export type Readiness =
  | { state: 'ready' }
  | { state: 'needs_download'; bytes: number | null }
  | { state: 'needs_action'; message: string }
  | { state: 'unsupported'; message: string };
export interface Languages {
  tags: string[];
  can_detect: boolean;
}

/** `app/src/commands.rs` `SourceInfo`, `ProviderInfo`, `Snapshot`, `Platform` */
export interface SourceInfo {
  descriptor: Descriptor;
}
export interface ProviderInfo {
  descriptor: Descriptor;
  location: Location;
  languages: Languages;
  readiness: Readiness;
  stored_secrets: string[];
}
export interface Snapshot {
  settings: Settings;
  hotkey_works: boolean;
  sources: SourceInfo[];
  stt: ProviderInfo[];
  translators: ProviderInfo[];
  separates: boolean;
}
export interface Platform {
  os: string;
  /** The captures this system has a privacy page for. */
  privacy: Origin[];
}

/** `crates/core/src/domain.rs` `SessionEvent`, `EventBody` (EVENT_SCHEMA 6). Only the fields the windows read. */
export type Origin = 'system' | 'microphone';
export type Speaker = { kind: 'you' } | { kind: 'person'; number: number };
interface Segment {
  id: string;
  speaker: Speaker | null;
  is_final: boolean;
}
export type EventBody =
  | { type: 'started'; data: unknown }
  | { type: 'transcript'; data: { segment: Segment; language: string | null; text: string } }
  | { type: 'translation'; data: { segment: Segment; text: string } }
  | { type: 'silent'; data: { origin: Origin; silent: boolean } }
  | { type: 'level'; data: { origin: Origin; level: number } }
  | { type: 'overrun'; data: { origin: Origin; lost_samples: number } }
  | { type: 'failed'; data: { node: string; error: AppError } }
  | { type: 'ended'; data: unknown };
export interface SessionEvent {
  schema: number;
  session: string;
  body: EventBody;
}

/** `app/src/history/store.rs` `Entry`, `Summary`; `app/src/history/mod.rs` `Saved` */
export interface HistoryLine {
  /** Unix milliseconds. */
  at: number;
  speaker: Speaker | null;
  language: string | null;
  text: string;
  translation: string | null;
}
export interface HistorySession {
  id: string;
  started_at: number;
  length_ms: number;
  lines: number;
  problem: string | null;
}
export interface SavedLine {
  session: string;
  line: HistoryLine;
}
