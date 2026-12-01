// Settings and History share one window frame: on macOS the window buttons sit over the page.
import { useEffect } from 'react';
import './chrome.css';
import { usePlatform } from './platform';

/** Marks the page so the sidebar and the strip above the content make room for the window buttons. */
export function useBlendedChrome() {
  const { isMac } = usePlatform();
  useEffect(() => {
    if (isMac) document.documentElement.dataset.chrome = 'blend';
  }, [isMac]);
}
