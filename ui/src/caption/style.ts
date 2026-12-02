// Turns the saved subtitle style into the CSS variables and data attributes the caption reads.
import type { SubtitleStyle } from '../shared/types';

export function applyStyle(style: SubtitleStyle) {
  const root = document.documentElement.style;
  root.setProperty('--sub-size', `${style.text_size}px`);
  root.setProperty('--sub-color', style.color);
  if (style.font) root.setProperty('--sub-font', `"${style.font}"`);
  else root.removeProperty('--sub-font');
  document.body.dataset.show = style.show;
  document.body.dataset.backdrop = String(style.backdrop);
}
