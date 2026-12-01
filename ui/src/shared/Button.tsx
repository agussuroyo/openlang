// The plain push button of the windows that have them (Settings, History).
import type { ButtonHTMLAttributes, Ref } from 'react';

const base =
  'inline-flex h-8 flex-none items-center justify-center gap-1.5 rounded-control px-3 text-sm font-medium whitespace-nowrap transition-colors duration-150 ease-out active:translate-y-px disabled:cursor-not-allowed disabled:opacity-50';
const tones = {
  plain: 'bg-fill-2 text-text [@media(hover:hover)]:hover:enabled:bg-fill-3',
  danger: 'bg-fill-2 text-warn [@media(hover:hover)]:hover:enabled:bg-fill-3',
};

export function Button({
  tone = 'plain',
  className = '',
  ref,
  ...props
}: ButtonHTMLAttributes<HTMLButtonElement> & { tone?: keyof typeof tones; ref?: Ref<HTMLButtonElement> }) {
  return <button ref={ref} type="button" {...props} className={`${base} ${tones[tone]} ${className}`} />;
}
