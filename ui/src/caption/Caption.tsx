import { useLayoutEffect, useRef } from 'react';
import { num } from '../shared/motion';
import { isLive } from '../shared/status';
import { commands } from '../shared/tauri';
import type { SessionEvent, Settings, Status } from '../shared/types';
import { useDrag } from '../shared/useDrag';
import { useTauriEvents } from '../shared/useTauriEvents';
import { applyStyle } from './style';
import { subtitles, type Heard, type Subtitles } from './subtitles';
import { turn } from './turn';

const visible = (e: Element) => getComputedStyle(e).display !== 'none';
const gap = (e: Element) => parseFloat(getComputedStyle(e).rowGap);
const slot = (l: Element) => 2 * parseFloat(getComputedStyle(l.firstElementChild ?? l).lineHeight);

// Children stacked with the element's gap between them.
function stacked(parent: Element, height: (child: Element) => number) {
  const children = [...parent.children].filter(visible);
  return gap(parent) * (children.length - 1) + children.reduce((sum, c) => sum + height(c), 0);
}

// The window is exactly as tall as the two-line slots of the turns on screen, so the text always fits and no empty space covers the screen.
function fitHeight(main: HTMLElement) {
  const page = getComputedStyle(document.body);
  const turns = stacked(main, (t) => stacked(t, slot));
  void commands.fitCaption(Math.ceil(parseFloat(page.paddingTop) + parseFloat(page.paddingBottom) + turns));
}

// What the caption shows while Settings is open and nothing is heard.
const SAMPLE: Heard = { id: 'sample', origin: 'system', speaker: null, is_final: true };

function TurnSlots() {
  return (
    <div className="turn">
      <p className="original">
        <span />
      </p>
      <p className="translation">
        <span />
      </p>
    </div>
  );
}

export function Caption() {
  const main = useRef<HTMLElement>(null);
  const subtitle = useRef<Subtitles>(null);
  const state = useRef({ live: false, previewing: false, shown: false, hiding: 0 });

  useDrag('caption');

  useLayoutEffect(() => {
    const m = main.current;
    const [first, second] = m?.children ?? [];
    if (!m || !(first instanceof HTMLElement) || !(second instanceof HTMLElement)) return;
    const s = state.current;
    const hideAfter = num('--quiet-fade') + 20; // ms, once the fade of .quiet is over
    // The window itself goes away when there is nothing to read, so it never covers or blocks anything.
    const show = (on: boolean) => {
      clearTimeout(s.hiding);
      m.classList.toggle('quiet', !on);
      if (on && !s.shown) {
        s.shown = true;
        void commands.setVisible('caption', true);
      }
      if (!on && s.shown)
        s.hiding = setTimeout(() => {
          s.shown = false;
          void commands.setVisible('caption', false);
        }, hideAfter);
    };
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
      show(!quiet || (s.previewing && !s.live));
    });
    subtitle.current = sub;
    return () => {
      turns.forEach((t) => {
        t.stop();
      });
      sub.dispose();
      clearTimeout(s.hiding);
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
    subtitle.current?.clear();
    if (!live && s.previewing) sample();
  }

  function onSession({ body }: SessionEvent) {
    const sub = subtitle.current;
    if (!state.current.live || !sub) return;
    if (body.type === 'transcript') sub.heard(body.data.segment, body.data.text);
    else if (body.type === 'translation') sub.said(body.data.segment, body.data.text);
  }

  function onPreview(on: boolean) {
    const s = state.current;
    s.previewing = on;
    if (s.live) return;
    subtitle.current?.clear();
    if (on) sample();
  }

  useTauriEvents(
    { settings: applySettings, status: applyStatus, session: onSession, preview: onPreview },
    () => {
      void commands.current().then(([settings, status]) => {
        applySettings(settings);
        applyStatus(status);
      });
    },
  );

  return (
    <main ref={main} className="subtitle quiet subtitle-ink">
      <TurnSlots />
      <TurnSlots />
    </main>
  );
}
