// Generated from the Rust types by `cargo test -p openlang` (app/src/bindings.rs). Do not edit.

export type AppError = { "code": "permission", "detail": Origin } | { "code": "language", "detail": string } | { "code": "model_missing", "detail": string } | { "code": "needs_action", "detail": string } | { "code": "config", "detail": string } | { "code": "device", "detail": string } | { "code": "provider", "detail": string } | { "code": "graph", "detail": string } | { "code": "paused", "detail": string } | { "code": "cancelled", "detail": string };

export type Choice = { value: string, label: string, };

export type Descriptor = { id: string, name: string, summary: string, fields: Array<Field>, };

/**
 * A model that downloads while captions go on, for the island. Sent as `null` once it is done,
 * and with `error` when it failed: captions go on without it.
 */
export type Download = { name: string, progress: number, error: AppError | null, paused: boolean, };

/**
 * A download people can pause, resume or cancel from the island.
 */
export type DownloadTarget = "start" | "speakers";

export type Edge = "start" | "middle" | "end";

export type EventBody = { "type": "started", "data": SessionInfo } | { "type": "transcript", "data": Transcript } | { "type": "translation", "data": Translation } | { "type": "silent", "data": { origin: Origin, silent: boolean, } } | { "type": "level", "data": { origin: Origin, level: number, } } | { "type": "overrun", "data": { origin: Origin, lost_samples: number, } } | { "type": "failed", "data": { node: string, error: AppError, } } | { "type": "arrived", "data": { node: string, } } | { "type": "ended", "data": { ended_at_unix_ms: number, } };

/**
 * One setting a provider needs. The settings screen is drawn from these.
 */
export type Field = { key: string, label: string, kind: FieldKind, default: string, };

export type FieldKind = { "type": "text" } | { "type": "secret" } | { "type": "choice", choices: Array<Choice>, };

export type Floating = "caption" | "island";

/**
 * One finished line as it is stored and sent to the window.
 */
export type HistoryLine = { 
/**
 * When the speech began, in unix milliseconds.
 */
at: number, speaker: Speaker | null, 
/**
 * `None` when it was not known.
 */
language: string | null, text: string, translation: string | null, };

export type HistorySession = { 
/**
 * The file name without `.jsonl`, also the session's start in unix milliseconds.
 */
id: string, started_at: number, 
/**
 * From the start to the latest spoken line.
 */
length_ms: number, lines: number, 
/**
 * Why the file cannot be read, when it cannot.
 */
problem: string | null, };

/**
 * Finished lines saved on this computer, never sent anywhere.
 */
export type HistorySettings = { save: boolean, 
/**
 * Sessions older than this are removed when the app starts.
 */
keep_days: number, };

export type IslandMode = "always" | "hide_listening" | "problems";

export type Languages = { 
/**
 * BCP 47 tags.
 */
tags: Array<string>, can_detect: boolean, };

export type Location = "on_device" | "network";

/**
 * Which side of the conversation the audio came from.
 */
export type Origin = "system" | "microphone";

export type Place = { "kind": "preset", h: Edge, v: Edge, 
/**
 * The display it was chosen on; the main one when absent or unplugged.
 */
monitor: string | null, } | { "kind": "custom", x: number, y: number, h: Edge, v: Edge, };

/**
 * What the windows word and offer differently per system.
 */
export type Platform = { os: string, privacy: Array<Origin>, };

export type ProviderInfo = { descriptor: Descriptor, location: Location, languages: Languages, readiness: Readiness, 
/**
 * Keys of secrets already stored. Their values never reach the window.
 */
stored_secrets: Array<string>, };

export type Readiness = { "state": "ready" } | { "state": "needs_download", bytes: number | null, } | { "state": "needs_action", message: string, } | { "state": "unsupported", message: string, };

export type SavedLine = { session: string, line: HistoryLine, };

/**
 * Identity and timing shared by everything derived from one stretch of speech.
 */
export type Segment = { id: SegmentId, revision: number, origin: Origin, 
/**
 * `None` while not known, or when speakers are not told apart.
 */
speaker: Speaker | null, start: { secs: number; nanos: number }, end: { secs: number; nanos: number }, is_final: boolean, };

