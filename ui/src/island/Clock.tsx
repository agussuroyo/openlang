import { useEffect, useState } from 'react';

const format = (ms: number) => {
  const s = Math.floor(ms / 1000);
  return `${String(Math.floor(s / 60)).padStart(2, '0')}:${String(s % 60).padStart(2, '0')}`;
};

/** Time since listening began. Only this element renders each second. */
export function Clock({ since }: { since: number }) {
  const [now, setNow] = useState(since);
  useEffect(() => {
    const tick = setInterval(() => {
      setNow(Date.now());
    }, 1000);
    return () => {
      clearInterval(tick);
    };
  }, [since]);
  return (
    <span className="ml-auto pl-0.5 font-semibold text-live tabular-nums">
      {format(Math.max(0, now - since))}
    </span>
  );
}
