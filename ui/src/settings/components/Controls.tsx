// Form controls. Each one is a real input, so keyboard and screen readers work without extra code.
import { useId, useRef, type InputHTMLAttributes } from 'react';
import type { Tone } from '../providers';
import { useNativeChange } from './useNativeChange';

const control = 'h-8 rounded-control bg-fill-2 px-2.5 text-sm placeholder:text-muted';

export function Select(props: {
  options: [string, string][];
  value: string;
  onChange: (value: string) => void;
  id?: string;
  wide?: boolean;
}) {
  return (
    <select
      id={props.id}
      value={props.value}
      onChange={(e) => {
        props.onChange(e.target.value);
      }}
      className={`${control} select ${props.wide ? 'h-9 w-full' : 'w-55 max-w-1/2 flex-none'}`}
    >
      {props.options.map(([value, text]) => (
        <option key={value} value={value}>
          {text}
        </option>
      ))}
    </select>
  );
}

/** The input stays real and focusable; the track is drawn next to it. */
export function Switch({ checked, onChange }: { checked: boolean; onChange: (on: boolean) => void }) {
  return (
    <span className="relative h-5.5 w-9.5 flex-none">
      <input
        type="checkbox"
        role="switch"
        checked={checked}
        onChange={(e) => {
          onChange(e.target.checked);
        }}
        className="peer absolute inset-0 m-0 cursor-pointer opacity-0"
      />
      <i className="pointer-events-none absolute inset-0 rounded-full bg-fill-3 transition-colors duration-200 ease-out peer-checked:bg-text peer-focus-visible:outline-2 peer-focus-visible:outline-offset-2 peer-focus-visible:outline-text after:absolute after:top-0.75 after:left-0.75 after:size-4 after:rounded-full after:bg-muted after:transition-transform after:duration-250 after:ease-out peer-checked:after:translate-x-4 peer-checked:after:bg-card" />
    </span>
  );
}

export function Segmented<T extends string>(props: {
  label: string;
  options: [T, string][];
  value: T;
  onChange: (value: T) => void;
}) {
  const name = useId();
  return (
    <div
      role="radiogroup"
      aria-label={props.label}
      className="grid auto-cols-fr grid-flow-col gap-0.5 rounded-[9px] bg-fill-2 p-0.5"
    >
      {props.options.map(([value, text]) => (
        <label key={value} className="relative cursor-pointer">
          <input
            type="radio"
            name={name}
            value={value}
            checked={value === props.value}
            onChange={() => {
              props.onChange(value);
            }}
            className="peer absolute opacity-0"
          />
          <span className="block h-7.5 rounded-[7px] text-center text-sm leading-7.5 font-medium text-muted transition-colors duration-200 peer-checked:bg-inverse peer-checked:text-on-inverse peer-focus-visible:outline-2 peer-focus-visible:outline-offset-1 peer-focus-visible:outline-text">
            {text}
          </span>
        </label>
      ))}
    </div>
  );
}

const tones: Record<Tone, string> = {
  ok: 'text-live before:bg-live',
  wait: 'text-text-2 before:bg-muted',
  bad: 'text-warn before:bg-warn',
};
/** A real status of an engine: ready, a download, a problem, or that it is online. */
export function Badge({ tone, children }: { tone: Tone; children: string }) {
  return (
    <span
      className={`inline-flex h-5.5 flex-none items-center gap-1.5 rounded-full bg-fill-2 px-2.25 text-xs font-medium whitespace-nowrap before:size-1.5 before:rounded-full ${tones[tone]}`}
    >
      {children}
    </span>
  );
}

/** A text field that commits on the native change event (Enter or leaving it), not on every key. */
export function CommitInput({
  onCommit,
  ...props
}: Omit<InputHTMLAttributes<HTMLInputElement>, 'onChange'> & { onCommit: (value: string) => void }) {
  const ref = useRef<HTMLInputElement>(null);
  useNativeChange(ref, (v) => {
    onCommit(v.trim());
  });
  return <input ref={ref} {...props} className={`${control} h-9 w-full`} />;
}
