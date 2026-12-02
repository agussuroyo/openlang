import { useCallback, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { Icon, type IconName } from '../shared/icons';
import { clamp, num } from '../shared/motion';
import { explain, short, usePlatform, type Explained } from '../shared/platform';
import { isLive } from '../shared/status';
import { commands } from '../shared/tauri';
import type { Download, DownloadTarget, Edge, SessionEvent, Settings, Status } from '../shared/types';
import { useDrag } from '../shared/useDrag';
import { useTauriEvents } from '../shared/useTauriEvents';
import { soundBars, type SoundBars } from './bars';
import { Clock } from './Clock';
import { innerWidth, shape, type Shape, type View } from './shape';

const SETTLE = 700; // ms the window keeps its larger size while the island shrinks
const COLLAPSE = 5000; // ms the panel stays open
const PROMPT_HINT = 5000; // ms before "Starting" points at the macOS dialog
const FETCH_QUIET = 8000; // ms without model_missing that means the model arrived

/** Runs a command on a press; a failure shows on the island. */
type Run = (command: () => Promise<unknown>) => () => void;

/** What the panel says about the session while it listens. */
type Note = 'listening' | 'silent' | 'fetching';

/** A dismissed error leaves nothing running, so the island looks idle until the next status. */
function viewOf(status: Status, problem: Explained | null, panel: boolean): View {
  if (problem) return 'error';
  if (status.state === 'error') return 'idle';
  if (panel && isLive(status)) return 'panel';
  return status.state;
}

export function Island() {
  const { isMac, privacy } = usePlatform();
  const island = useRef<HTMLDivElement>(null);
  const barsRoot = useRef<HTMLSpanElement>(null);
  const shapeRef = useRef<Shape>(null);
  const bars = useRef<SoundBars>(null);

  const [settings, setSettings] = useState<Settings | null>(null);
  const [status, setStatus] = useState<Status>({ state: 'idle' });
  const [panel, setPanel] = useState(false);
  const [problem, setProblem] = useState<Explained | null>(null);
  const [note, setNote] = useState<Note>('listening');
  const [download, setDownload] = useState<Download | null>(null);
  const [slowStart, setSlowStart] = useState(false);
  const [startedAt, setStartedAt] = useState(0);
  const timers = useRef({ collapse: 0, fetching: 0 });
  const listening = useRef(false);

  useDrag('island');

  const fail = useCallback((error: unknown) => {
    setProblem(explain(error));
    setPanel(false);
  }, []);

  // The window is only as big as the island, so it never blocks clicks around it.
  useLayoutEffect(() => {
    const el = island.current;
    const root = barsRoot.current;
    if (!el || !root) return;
    const pad = num('--island-pad');
    let size: [number, number] = [0, 0];
    let settle = 0;
    const fit = ([w, h]: [number, number]) => {
      const want: [number, number] = [w + 2 * pad, h + 2 * pad];
      clearTimeout(settle);
      const room: [number, number] = [Math.max(size[0], want[0]), Math.max(size[1], want[1])];
      const apply = (s: [number, number]) => {
        size = s;
        commands.resizeIsland(s[0], s[1]).catch(fail);
      };
      apply(room);
      if (room[0] !== want[0] || room[1] !== want[1])
        settle = setTimeout(() => {
          apply(want);
        }, SETTLE);
    };
    shapeRef.current = shape(el, fit);
    bars.current = soundBars(root);
    return () => {
      clearTimeout(settle);
      shapeRef.current?.dispose();
      bars.current?.dispose();
      shapeRef.current = bars.current = null;
    };
  }, [fail]);

  useEffect(() => {
    const t = timers.current;
    return () => {
      clearTimeout(t.collapse);
      clearTimeout(t.fetching);
    };
  }, []);

  const view = viewOf(status, problem, panel);
  const live = isLive(status);
  const startText = slowStart ? 'Check the macOS prompt' : 'Starting';
  // A failed download is only a note: captions go on without that model.
  const downloading = download !== null && !download.error && !download.paused;
  const canHalt = status.state === 'preparing' && status.can_halt;
  const pair = settings ? `${short(settings.source_language)} to ${short(settings.target_language)}` : '';

  // Text changes within a view are followed by shape.ts itself.
  useLayoutEffect(() => {
    shapeRef.current?.go(view);
  }, [view]);

  const state = status.state;
  const mode = settings?.island_mode;
  useEffect(() => {
    if (!mode) return;
    const busy = problem !== null || state === 'preparing' || state === 'paused' || state === 'starting';
    const on = busy || mode === 'always' || (mode === 'hide_listening' && !live);
    commands.setVisible('island', on).catch(fail);
  }, [problem, state, live, mode, fail]);

  useEffect(() => {
    document.body.dataset.bars = settings?.sound_bars ? 'on' : 'off';
  }, [settings?.sound_bars]);

  // Capture blocks while macOS waits for an answer to its permission dialog.
  useEffect(() => {
    if (status.state !== 'starting' || !isMac) return;
    const hint = setTimeout(() => {
      setSlowStart(true);
    }, PROMPT_HINT);
    return () => {
      clearTimeout(hint);
    };
  }, [status, isMac]);

  const run: Run = (command) => () => {
    command().catch(fail);
  };

  function applyStatus(next: Status) {
    const nowLive = isLive(next);
    if (nowLive && !listening.current) {
      setStartedAt(Date.now());
      setNote('listening');
      // A failure of an earlier session is old news; a new one arrives as its own event.
      setDownload((last) => (last?.error ? null : last));
    }
    listening.current = nowLive;
    setStatus(next);
    setSlowStart(false);
    setPanel(false);
    if (!nowLive) bars.current?.reset();
    setProblem(next.state === 'error' ? explain(next.error) : null);
  }

  function onSession({ body }: SessionEvent) {
    if (body.type === 'level') {
      if (settings?.sound_bars) bars.current?.set(body.data.origin, body.data.level);
    } else if (body.type === 'silent') {
      setNote(body.data.silent ? 'silent' : 'listening');
    } else if (body.type === 'failed' && body.data.error.code === 'model_missing') {
      // A newly heard language fetches its model while captions go on. Each sentence reports it
      // again until the model is there, so a quiet while means it arrived. It is never an error.
      if (!live) return;
      setNote('fetching');
      clearTimeout(timers.current.fetching);
      timers.current.fetching = setTimeout(() => {
        setNote('listening');
      }, FETCH_QUIET);
    } else if (body.type === 'failed') {
      fail(body.data.error);
    }
  }

  useTauriEvents(
    {
      settings: setSettings,
      status: applyStatus,
      download: setDownload,
      session: onSession,
      edges: ([h, v]: [Edge, Edge]) => {
        document.body.dataset.h = h;
        document.body.dataset.v = v;
      },
    },
    () => {
      commands.current().then(([s, st]) => {
        setSettings(s);
        applyStatus(st);
      }, fail);
    },
  );

  const openPanel = () => {
    setPanel(true);
    clearTimeout(timers.current.collapse);
    timers.current.collapse = setTimeout(() => {
      setPanel(false);
    }, COLLAPSE);
  };
  const dismiss = () => {
    setProblem(null);
  };
  const openSettings = run(commands.showSettings);
  const openHistory = run(commands.showHistory);

  // The system's privacy page when it has one for this capture, otherwise Settings.
  const origin = problem?.origin;
  const allow = origin !== undefined && privacy.includes(origin);
  const act = run(() => (allow ? commands.openPrivacy(origin) : commands.showSettings()));

  const preparing = status.state === 'preparing' || status.state === 'paused';
  const progress = preparing ? clamp(status.progress, 0, 1) : 0;
  const model = preparing ? status.name : '';
  const downloaded = download ? clamp(download.progress, 0, 1) : 0;
  // Silence on macOS is usually a missing permission; elsewhere nothing asks, so it is the device.
  const notes: Record<Note, string> = {
    listening: 'Listening',
    silent: isMac ? 'No sound yet. Check permission.' : 'No sound yet. Check the output device.',
    fetching: 'Getting the model for this language',
  };
  // A note about the session itself, such as no sound yet, matters more than the speaker model.
  const showsDownload = download !== null && note === 'listening';
  const controlsDownload = showsDownload && !download.error;
  const panelNote = showsDownload ? downloadNote(download) : notes[note];

  // Every view has its content here, so a new status does not compile until it gets one.
  const contents: Record<View, { className?: string; width?: 'min' | 'exact'; body: ReactNode }> = {
    idle: {
      className: 'gap-1.5 pl-2',
      body: (
        <>
          <b className="mr-0.5">{pair}</b>
          <IconButton label="History" icon="history" onClick={openHistory} />
          <IconButton label="Settings" icon="settings" onClick={openSettings} />
          <IconButton label="Start" icon="start" main onClick={run(commands.start)} />
        </>
      ),
    },
    starting: { body: <span className="text-text-2">{startText}</span> },
    stopping: { body: <span className="text-text-2">Stopping</span> },
    listening: {
      body: (
        <button
          className="flex h-7 min-w-26 items-center gap-2 px-2"
          onClick={openPanel}
          aria-label="Open controls"
        >
          <span ref={barsRoot} className="bars" aria-hidden="true">
            <i />
            <i />
            <i />
          </span>
          {downloading && <Ring progress={downloaded} small />}
          <b>{pair}</b>
          {live && <Clock key={startedAt} since={startedAt} />}
        </button>
      ),
    },
    panel: {
      width: 'min',
      body: (
        <>
          <Text title={pair} detail={panelNote} amount={controlsDownload ? percent(downloaded) : undefined} />
          {controlsDownload && <DownloadControls target="speakers" paused={download.paused} run={run} />}
          <IconButton label="History" icon="history" onClick={openHistory} />
          <IconButton label="Settings" icon="settings" onClick={openSettings} />
          <IconButton label="Stop" icon="stop" main onClick={run(commands.stop)} />
        </>
      ),
    },
    preparing: {
      width: 'min',
      body: (
        <>
          <Ring progress={progress} />
          <Text title="Downloading model" detail={model} />
          {/* The island is a live region: a percent that moves every 1 % is not read out each time. */}
          <span className="font-semibold text-live tabular-nums" aria-live="off">
            {percent(progress)}
          </span>
          {canHalt && <DownloadControls target="start" paused={false} run={run} />}
        </>
      ),
    },
    paused: {
      width: 'min',
      body: (
        <>
          <Ring progress={progress} />
          <Text title="Download paused" detail={model} />
          <span className="font-semibold text-text-2 tabular-nums" aria-live="off">
            {percent(progress)}
          </span>
          <DownloadControls target="start" paused run={run} />
        </>
      ),
    },
    error: {
      width: 'exact',
      body: (
        <>
          <Text title={problem?.title ?? ''} detail={problem?.detail ?? ''} warn />
          <button className="btn main" onClick={act}>
            {allow ? 'Allow' : 'Settings'}
          </button>
          <IconButton label="Close" icon="close" onClick={dismiss} />
        </>
      ),
    },
  };

  // All contents stay in the DOM, so they cross-fade and can be measured.
  return (
    <div ref={island} className="island" role="status" aria-live="polite">
      {(Object.keys(contents) as View[]).map((name) => (
        <div
          key={name}
          data-s={name}
          className={`ic ${view === name ? 'on' : ''} ${contents[name].className ?? ''}`}
          style={widthStyle(name, contents[name].width)}
        >
          {contents[name].body}
        </div>
      ))}
    </div>
  );
}

function IconButton(props: { label: string; icon: IconName; main?: boolean; onClick: () => void }) {
  return (
    <button
      className={`btn icon ${props.main ? 'main' : ''}`}
      aria-label={props.label}
      title={props.label}
      onClick={props.onClick}
    >
      <Icon name={props.icon} />
    </button>
  );
}

/** Pause or Resume, and Cancel, for one download. */
function DownloadControls({ target, paused, run }: { target: DownloadTarget; paused: boolean; run: Run }) {
  return (
    <>
      {paused ? (
        <IconButton
          label="Resume download"
          icon="start"
          main
          onClick={run(() => commands.resumeDownload(target))}
        />
      ) : (
        <IconButton label="Pause download" icon="pause" onClick={run(() => commands.pauseDownload(target))} />
      )}
      <IconButton label="Cancel download" icon="close" onClick={run(() => commands.cancelDownload(target))} />
    </>
  );
}

function downloadNote(download: Download): string {
  if (download.error) return `No speaker labels: ${explain(download.error).detail}`;
  if (download.paused) return `${download.name} paused`;
  return `Getting ${download.name}`;
}

/** A wide view lays its content across the island; an exact width truncates long text instead of growing. */
function widthStyle(view: View, width?: 'min' | 'exact') {
  if (!width) return undefined;
  return width === 'min' ? { minWidth: innerWidth(view) } : { width: innerWidth(view) };
}

const percent = (progress: number) => `${Math.round(progress * 100)}%`;

function Text(props: { title: string; detail: string; amount?: string; warn?: boolean }) {
  const { title, detail, amount, warn = false } = props;
  return (
    <span className="min-w-0 flex-1 text-left leading-[1.3]">
      <b className={`block truncate ${warn ? 'text-warn' : ''}`}>{title}</b>
      <span
        className="block truncate text-[11px] text-text-2"
        title={amount ? `${detail} ${amount}` : detail}
      >
        {detail}
        {amount && <span aria-live="off"> {amount}</span>}
      </span>
    </span>
  );
}

const RADIUS = 13;
const RING = 2 * Math.PI * RADIUS;
function Ring({ progress, small = false }: { progress: number; small?: boolean }) {
  return (
    <svg
      className={`${small ? 'size-4' : 'size-6'} flex-none -rotate-90`}
      viewBox="0 0 32 32"
      aria-hidden="true"
    >
      <circle className="fill-none stroke-fill-3" strokeWidth={3.5} cx="16" cy="16" r={RADIUS} />
      <circle
        className="fill-none stroke-live [stroke-linecap:round]"
        strokeWidth={3.5}
        strokeDasharray={RING}
        strokeDashoffset={RING * (1 - progress)}
        cx="16"
        cy="16"
        r={RADIUS}
      />
    </svg>
  );
}
