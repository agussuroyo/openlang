import { useLayoutEffect, useRef } from 'react';
import { num } from '../shared/motion';
import { isLive } from '../shared/status';
import { commands } from '../shared/tauri';
import type { SessionEvent, Settings, Status } from '../shared/types';
import { useDrag } from '../shared/useDrag';
import { useTauriEvents } from '../shared/useTauriEvents';
import { Turn } from '../shared/Turn';
import { applyStyle } from './style';
import { subtitles, type Heard, type Subtitles } from './subtitles';
import { turn } from './turn';

const visible = (e: Element) => getComputedStyle(e).display !== 'none';
const gap = (e: Element) => parseFloat(getComputedStyle(e).rowGap);
const slot = (l: Element) =>
  num('--sub-lines') * parseFloat(getComputedStyle(l.firstElementChild ?? l).lineHeight);

// Children stacked with the element's gap between them.
function stacked(parent: Element, height: (child: Element) => number) {
  const children = [...parent.children].filter(visible);
  return gap(parent) * (children.length - 1) + children.reduce((sum, c) => sum + height(c), 0);
}

// The window is exactly as tall as the two-line slots of the turns on screen, so the text always fits and no empty space covers the screen.
function fitHeight(main: HTMLElement) {
  const page = getComputedStyle(document.body);
  const turns = stacked(main, (t) => stacked(t, slot));
  // The caption has no place to show a problem of its own.
  commands
    .fitCaption(Math.ceil(parseFloat(page.paddingTop) + parseFloat(page.paddingBottom) + turns))
    .catch(console.error);
}

// What the caption shows while Settings is open and nothing is heard.
const SAMPLE: Heard = { id: 'sample', origin: 'system', speaker: null, is_final: true };

export function Caption() {
  const main = useRef<HTMLElement>(null);
  const subtitle = useRef<Subtitles>(null);
  // `session` is the session whose words are on screen; `ended` the last one that stopped, whose late words
  // no longer show. Both are null until a session speaks.
  const state = useRef({
    live: false,
    previewing: false,
    shown: false,
    session: null as string | null,
    ended: null as string | null,
  });
  // A session's words may come before its status says it listens; they show from the first.
  const talking = () => state.current.live || state.current.session !== state.current.ended;

  useDrag('caption');

  useLayoutEffect(() => {
    const m = main.current;
    const [first, second] = m?.children ?? [];
    if (!m || !(first instanceof HTMLElement) || !(second instanceof HTMLElement)) return;
    const s = state.current;
    // The window itself goes away once its words faded out, so it never covers or blocks anything.
    const hide = () => {
      if (!m.classList.contains('quiet') || !s.shown) return;
      s.shown = false;
      commands.setVisible('caption', false).catch(console.error);
    };
    const show = (on: boolean) => {
      m.classList.toggle('quiet', !on);
      if (on && !s.shown) {
        s.shown = true;
        commands.setVisible('caption', true).catch(console.error);
      }
      // No fade runs when the words were already transparent, so no transitionend would come.
      // Reading the style starts the transition the class change asked for, if any.
      if (!on && getComputedStyle(m).opacity && m.getAnimations().length === 0) hide();
    };
    const faded = (e: TransitionEvent) => {
      if (e.target === m && e.propertyName === 'opacity') hide();
    };
    m.addEventListener('transitionend', faded);
    // Both turns move in one call; the window is fitted once after.
    let fitting = false;
    const refit = () => {
      if (fitting) return;
      fitting = true;
      queueMicrotask(() => {
        fitting = false;
        fitHeight(m);
      });
    };
    const turns = [turn(first, refit), turn(second, refit)] as const;
    const sub = subtitles(turns, (quiet) => {
      show(!quiet || (s.previewing && !talking()));
    });
    subtitle.current = sub;
    return () => {
      turns.forEach((t) => {
        t.stop();
      });
      sub.dispose();
      m.removeEventListener('transitionend', faded);
      subtitle.current = null;
    };
  }, []);

  function sample() {
    subtitle.current?.heard(SAMPLE, 'Original text');
    subtitle.current?.said(SAMPLE, 'Drag me anywhere on the screen.');
  }

  function applySettings(settings: Settings) {
    applyStyle(settings.subtitle);
    subtitle.current?.follow(settings.subtitle.show);
    if (main.current) fitHeight(main.current);
  }

  function applyStatus(status: Status) {
    const s = state.current;
    const live = isLive(status);
    if (live === s.live) return;
    s.live = live;
    if (live) {
      // Words that came first stay; otherwise the sample goes.
      if (s.session === s.ended) subtitle.current?.clear();
      return;
    }
    s.ended = s.session;
    subtitle.current?.clear();
    if (s.previewing) sample();
  }

  function onSession({ session, body }: SessionEvent) {
    const s = state.current;
    const sub = subtitle.current;
    if (!sub || session === s.ended) return;
    if (session !== s.session) {
      s.session = session;
      sub.clear();
    }
    if (body.type === 'transcript') sub.heard(body.data.segment, body.data.text);
    else if (body.type === 'translation') sub.said(body.data.segment, body.data.text, body.data.settled);
  }

  function onPreview(on: boolean) {
    const s = state.current;
    s.previewing = on;
    if (talking()) return;
    subtitle.current?.clear();
    if (on) sample();
  }

  useTauriEvents(
    { settings: applySettings, status: applyStatus, session: onSession, preview: onPreview },
    () => {
      commands.current().then(([settings, status]) => {
        applySettings(settings);
        applyStatus(status);
      }, console.error);
    },
  );

  return (
    <main ref={main} className="subtitle quiet subtitle-ink">
      <Turn />
      <Turn />
    </main>
  );
}
