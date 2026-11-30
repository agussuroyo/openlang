// Turns the saved subtitle style into CSS. A new style field only needs one line here.
import type { SubtitleStyle } from '../shared/types';

const variables: { [K in keyof SubtitleStyle]?: (v: SubtitleStyle[K]) => [string, string | null] } = {
  text_size: (size) => ['--sub-size', `${size}px`],
  color: (color) => ['--sub-color', color],
  font: (font) => ['--sub-font', font && `"${font}"`],
};

export function applyStyle(style: SubtitleStyle) {
  const root = document.documentElement.style;
  for (const [field, toCss] of Object.entries(variables) as [
    keyof SubtitleStyle,
    (v: unknown) => [string, string | null],
  ][]) {
    const [name, value] = toCss(style[field]);
    if (value) root.setProperty(name, value);
    else root.removeProperty(name);
  }
  document.body.dataset.show = style.show;
  document.body.dataset.backdrop = String(style.backdrop);
}
