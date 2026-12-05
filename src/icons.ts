/** 全应用共用的线性图标:24×24、圆头描边,预览/覆盖层/贴图/设置/历史同一套。 */

function svg(body: string): string {
  return `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${body}</svg>`;
}

export const icons = {
  rect: svg(`<rect x="4.5" y="6.2" width="15" height="11.6" rx="2.4"/>`),
  ellipse: svg(`<ellipse cx="12" cy="12" rx="7.4" ry="5.8"/>`),
  line: svg(
    `<path d="M6.2 17.6 17.8 6.4"/><circle cx="6.2" cy="17.6" r="1.45" fill="currentColor" stroke="none"/><circle cx="17.8" cy="6.4" r="1.45" fill="currentColor" stroke="none"/>`,
  ),
  arrow: svg(
    `<path d="M6 17.8 14.6 9.2"/><path d="M10.2 7.2h7.2v7.2" fill="none"/><path d="M17.4 7.2 14.6 9.2" fill="none"/>`,
  ),
  mosaic: svg(
    `<g fill="currentColor" stroke="none"><rect x="4.2" y="4.2" width="4.4" height="4.4" rx="0.8"/><rect x="9.8" y="4.2" width="4.4" height="4.4" rx="0.8" opacity="0.42"/><rect x="15.4" y="4.2" width="4.4" height="4.4" rx="0.8"/><rect x="4.2" y="9.8" width="4.4" height="4.4" rx="0.8" opacity="0.42"/><rect x="9.8" y="9.8" width="4.4" height="4.4" rx="0.8"/><rect x="15.4" y="9.8" width="4.4" height="4.4" rx="0.8" opacity="0.28"/><rect x="4.2" y="15.4" width="4.4" height="4.4" rx="0.8"/><rect x="9.8" y="15.4" width="4.4" height="4.4" rx="0.8" opacity="0.28"/><rect x="15.4" y="15.4" width="4.4" height="4.4" rx="0.8"/></g>`,
  ),
  blur: svg(
    `<circle cx="12" cy="12" r="8" fill="currentColor" stroke="none" opacity="0.16"/><circle cx="12" cy="12" r="5.2" fill="currentColor" stroke="none" opacity="0.34"/><circle cx="12" cy="12" r="2.3" fill="currentColor" stroke="none"/>`,
  ),
  highlighter: svg(
    `<path d="M8.2 3.8h5.4c.8 0 1.4.6 1.4 1.4V10H8.2z" fill="currentColor" stroke="none" opacity="0.38"/><path d="M7.4 10h8.4v2.4c0 .7-.6 1.3-1.3 1.3H8.7c-.7 0-1.3-.6-1.3-1.3z" fill="currentColor" stroke="none"/><path d="M8.4 13.7 6.6 20M15.6 13.7 17.4 20"/><path d="M6.6 20h10.8"/>`,
  ),
  pen: svg(
    `<path d="M14.2 4.6 19.4 9.8"/><path d="M13.2 5.6 18.4 10.8 8.6 20.6H3.4v-5.2z"/><path d="M11.8 7 17 12.2"/>`,
  ),
  number: svg(
    `<circle cx="12" cy="12" r="7.5"/><path d="M10.6 8.6 12.8 7.6v9.2"/>`,
  ),
  text: svg(`<path d="M5.8 7.1h12.4M12 7.1v10.4M8.6 17.5h6.8"/>`),
  spotlight: svg(
    `<circle cx="12" cy="12" r="4.6"/><path d="M12 3.4v2.6M12 18v2.6M3.4 12h2.6M18 12h2.6M5.9 5.9l1.85 1.85M16.25 16.25l1.85 1.85M18.1 5.9l-1.85 1.85M7.75 16.25 5.9 18.1"/>`,
  ),
  magnifier: svg(
    `<circle cx="10.6" cy="10.6" r="5.9"/><path d="M15 15 20 20"/><path d="M8.2 10.6h4.8M10.6 8.2v4.8"/>`,
  ),
  bubble: svg(
    `<path d="M4.6 6.4h14.8a1.4 1.4 0 0 1 1.4 1.4v8a1.4 1.4 0 0 1-1.4 1.4h-8.2L7 20.6v-3.4H4.6a1.4 1.4 0 0 1-1.4-1.4v-8a1.4 1.4 0 0 1 1.4-1.4Z"/>`,
  ),
  sticker: svg(
    `<path d="M4.6 5.4h14.8v8.2l-5.4 5.4H4.6z"/><path d="M19.4 13.6h-5.4v5.4"/><path d="M8.2 10.4h4.4"/>`,
  ),
  erase: svg(
    `<path d="M4.8 15.2 12.9 7a2 2 0 0 1 2.85 0l3.35 3.35a2 2 0 0 1 0 2.85l-6.9 6.9H8.4z"/><path d="M8.4 20.1h11.2"/>`,
  ),
  undo: svg(`<path d="M5.4 10.2h8.4a4.2 4.2 0 1 1 0 8.4h-1.6"/><path d="M5.4 10.2 8.8 6.8M5.4 10.2 8.8 13.6"/>`),
  redo: svg(`<path d="M18.6 10.2H10.2a4.2 4.2 0 1 0 0 8.4h1.6"/><path d="M18.6 10.2 15.2 6.8M18.6 10.2 15.2 13.6"/>`),
  style: svg(
    `<path d="M12 3.6a8.4 8.4 0 1 0 0 16.8c1.15 0 1.85-.85 1.85-1.8 0-1.35 1.2-1.85 2.75-1.85h1.4c1.2 0 2.0-1.0 2.0-2.55A8.4 8.4 0 0 0 12 3.6Z"/><circle cx="8.2" cy="10.4" r="1.15" fill="currentColor" stroke="none"/><circle cx="12.3" cy="7.8" r="1.15" fill="currentColor" stroke="none"/><circle cx="16.2" cy="11.2" r="1.15" fill="currentColor" stroke="none"/>`,
  ),
  copy: svg(
    `<rect x="8.4" y="8.4" width="10.2" height="10.2" rx="2"/><path d="M15.6 8.4V6.2A2.2 2.2 0 0 0 13.4 4H6.2A2.2 2.2 0 0 0 4 6.2v7.2A2.2 2.2 0 0 0 6.2 15.6H8.4"/>`,
  ),
  check: svg(`<path d="M5.2 12.4 9.6 16.8 18.8 7.2"/>`),
  save: svg(
    `<path d="M12 4.6v10.2"/><path d="M8.2 11.2 12 15.2 15.8 11.2"/><path d="M5.4 18.6h13.2"/>`,
  ),
  pin: svg(
    `<path d="M9.2 4h5.6l-.7 6.2 2.9 3.2v1.4H7v-1.4l2.9-3.2z"/><path d="M12 14.8V20"/>`,
  ),
  annotate: svg(
    `<path d="M13.1 5.6 18.4 10.9"/><path d="M4.4 19.6 6 14.6 16.6 4a2.05 2.05 0 0 1 2.9 2.9L8.9 17.5z"/>`,
  ),
  ocr: svg(
    `<rect x="6.2" y="4.4" width="11.6" height="15.2" rx="2"/><path d="M8.8 8.8h6.4M8.8 12.2h6.4M8.8 15.6h4.2"/>`,
  ),
  qr: svg(
    `<rect x="4.4" y="4.4" width="6.8" height="6.8" rx="1.2"/><rect x="12.8" y="4.4" width="6.8" height="6.8" rx="1.2"/><rect x="4.4" y="12.8" width="6.8" height="6.8" rx="1.2"/><g fill="currentColor" stroke="none"><rect x="6.9" y="6.9" width="1.8" height="1.8" rx="0.4"/><rect x="15.3" y="6.9" width="1.8" height="1.8" rx="0.4"/><rect x="6.9" y="15.3" width="1.8" height="1.8" rx="0.4"/><rect x="12.9" y="12.9" width="1.9" height="1.9" rx="0.4"/><rect x="16.5" y="12.9" width="1.9" height="1.9" rx="0.4"/><rect x="12.9" y="16.5" width="1.9" height="1.9" rx="0.4"/><rect x="17.3" y="17.3" width="1.9" height="1.9" rx="0.4"/></g>`,
  ),
  rotate: svg(
    `<path d="M19 11.2a7 7 0 1 1-2.1-5.1"/><path d="M19.2 3.6v4.8h-4.8"/>`,
  ),
  rotateLeft: svg(
    `<path d="M5 11.2a7 7 0 1 0 2.1-5.1"/><path d="M4.8 3.6v4.8h4.8"/>`,
  ),
  rotateRight: svg(
    `<path d="M19 11.2a7 7 0 1 1-2.1-5.1"/><path d="M19.2 3.6v4.8h-4.8"/>`,
  ),
  crop: svg(`<path d="M6.4 3.6v14h14"/><path d="M3.6 6.4h14v14"/>`),
  more: svg(`<circle cx="5.2" cy="12" r="1.45" fill="currentColor" stroke="none"/><circle cx="12" cy="12" r="1.45" fill="currentColor" stroke="none"/><circle cx="18.8" cy="12" r="1.45" fill="currentColor" stroke="none"/>`),
  chevronDown: svg(`<path d="M6.4 9.2 12 14.6 17.6 9.2"/>`),
  close: svg(`<path d="M6.6 6.6 17.4 17.4M17.4 6.6 6.6 17.4"/>`),
  search: svg(`<circle cx="10.8" cy="10.8" r="6.2"/><path d="M15.4 15.4 20 20"/>`),
  record: svg(`<circle cx="12" cy="12" r="8.2"/><circle cx="12" cy="12" r="3.6" fill="currentColor" stroke="none"/>`),
  star: svg(`<path d="M12 3.6 14.7 9.1 20.7 9.9 16.3 14.1 17.4 20.1 12 17.2 6.6 20.1 7.7 14.1 3.3 9.9 9.3 9.1Z"/>`),
  grid: svg(`<rect x="4" y="4" width="6.6" height="6.6" rx="1.4"/><rect x="13.4" y="4" width="6.6" height="6.6" rx="1.4"/><rect x="4" y="13.4" width="6.6" height="6.6" rx="1.4"/><rect x="13.4" y="13.4" width="6.6" height="6.6" rx="1.4"/>`),
  calendar: svg(`<rect x="4" y="5.6" width="16" height="14.4" rx="2.2"/><path d="M4 10h16M8.4 3.6v3.6M15.6 3.6v3.6"/>`),
  window: svg(`<rect x="3.8" y="5" width="16.4" height="14" rx="2.2"/><path d="M3.8 9.4h16.4"/>`),
  fullscreen: svg(`<path d="M4 8.8V6.2A2.2 2.2 0 0 1 6.2 4h2.6M15.2 4h2.6A2.2 2.2 0 0 1 20 6.2v2.6M20 15.2v2.6a2.2 2.2 0 0 1-2.2 2.2h-2.6M8.8 20H6.2A2.2 2.2 0 0 1 4 17.8v-2.6"/>`),
  long: svg(`<rect x="7" y="3.6" width="10" height="16.8" rx="2"/><path d="M10 8h4M10 12h4M10 16h4"/>`),
  region: svg(`<path d="M8.6 4H6.2A2.2 2.2 0 0 0 4 6.2v2.4M4 15.4v2.4A2.2 2.2 0 0 0 6.2 20h2.4M15.4 20h2.4a2.2 2.2 0 0 0 2.2-2.2v-2.4M20 8.6V6.2A2.2 2.2 0 0 0 17.8 4h-2.4"/><path d="M12 9v6M9 12h6"/>`),
  plus: svg(`<path d="M12 5.4v13.2M5.4 12h13.2"/>`),
  minus: svg(`<path d="M5.4 12h13.2"/>`),
  capture: svg(
    `<path d="M4 8.4V6.2A2.2 2.2 0 0 1 6.2 4h2.2M15.6 4h2.2A2.2 2.2 0 0 1 20 6.2v2.2M20 15.6v2.2a2.2 2.2 0 0 1-2.2 2.2h-2.2M8.4 20H6.2A2.2 2.2 0 0 1 4 17.8v-2.2"/><rect x="8.2" y="9.2" width="7.6" height="5.6" rx="1.2"/>`,
  ),
  folder: svg(
    `<path d="M3.8 7.2A2.2 2.2 0 0 1 6 5h3.4l2 2.2H18a2.2 2.2 0 0 1 2.2 2.2v7.4A2.2 2.2 0 0 1 18 19H6a2.2 2.2 0 0 1-2.2-2.2z"/>`,
  ),
  sliders: svg(
    `<path d="M4.6 7.4h8.6M17.4 7.4h2M4.6 16.6h2M10.8 16.6h8.6"/><circle cx="15.3" cy="7.4" r="2.1"/><circle cx="8.7" cy="16.6" r="2.1"/>`,
  ),
  info: svg(
    `<circle cx="12" cy="12" r="8.2"/><path d="M12 11v5.2"/><circle cx="12" cy="7.9" r="1" fill="currentColor" stroke="none"/>`,
  ),
  keyboard: svg(
    `<rect x="3.4" y="6.4" width="17.2" height="11.2" rx="2.2"/><path d="M7 10h.01M10.3 10h.01M13.7 10h.01M17 10h.01M8.4 14h7.2"/>`,
  ),
  tray: svg(
    `<rect x="3.6" y="4.6" width="16.8" height="11.6" rx="2"/><path d="M9 19.4h6M12 16.2v3.2"/><circle cx="16.6" cy="12.6" r="1" fill="currentColor" stroke="none"/>`,
  ),
  history: svg(
    `<path d="M4.4 12a7.6 7.6 0 1 0 2.2-5.4"/><path d="M4.2 4.6v3.6h3.6"/><path d="M12 8.2V12l2.6 1.8"/>`,
  ),
  file: svg(
    `<path d="M7 3.8h6.6l4.4 4.4v10a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2v-12.4a2 2 0 0 1 2-2Z"/><path d="M13.4 3.8v4.6H18M8.6 13h6.8M8.6 16.4h4.4"/>`,
  ),
  alert: svg(
    `<path d="M10.3 4.6 3.4 16.8A2 2 0 0 0 5.1 19.8h13.8a2 2 0 0 0 1.7-3L13.7 4.6a2 2 0 0 0-3.4 0Z"/><path d="M12 9.4v4.2"/><circle cx="12" cy="16.4" r="0.9" fill="currentColor" stroke="none"/>`,
  ),
  power: svg(`<path d="M12 3.8v7.4"/><path d="M7.4 6.6a7.2 7.2 0 1 0 9.2 0"/>`),
  beautify: svg(
    `<rect x="3.8" y="4.8" width="16.4" height="14.4" rx="3"/><rect x="7.4" y="8.2" width="9.2" height="7.6" rx="1.6"/>`,
  ),
  trash: svg(
    `<path d="M5.2 7.4h13.6"/><path d="M9.4 7.4V5.6A1.6 1.6 0 0 1 11 4h2a1.6 1.6 0 0 1 1.6 1.6v1.8"/><path d="M8 7.4 8.8 19.2A1.7 1.7 0 0 0 10.5 20.8h3a1.7 1.7 0 0 0 1.7-1.6L16 7.4"/><path d="M10.4 10.6v6.2M13.6 10.6v6.2"/>`,
  ),
} as const;

export type IconName = keyof typeof icons;
