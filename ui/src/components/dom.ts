/**
 * Minimal DOM construction helpers. All text goes through `textContent` —
 * device/log data is never interpreted as HTML.
 */

type Child = Node | string | number | null | undefined | false;

export interface Attrs {
  class?: string;
  title?: string;
  id?: string;
  role?: string;
  type?: string;
  tabIndex?: number;
  disabled?: boolean;
  dataset?: Record<string, string>;
  aria?: Record<string, string>;
  style?: Partial<CSSStyleDeclaration>;
  on?: { [K in keyof HTMLElementEventMap]?: (ev: HTMLElementEventMap[K]) => void };
  [attr: string]: unknown;
}

const RESERVED = new Set(["class", "dataset", "aria", "style", "on", "disabled", "tabIndex"]);

/** Create an element: `h("button", { class: "btn", on: { click } }, "Run")`. */
export function h<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  attrs: Attrs = {},
  ...children: Child[]
): HTMLElementTagNameMap[K] {
  const el = document.createElement(tag);
  if (attrs.class) el.className = attrs.class;
  if (attrs.disabled !== undefined && "disabled" in el) {
    (el as HTMLButtonElement).disabled = attrs.disabled;
  }
  if (attrs.tabIndex !== undefined) el.tabIndex = attrs.tabIndex;
  if (attrs.dataset) for (const [k, v] of Object.entries(attrs.dataset)) el.dataset[k] = v;
  if (attrs.aria) for (const [k, v] of Object.entries(attrs.aria)) el.setAttribute(`aria-${k}`, v);
  if (attrs.style) Object.assign(el.style, attrs.style);
  if (attrs.on) {
    for (const [name, fn] of Object.entries(attrs.on)) {
      if (fn) el.addEventListener(name, fn as EventListener);
    }
  }
  for (const [k, v] of Object.entries(attrs)) {
    if (RESERVED.has(k) || v === undefined || v === null || v === false) continue;
    el.setAttribute(k, v === true ? "" : String(v));
  }
  append(el, ...children);
  return el;
}

/** Append children, skipping falsy ones. */
export function append(el: Element, ...children: Child[]): void {
  for (const c of children) {
    if (c === null || c === undefined || c === false) continue;
    el.append(typeof c === "number" ? String(c) : c);
  }
}

/** Set text only when it changed (avoids layout churn on every frame). */
export function setText(el: Element, text: string): void {
  if (el.textContent !== text) el.textContent = text;
}

/** Toggle a list of classes. */
export function toggleClasses(el: Element, classes: string, on: boolean): void {
  for (const c of classes.split(/\s+/).filter(Boolean)) el.classList.toggle(c, on);
}

/** Inline SVG icon from a path list (Fluent-style 20px glyphs). */
export function icon(paths: string, size = 16, cls = ""): SVGSVGElement {
  const NS = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(NS, "svg");
  svg.setAttribute("viewBox", "0 0 20 20");
  svg.setAttribute("width", String(size));
  svg.setAttribute("height", String(size));
  svg.setAttribute("fill", "currentColor");
  svg.setAttribute("aria-hidden", "true");
  if (cls) svg.setAttribute("class", cls);
  for (const d of paths.split("|")) {
    const p = document.createElementNS(NS, "path");
    p.setAttribute("d", d);
    svg.append(p);
  }
  return svg;
}

