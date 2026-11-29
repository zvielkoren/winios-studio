/** Windows 11-style toast notifications (bottom-right stack). */

import type { NotificationLevel } from "../types";
import { h, icon, ICONS } from "./dom";

const LEVEL_ICON: Record<NotificationLevel, string> = {
  info: ICONS.info,
  success: ICONS.check,
  warning: ICONS.warning,
  error: ICONS.error,
};

const LEVEL_TONE: Record<NotificationLevel, string> = {
  info: "tone-busy",
  success: "tone-ok",
  warning: "tone-warn",
  error: "tone-error",
};

const MAX_TOASTS = 5;

/** Optional button shown on a toast. */
export interface ToastAction {
  label: string;
  run: () => void;
}

interface LiveToast {
  el: HTMLElement;
  count: HTMLElement;
  n: number;
  /** Re-arm the auto-dismiss timer. */
  touch: () => void;
}

export class Toasts {
  readonly el: HTMLDivElement;
  /** Identical toasts still on screen are grouped (×N) instead of stacked. */
  private live = new Map<string, LiveToast>();

  constructor() {
    this.el = h("div", {
      class: "pointer-events-none fixed right-4 bottom-10 z-50 flex flex-col items-end gap-2",
      role: "region",
      aria: { live: "polite", label: "Notifications" },
    });
  }

  show(level: NotificationLevel, title: string, message: string, timeoutMs?: number, action?: ToastAction): void {
    const key = `${level}|${title}|${message}`;
    const existing = this.live.get(key);
    if (existing && existing.el.isConnected && !existing.el.classList.contains("leaving")) {
      existing.n += 1;
      existing.count.textContent = `×${existing.n}`;
      existing.count.hidden = false;
      existing.touch();
      return;
    }
    const count = h("span", { class: "ml-1.5 rounded bg-white/10 px-1 text-[10px] font-normal text-fg-2" });
    count.hidden = true;

    const close = h(
      "button",
      { class: "btn btn-ghost btn-sm btn-icon -mr-1 -mt-1 h-6 w-6 shrink-0", title: "Dismiss", aria: { label: "Dismiss" } },
      icon(ICONS.close, 12),
    );
    const toast = h(
      "div",
      { class: "toast", role: level === "error" ? "alert" : "status" },
      h("div", { class: `mt-0.5 shrink-0 ${LEVEL_TONE[level]}` }, icon(LEVEL_ICON[level], 18)),
      h(
        "div",
        { class: "min-w-0 flex-1" },
        h("div", { class: "font-semibold text-fg" }, title, count),
        message ? h("div", { class: "mt-0.5 text-[12px] leading-snug text-fg-2 break-words" }, message) : null,
        action ? h("button", { class: "btn btn-sm mt-2", on: { click: () => { action.run(); dismiss(); } } }, action.label) : null,
      ),
      close,
    );
    const dismiss = () => {
      if (toast.classList.contains("leaving")) return;
      toast.classList.add("leaving");
      if (this.live.get(key)?.el === toast) this.live.delete(key);
      setTimeout(() => toast.remove(), 170);
    };
    close.addEventListener("click", dismiss);
    this.el.append(toast);
    while (this.el.children.length > MAX_TOASTS) this.el.firstElementChild?.remove();
    const ttl = timeoutMs ?? (level === "error" ? 9000 : level === "warning" ? 7000 : 4500);
    let timer = setTimeout(dismiss, ttl);
    const touch = () => {
      clearTimeout(timer);
      timer = setTimeout(dismiss, ttl);
    };
    this.live.set(key, { el: toast, count, n: 1, touch });
    toast.addEventListener("mouseenter", () => clearTimeout(timer));
    toast.addEventListener("mouseleave", () => {
      timer = setTimeout(dismiss, 2500);
    });
  }
}
