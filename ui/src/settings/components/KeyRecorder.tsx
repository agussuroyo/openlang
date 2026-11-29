// Shows a shortcut; press it, then type the new keys. Escape or leaving keeps the old one.
import { useState, type KeyboardEvent } from 'react';
import { usePlatform } from '../../shared/platform';

const MODIFIER = /^(Control|Shift|Alt|Meta|OS)/;

export function KeyRecorder({ value, onChange }: { value: string; onChange: (shortcut: string) => void }) {
  const { keyCaps } = usePlatform();
  const [recording, setRecording] = useState(false);
  const caps = keyCaps(value);

  const keyDown = (e: KeyboardEvent) => {
    if (!recording) return;
    e.preventDefault();
    if (e.key === 'Escape') {
      setRecording(false);
      return;
    }
    if (MODIFIER.test(e.code)) return;
    const mods = [e.ctrlKey && 'Ctrl', e.altKey && 'Alt', e.shiftKey && 'Shift', e.metaKey && 'Super'];
    setRecording(false);
    onChange([...mods.filter(Boolean), e.code].join('+'));
  };

  return (
    <button
      type="button"
      aria-label={`${caps.join(' ')}, press to change`}
      onClick={() => {
        setRecording(true);
      }}
      onBlur={() => {
        setRecording(false);
      }}
      onKeyDown={keyDown}
      className="-m-1 flex flex-none gap-1 rounded-[9px] p-1 focus-visible:outline-offset-0"
    >
      {recording ? (
        <span className="text-[13px] text-muted">Type the new keys</span>
      ) : (
        caps.map((k, i) => (
          <kbd
            key={i}
            className="h-6 min-w-6 rounded-md bg-fill-2 px-1.5 text-center font-sans text-xs leading-6 font-medium"
          >
            {k}
          </kbd>
        ))
      )}
    </button>
  );
}
