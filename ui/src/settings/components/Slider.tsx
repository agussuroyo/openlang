// A range that shows its value while it moves and saves once it is let go.
import { useId, useRef } from 'react';
import { useNativeChange } from './useNativeChange';

export function Slider(props: {
  label: string;
  min: number;
  max: number;
  value: number;
  unit: string;
  onInput: (value: number) => void;
  onCommit: (value: number) => void;
}) {
  const id = useId();
  const ref = useRef<HTMLInputElement>(null);
  useNativeChange(ref, (v) => {
    props.onCommit(Number(v));
  });

  return (
    <>
      <div className="flex items-baseline justify-between">
        <label htmlFor={id} className="text-sm font-medium">
          {props.label}
        </label>
        <output htmlFor={id} className="text-sm text-muted tabular-nums">
          {props.value} {props.unit}
        </output>
      </div>
      <input
        ref={ref}
        id={id}
        type="range"
        min={props.min}
        max={props.max}
        step={1}
        value={props.value}
        onChange={(e) => {
          props.onInput(Number(e.target.value));
        }}
        className="range"
      />
    </>
  );
}
