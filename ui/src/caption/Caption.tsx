import { useLayoutEffect, useRef } from 'react';
import { commands } from '../shared/tauri';
import type { SessionEvent, Settings, Status } from '../shared/types';
import { useDrag } from '../shared/useDrag';
import { useTauriEvents } from '../shared/useTauriEvents';
import { newestLines } from './newestLines';
import { steady } from './steady';
import { applyStyle } from './style';
import { subtitles, type Subtitles } from './subtitles';

const HIDE_AFTER = 220; // ms, the fade of .quiet

// The window is exactly as tall as its two-line slots, so the text always fits and no empty space covers the screen.
function fitHeight(main: HTMLElement) {
  const lines = [...main.children].filter((l) => getComputedStyle(l).display !== 'none');
  const page = getComputedStyle(document.body);
  const slot = (l: Element) => 2 * parseFloat(getComputedStyle(l.firstElementChild ?? l).lineHeight);
  const height =
    parseFloat(page.paddingTop) +
    parseFloat(page.paddingBottom) +
    parseFloat(getComputedStyle(main).rowGap) * (lines.length - 1) +
    lines.reduce((sum, l) => sum + slot(l), 0);
  void commands.fitCaption(Math.ceil(height));
}

export function Caption() {
  const main = useRef<HTMLElement>(null);
  const original = useRef<HTMLSpanElement>(null);
  const translation = useRef<HTMLSpanElement>(null);
  const subtitle = useRef<Subtitles>(null);
  const state = useRef({ live: false, previewing: false, shown: false, hiding: 0 });

  useDrag('caption');

  useLayoutEffect(() => {
    const [m, o, t] = [main.current, original.current, translation.current];
    if (!m || !o || !t) return;
    const s = state.current;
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
        }, HIDE_AFTER);
    };
    const sub = subtitles({ original: steady(o), translation: steady(t) }, (quiet) => {
      show(!quiet || (s.previewing && !s.live));
    });
    subtitle.current = sub;
    const stops = [newestLines(o), newestLines(t)];
    return () => {
      stops.forEach((stop) => {
        stop();
      });
      sub.dispose();
      clearTimeout(s.hiding);
      subtitle.current = null;
    };
  }, []);

  function sample() {
    subtitle.current?.heard('sample', 'Original text', true);
    subtitle.current?.said('sample', 'Drag me anywhere on the screen.', true);
  }

  function applySettings(settings: Settings) {
    applyStyle(settings.subtitle);
    subtitle.current?.follow(settings.subtitle.show);
    if (main.current) fitHeight(main.current);
  }

  function applyStatus(status: Status) {
    const s = state.current;
    const live = status.state === 'listening';
    if (live === s.live) return;
    s.live = live;
    subtitle.current?.clear();
    if (!live && s.previewing) sample();
  }

  function onSession({ body }: SessionEvent) {
    const sub = subtitle.current;
    if (!state.current.live || !sub) return;
    if (body.type === 'transcript') {
      const { segment, text } = body.data;
      sub.heard(segment.id, segment.speaker?.kind === 'you' ? `You: ${text}` : text, segment.is_final);
    } else if (body.type === 'translation') {
      sub.said(body.data.segment.id, body.data.text, body.data.segment.is_final);
    }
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
    <main ref={main} className="subtitle quiet">
      <p className="original">
        <span ref={original} />
      </p>
      <p className="translation">
        <span ref={translation} />
      </p>
    </main>
  );
}