/** Icon path data (20×20 viewBox). */
export const ICONS = {
  bolt: "M11.3 1.5 3.6 11.1c-.3.4 0 1 .5 1h4.6l-1.3 5.8c-.1.6.6 1 1 .5l7.7-9.6c.3-.4 0-1-.5-1h-4.6l1.3-5.8c.1-.6-.6-1-1-.5Z",
  rebuild: "M10 3a7 7 0 0 1 6.3 4H14a.75.75 0 0 0 0 1.5h4a.75.75 0 0 0 .75-.75v-4a.75.75 0 0 0-1.5 0v2A8.5 8.5 0 0 0 1.5 10a.75.75 0 0 0 1.5 0A7 7 0 0 1 10 3Zm7.75 6.25A.75.75 0 0 0 17 10a7 7 0 0 1-13.3 3H6a.75.75 0 0 0 0-1.5H2a.75.75 0 0 0-.75.75v4a.75.75 0 0 0 1.5 0v-2A8.5 8.5 0 0 0 18.5 10a.75.75 0 0 0-.75-.75Z",
  play: "M6 4.2v11.6c0 .8.9 1.3 1.5.8l8.8-5.8c.6-.4.6-1.2 0-1.6L7.5 3.4C6.9 3 6 3.4 6 4.2Z",
  stop: "M5.5 4h9c.8 0 1.5.7 1.5 1.5v9c0 .8-.7 1.5-1.5 1.5h-9c-.8 0-1.5-.7-1.5-1.5v-9C4 4.7 4.7 4 5.5 4Z",
  pause: "M5.5 3.5h2c.6 0 1 .4 1 1v11c0 .6-.4 1-1 1h-2c-.6 0-1-.4-1-1v-11c0-.6.4-1 1-1Zm7 0h2c.6 0 1 .4 1 1v11c0 .6-.4 1-1 1h-2c-.6 0-1-.4-1-1v-11c0-.6.4-1 1-1Z",
  search: "M8.5 2a6.5 6.5 0 0 1 5.2 10.4l4 4a.75.75 0 1 1-1.1 1.1l-4-4A6.5 6.5 0 1 1 8.5 2Zm0 1.5a5 5 0 1 0 0 10 5 5 0 0 0 0-10Z",
  trash: "M8 2h4a1 1 0 0 1 1 1v1h3.25a.75.75 0 0 1 0 1.5h-.8l-.8 10.6A2 2 0 0 1 12.7 18H7.3a2 2 0 0 1-2-1.9L4.6 5.5h-.85a.75.75 0 0 1 0-1.5H7V3a1 1 0 0 1 1-1Zm-1.9 3.5.7 10.5c0 .3.3.5.5.5h5.4c.3 0 .5-.2.5-.5l.7-10.5H6.1Z",
  download: "M10 2.5a.75.75 0 0 1 .75.75v8.4l2.7-2.7a.75.75 0 1 1 1.1 1.1l-4 4a.75.75 0 0 1-1.1 0l-4-4a.75.75 0 0 1 1.1-1.1l2.7 2.7V3.25A.75.75 0 0 1 10 2.5ZM3.75 15a.75.75 0 0 0 0 1.5h12.5a.75.75 0 0 0 0-1.5H3.75Z",
  home: "M9.4 2.3a1 1 0 0 1 1.2 0l6.5 5.2c.3.2.4.5.4.8v8.2c0 .8-.7 1.5-1.5 1.5H12a.5.5 0 0 1-.5-.5v-4.5h-3v4.5a.5.5 0 0 1-.5.5H4c-.8 0-1.5-.7-1.5-1.5V8.3c0-.3.1-.6.4-.8l6.5-5.2Z",
  lock: "M10 2a4 4 0 0 0-4 4v2h-.5A1.5 1.5 0 0 0 4 9.5v7A1.5 1.5 0 0 0 5.5 18h9a1.5 1.5 0 0 0 1.5-1.5v-7A1.5 1.5 0 0 0 14.5 8H14V6a4 4 0 0 0-4-4Zm2.5 6h-5V6a2.5 2.5 0 0 1 5 0v2Z",
  volUp: "M10.5 3.3v13.4c0 .6-.7 1-1.2.6L5.6 14H3.5A1.5 1.5 0 0 1 2 12.5v-5A1.5 1.5 0 0 1 3.5 6h2.1l3.7-3.3c.5-.4 1.2 0 1.2.6Zm4.7 1.3a.75.75 0 0 1 1.05.1 8.2 8.2 0 0 1 0 10.6.75.75 0 1 1-1.15-.95 6.7 6.7 0 0 0 0-8.7.75.75 0 0 1 .1-1.05Zm-2.1 2.4a.75.75 0 0 1 1.05.15 4.7 4.7 0 0 1 0 5.7.75.75 0 1 1-1.2-.9 3.2 3.2 0 0 0 0-3.9.75.75 0 0 1 .15-1.05Z",
  volDown: "M10.5 3.3v13.4c0 .6-.7 1-1.2.6L5.6 14H3.5A1.5 1.5 0 0 1 2 12.5v-5A1.5 1.5 0 0 1 3.5 6h2.1l3.7-3.3c.5-.4 1.2 0 1.2.6Zm3 6a.75.75 0 0 1 .75-.75h3.5a.75.75 0 0 1 0 1.5h-3.5a.75.75 0 0 1-.75-.75Z",
  rotate: "M10 2.5a7.5 7.5 0 0 1 7.3 5.8.75.75 0 0 1-1.46.34A6 6 0 0 0 5.1 6.5H7a.75.75 0 0 1 0 1.5H3.25a.75.75 0 0 1-.75-.75V3.5a.75.75 0 0 1 1.5 0v1.7A7.5 7.5 0 0 1 10 2.5Zm-6.84 8.86a.75.75 0 0 1 .9.56A6 6 0 0 0 14.9 13.5H13a.75.75 0 0 1 0-1.5h3.75c.41 0 .75.34.75.75v3.75a.75.75 0 0 1-1.5 0v-1.7A7.5 7.5 0 0 1 2.6 12.26a.75.75 0 0 1 .56-.9Z",
  phone: "M6.5 1.5h7c1.1 0 2 .9 2 2v13c0 1.1-.9 2-2 2h-7c-1.1 0-2-.9-2-2v-13c0-1.1.9-2 2-2Zm2 13.5a.75.75 0 0 0 0 1.5h3a.75.75 0 0 0 0-1.5h-3Z",
  usb: "M10 1.5c.2 0 .4.1.5.2l2 2.5a.6.6 0 0 1-.5 1h-1.25v7.1l2.5-1.6V8.5h-.5a.5.5 0 0 1-.5-.5V6a.5.5 0 0 1 .5-.5h2a.5.5 0 0 1 .5.5v2a.5.5 0 0 1-.5.5h-.5V11c0 .3-.1.5-.3.6l-3.2 2.1v.9a2 2 0 1 1-1.5 0V12l-3.2-2.1A.75.75 0 0 1 5.5 9.3V7.9a1.5 1.5 0 1 1 1.5 0v1l2.25 1.5V5.2H8a.6.6 0 0 1-.5-1l2-2.5c.1-.1.3-.2.5-.2Z",
  server: "M4 2.5h12A1.5 1.5 0 0 1 17.5 4v4A1.5 1.5 0 0 1 16 9.5H4A1.5 1.5 0 0 1 2.5 8V4A1.5 1.5 0 0 1 4 2.5Zm0 8h12a1.5 1.5 0 0 1 1.5 1.5v4a1.5 1.5 0 0 1-1.5 1.5H4A1.5 1.5 0 0 1 2.5 16v-4A1.5 1.5 0 0 1 4 10.5ZM5.5 5a1 1 0 1 0 0 2 1 1 0 0 0 0-2Zm0 8a1 1 0 1 0 0 2 1 1 0 0 0 0-2Z",
  wave: "M7 3a.75.75 0 0 1 .75.75v12.5a.75.75 0 0 1-1.5 0V3.75A.75.75 0 0 1 7 3Zm6 2a.75.75 0 0 1 .75.75v8.5a.75.75 0 0 1-1.5 0v-8.5A.75.75 0 0 1 13 5ZM10 6.5a.75.75 0 0 1 .75.75v5.5a.75.75 0 0 1-1.5 0v-5.5A.75.75 0 0 1 10 6.5Zm-6 1a.75.75 0 0 1 .75.75v3.5a.75.75 0 0 1-1.5 0v-3.5A.75.75 0 0 1 4 7.5Zm12 0a.75.75 0 0 1 .75.75v3.5a.75.75 0 0 1-1.5 0v-3.5A.75.75 0 0 1 16 7.5Z",
  terminal: "M3.5 3h13A1.5 1.5 0 0 1 18 4.5v11a1.5 1.5 0 0 1-1.5 1.5h-13A1.5 1.5 0 0 1 2 15.5v-11A1.5 1.5 0 0 1 3.5 3Zm2.03 4.47a.75.75 0 0 0-1.06 1.06L6.44 10.5l-1.97 1.97a.75.75 0 1 0 1.06 1.06l2.5-2.5a.75.75 0 0 0 0-1.06l-2.5-2.5ZM9.75 12a.75.75 0 0 0 0 1.5h4.5a.75.75 0 0 0 0-1.5h-4.5Z",
  stethoscope: "M4.5 2.5a.75.75 0 0 1 0 1.5H4v3.5a3 3 0 0 0 6 0V4h-.5a.75.75 0 0 1 0-1.5h1.25c.41 0 .75.34.75.75V7.5a4.5 4.5 0 0 1-3.75 4.44v.81a3.5 3.5 0 0 0 7 0v-1.36a2 2 0 1 1 1.5 0v1.36a5 5 0 0 1-10 0v-.81A4.5 4.5 0 0 1 2.5 7.5V3.25c0-.41.34-.75.75-.75H4.5Z",
  settings: "M10 6.5a3.5 3.5 0 1 0 0 7 3.5 3.5 0 0 0 0-7ZM8 10a2 2 0 1 1 4 0 2 2 0 0 1-4 0Zm.3-7.6A1 1 0 0 1 9.3 1.5h1.4a1 1 0 0 1 1 .9l.2 1.5c.5.2 1 .5 1.4.8l1.4-.6a1 1 0 0 1 1.2.4l.7 1.2a1 1 0 0 1-.2 1.3l-1.2.9a5.6 5.6 0 0 1 0 1.6l1.2.9c.4.3.5.9.2 1.3l-.7 1.2a1 1 0 0 1-1.2.4l-1.4-.6c-.4.3-.9.6-1.4.8l-.2 1.5a1 1 0 0 1-1 .9H9.3a1 1 0 0 1-1-.9l-.2-1.5a5.5 5.5 0 0 1-1.4-.8l-1.4.6a1 1 0 0 1-1.2-.4l-.7-1.2a1 1 0 0 1 .2-1.3l1.2-.9a5.6 5.6 0 0 1 0-1.6l-1.2-.9a1 1 0 0 1-.2-1.3l.7-1.2a1 1 0 0 1 1.2-.4l1.4.6c.4-.3.9-.6 1.4-.8l.2-1.5Z",
  close: "M4.4 4.4a.75.75 0 0 1 1.06 0L10 8.94l4.54-4.54a.75.75 0 1 1 1.06 1.06L11.06 10l4.54 4.54a.75.75 0 1 1-1.06 1.06L10 11.06 5.46 15.6a.75.75 0 0 1-1.06-1.06L8.94 10 4.4 5.46a.75.75 0 0 1 0-1.06Z",
  check: "M16.3 5.2a.75.75 0 0 1 0 1.06l-8 8a.75.75 0 0 1-1.06 0l-3.5-3.5a.75.75 0 1 1 1.06-1.06l2.97 2.97 7.47-7.47a.75.75 0 0 1 1.06 0Z",
  warning: "M8.7 2.8a1.5 1.5 0 0 1 2.6 0l6.3 11.4a1.5 1.5 0 0 1-1.3 2.3H3.7a1.5 1.5 0 0 1-1.3-2.3L8.7 2.8ZM10 7a.75.75 0 0 0-.75.75v3.5a.75.75 0 0 0 1.5 0v-3.5A.75.75 0 0 0 10 7Zm0 6.5a.9.9 0 1 0 0 1.8.9.9 0 0 0 0-1.8Z",
  info: "M10 2a8 8 0 1 1 0 16 8 8 0 0 1 0-16Zm0 6.5a.75.75 0 0 0-.75.75v4.5a.75.75 0 0 0 1.5 0v-4.5A.75.75 0 0 0 10 8.5Zm0-3a.9.9 0 1 0 0 1.8.9.9 0 0 0 0-1.8Z",
  error: "M10 2a8 8 0 1 1 0 16 8 8 0 0 1 0-16ZM7.53 6.47a.75.75 0 0 0-1.06 1.06L8.94 10l-2.47 2.47a.75.75 0 1 0 1.06 1.06L10 11.06l2.47 2.47a.75.75 0 1 0 1.06-1.06L11.06 10l2.47-2.47a.75.75 0 0 0-1.06-1.06L10 8.94 7.53 6.47Z",
  package: "M9.3 1.7a1.5 1.5 0 0 1 1.4 0l6 3.2c.5.3.8.8.8 1.3v7.6c0 .5-.3 1-.8 1.3l-6 3.2a1.5 1.5 0 0 1-1.4 0l-6-3.2a1.5 1.5 0 0 1-.8-1.3V6.2c0-.5.3-1 .8-1.3l6-3.2ZM4 6.9v6.9l5.25 2.8V9.7L4 6.9Zm6.75 9.7L16 13.8V6.9l-5.25 2.8v6.9ZM10 3.1 4.9 5.8 10 8.5l5.1-2.7L10 3.1Z",
  arrowDown: "M10 3a.75.75 0 0 1 .75.75v10.7l3.97-3.97a.75.75 0 1 1 1.06 1.06l-5.25 5.25a.75.75 0 0 1-1.06 0l-5.25-5.25a.75.75 0 1 1 1.06-1.06l3.97 3.97V3.75A.75.75 0 0 1 10 3Z",
} as const;
