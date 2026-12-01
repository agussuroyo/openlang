// A button that removes something asks once, in place: the first press shows Cancel and the real action.
import { useEffect, useRef, useState } from 'react';
import { Button } from './Button';

export function Confirm(props: {
  label: string;
  /** The words on the second press, saying exactly what goes. */
  confirm: string;
  onConfirm: () => Promise<unknown>;
  disabled?: boolean;
}) {
  const [asking, setAsking] = useState(false);
  const [busy, setBusy] = useState(false);
  const yes = useRef<HTMLButtonElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const asked = useRef(false);

  // Each button unmounts when asking flips, so focus moves to the one that takes its place.
  useEffect(() => {
    if (asking) yes.current?.focus();
    else if (asked.current) trigger.current?.focus();
    asked.current = asking;
  }, [asking]);

  if (!asking)
    return (
      <Button
        ref={trigger}
        tone="danger"
        disabled={props.disabled}
        onClick={() => {
          setAsking(true);
        }}
      >
        {props.label}
      </Button>
    );

  const run = () => {
    setBusy(true);
    void props.onConfirm().finally(() => {
      setBusy(false);
      setAsking(false);
    });
  };
  return (
    <span
      role="group"
      aria-label={props.label}
      className="flex flex-none gap-1.5"
      onKeyDown={(e) => {
        if (e.key === 'Escape') setAsking(false);
      }}
    >
      <Button
        disabled={busy}
        onClick={() => {
          setAsking(false);
        }}
      >
        Cancel
      </Button>
      <Button ref={yes} tone="danger" disabled={busy} onClick={run}>
        {props.confirm}
      </Button>
    </span>
  );
}