export type SegmentId = string;

export type SessionEvent = { schema: number, session: SessionId, body: EventBody, };

export type SessionId = string;

export type SessionInfo = { started_at_unix_ms: number, origins: Array<Origin>, source_language: string | null, target_language: string, stt: Array<string>, translators: Array<string>, 
/**
 * Sources whose voices are told apart, so their lines may still get a speaker.
 */
told_apart: Array<Origin>, };

export type Settings = { sources: Array<string>, 
/**
 * `None` asks the recognizer to detect the language.
 */
source_language: string | null, 
/**
 * The language heard last. With Auto, recognition starts in it before detection.
 */
heard_language: string | null, target_language: string, 
/**
 * In order of preference; the rest are fallbacks.
 */
stt: Array<string>, translators: Array<string>, options: { [key in string]: { [key in string]: string } }, allow_network: boolean, subtitle: SubtitleStyle, 
/**
 * The caption ignores the mouse; the controls never do.
 */
click_through: boolean, caption_place: Place, 
/**
 * The width people gave the caption, in points; its page sets the height.
 */
caption_width: number, island_place: Place, island_mode: IslandMode, 
/**
 * Three bars on the controls that move with the sound while listening.
 */
sound_bars: boolean, 
/**
 * Starts and stops from any app, in the format of `hotkey::parse`.
 */
hotkey: string, speakers: Speakers, history: HistorySettings, };

export type Snapshot = { settings: Settings, 
/**
 * False when another app owns the shortcut.
 */
hotkey_works: boolean, sources: Array<SourceInfo>, stt: Array<ProviderInfo>, translators: Array<ProviderInfo>, text_size: [number, number], 
/**
 * The speaker levels this computer can run.
 */
speakers: Array<Speakers>, };

export type SourceInfo = { descriptor: Descriptor, };

/**
 * Who said a segment.
 */
export type Speaker = { "kind": "you" } | { "kind": "person", number: number, };

/**
 * How much work goes into telling voices apart; each level loads only the models it needs.
 */
export type Speakers = "off" | "labels" | "separate";

export type Status = { "state": "idle" } | { "state": "starting" } | { "state": "preparing", name: string, progress: number, 
/**
 * True when Pause and Cancel can stop this download.
 */
can_halt: boolean, } | { "state": "paused", name: string, progress: number, } | { "state": "listening" } | { "state": "stopping" } | { "state": "error", error: AppError, };

export type SubtitleShow = "both" | "translation" | "original";

/**
 * How subtitles look. The caption window turns each field into CSS.
 */
export type SubtitleStyle = { show: SubtitleShow, text_size: number, 
/**
 * `None` uses the system font.
 */
font: string | null, color: string, 
/**
 * A blurred, see-through panel behind the text, so it reads over bright video too.
 */
backdrop: boolean, };

export type Transcript = { segment: Segment, 
/**
 * `None` while Auto was asked for and the recognizer did not say which it heard.
 */
language: string | null, text: string, };

export type Translation = { segment: Segment, source: string, language: string, text: string, 
/**
 * How much of `text` will not change before the final, in UTF-16 code units (as JavaScript
 * counts): the translations of the leading clauses, and pieces of a growing clause, whose
 * words settled (`settle.rs`). All of it in a final.
 */
settled: number, };

/** Every event the windows can listen to, with what it carries. */
export interface Events {
  status: Status;
  settings: Settings;
  session: SessionEvent;
  download: Download | null;
  preview: boolean;
  edges: [Edge, Edge];
  history_line: SavedLine;
}

/** Every command the windows can invoke. */
export type Command =
  | 'snapshot'
  | 'current'
  | 'save'
  | 'set_secret'
  | 'start'
  | 'stop'
  | 'pause_download'
  | 'cancel_download'
  | 'resume_download'
  | 'show_settings'
  | 'show_history'
  | 'history_sessions'
  | 'history_read'
  | 'history_delete'
  | 'history_delete_all'
  | 'history_export'
  | 'set_visible'
  | 'resize_island'
  | 'fit_caption'
  | 'drag_start'
  | 'drag_move'
  | 'drag_end'
  | 'set_preset'
  | 'preview'
  | 'open_privacy'
  | 'platform'
;
