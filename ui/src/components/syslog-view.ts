/**
 * SYS-LOG terminal: virtualized fixed-row-height list (only visible rows are
 * in the DOM), regex search with highlighting, level chips, severity/keyword
 * colors, pause + auto-pause on scroll-up, clear and export.
 */

import { compileSearch, formatLogTime, highlightSegments, rowTone, type CompiledSearch } from "../lib/log-filter";
import { formatCount } from "../lib/format";
import { LOG_LEVELS, type ExportFormat, type LogLevel, type SyslogEntry } from "../types";
import type { AppContext } from "./context";
import { h, icon, ICONS, setText } from "./dom";

const ROW_H = 20;
const OVERSCAN = 8;

const LEVEL_SHORT: Record<LogLevel, string> = {
  debug: "Debug",
  info: "Info",
  notice: "Notice",
  warning: "Warn",
  error: "Error",
  fault: "Fault",
};

const LEVEL_CHIP_TONE: Record<LogLevel, string> = {
  debug: "",
  info: "",
  notice: "",
  warning: "tone-warn",
  error: "tone-error",
  fault: "tone-error",
};

export class SyslogView {
  readonly el: HTMLElement;
  private readonly ctx: AppContext;
  private readonly viewport: HTMLDivElement;
  private readonly spacer: HTMLDivElement;
  private readonly rowsLayer: HTMLDivElement;
  private readonly pool: HTMLDivElement[] = [];
  private readonly search: HTMLInputElement;
  private readonly searchError: HTMLElement;
  private readonly counts: HTMLElement;
  private readonly pauseBtn: HTMLButtonElement;
  private readonly newBadge: HTMLButtonElement;
  private readonly streamBtn: HTMLButtonElement;
  private readonly chips = new Map<LogLevel, HTMLButtonElement>();
  private levels = new Set<LogLevel>(LOG_LEVELS);
  private compiled: CompiledSearch = { regex: null, error: null, source: "" };
  private paused = false;
  private pendingWhilePaused = 0;
  private dirty = true;
  private programmaticScroll = false;
  private streaming = false;
  private lastRange = { start: -1, end: -1, version: -1 };
  private version = 0;
  private searchTimer: ReturnType<typeof setTimeout> | null = null;

  constructor(ctx: AppContext) {
    this.ctx = ctx;
    this.spacer = h("div", { class: "pointer-events-none w-px" });
    this.rowsLayer = h("div", { class: "absolute inset-x-0 top-0" });
    this.viewport = h(
      "div",
      {
        class: "relative min-h-0 flex-1 overflow-y-auto overflow-x-hidden outline-none",
        tabIndex: 0,
        role: "log",
        aria: { label: "Device syslog", live: "off" },
      },
      this.spacer,
      this.rowsLayer,
    );

    this.search = h("input", {
      class: "input h-7 w-full pl-7 font-mono text-[12px]",
      type: "search",
      placeholder: "Regex search  (Ctrl+F)",
      spellcheck: "false",
      aria: { label: "Search syslog (regular expression)" },
    });
    this.searchError = h("span", {
      class: "pointer-events-none absolute top-1/2 right-2 hidden -translate-y-1/2 rounded bg-err/15 px-1.5 text-[10px] font-semibold text-err",
    });
    this.counts = h("span", { class: "font-mono text-[11px] text-fg-3 tabular-nums" });
    this.pauseBtn = h("button", { class: "btn btn-sm", title: "Pause / resume autoscroll (Space)" });
    this.streamBtn = h("button", { class: "btn btn-sm", title: "Start / stop the idevicesyslog stream" });
    this.newBadge = h(
      "button",
      {
        class: "btn btn-sm btn-accent absolute bottom-3 left-1/2 hidden -translate-x-1/2 shadow-lg",
        on: { click: () => this.setPaused(false) },
      },
      icon(ICONS.arrowDown, 12),
      h("span", {}),
    );

    const chipsRow = h("div", { class: "flex items-center gap-1" });
    for (const level of LOG_LEVELS) {
      const chip = h(
        "button",
        {
          class: `chip ${LEVEL_CHIP_TONE[level]}`,
          aria: { pressed: "true" },
          title: `Show ${level} entries (Alt+click to show only ${level})`,
          on: {
            click: (e: MouseEvent) => this.toggleLevel(level, e.altKey),
          },
        },
        LEVEL_SHORT[level],
      );
      this.chips.set(level, chip);
      chipsRow.append(chip);
    }

    const exportMenu = h(
      "div",
      { class: "flex items-center" },
      h(
        "button",
        { class: "btn btn-sm rounded-r-none", title: "Export visible entries as .log", on: { click: () => void this.exportLogs("log") } },
        icon(ICONS.download, 12),
        ".log",
      ),
      h(
        "button",
        { class: "btn btn-sm -ml-px rounded-l-none", title: "Export visible entries as .json", on: { click: () => void this.exportLogs("json") } },
        ".json",
      ),
    );

    this.el = h(
      "section",
      { class: "surface flex min-h-0 flex-col", aria: { label: "System log" } },
      h(
        "header",
        { class: "flex flex-wrap items-center gap-2 border-b border-stroke px-3 py-2" },
        h("div", { class: "panel-title mr-1" }, icon(ICONS.terminal, 14), "SYS-LOG"),
        h(
          "div",
          { class: "relative min-w-[180px] flex-1" },
          h("span", { class: "pointer-events-none absolute top-1/2 left-2 -translate-y-1/2 text-fg-3" }, icon(ICONS.search, 12)),
          this.search,
          this.searchError,
        ),
        chipsRow,
        this.counts,
        this.streamBtn,
        this.pauseBtn,
        h("button", { class: "btn btn-sm btn-icon", title: "Clear", aria: { label: "Clear log" }, on: { click: () => this.clear() } }, icon(ICONS.trash, 12)),
        exportMenu,
      ),
      h("div", { class: "relative flex min-h-0 flex-1 flex-col bg-black/25" }, this.viewport, this.newBadge),
    );

    this.search.addEventListener("input", () => {
      if (this.searchTimer) clearTimeout(this.searchTimer);
      this.searchTimer = setTimeout(() => this.applySearch(), 120);
    });
    this.search.addEventListener("keydown", (e) => {
      if (e.key === "Escape") {
        this.search.value = "";
        this.applySearch();
        this.viewport.focus();
      }
    });
    this.pauseBtn.addEventListener("click", () => this.setPaused(!this.paused));
    this.streamBtn.addEventListener("click", () => void this.toggleStream());
    this.viewport.addEventListener("scroll", () => this.onScroll(), { passive: true });
    this.viewport.addEventListener("keydown", (e) => {
      if (e.key === " " && !e.ctrlKey && !e.altKey) {
        e.preventDefault();
        this.setPaused(!this.paused);
      } else if (e.key === "End") {
        this.setPaused(false);
      }
    });
    new ResizeObserver(() => {
      this.dirty = true;
    }).observe(this.viewport);

    this.updatePauseButton();
    this.updateStreamButton();
    const loop = () => {
      this.render();
      requestAnimationFrame(loop);
    };
    requestAnimationFrame(loop);
  }

  /** New entries arrived (already appended to the store). */
  onAppended(visible: number): void {
    if (visible === 0 && !this.dirty) {
      this.version++;
      return;
    }
    this.version++;
    if (this.paused) this.pendingWhilePaused += visible;
    this.dirty = true;
  }

  focusSearch(): void {
    this.search.focus();
    this.search.select();
  }

  setStreaming(on: boolean): void {
    this.streaming = on;
    this.updateStreamButton();
  }

  private async toggleStream(): Promise<void> {
    const ctx = this.ctx;
    if (this.streaming) {
      const ok = await ctx.run("Stop syslog", () => ctx.backend.invoke("stop_syslog", {}));
      if (ok !== undefined) this.setStreaming(false);
    } else {
      const process = ctx.config?.telemetry.processFilter ?? null;
      const udid = ctx.store.get().device.udid;
      const ok = await ctx.run("Start syslog", () =>
        ctx.backend.invoke("start_syslog", { filter: { process, pattern: null, minLevel: null }, udid }),
      );
      if (ok !== undefined) this.setStreaming(true);
    }
  }

  private updateStreamButton(): void {
    this.streamBtn.replaceChildren(
      icon(this.streaming ? ICONS.stop : ICONS.play, 12),
      this.streaming ? "Stop stream" : "Start stream",
    );
    this.streamBtn.classList.toggle("btn-accent", !this.streaming);
  }

  private toggleLevel(level: LogLevel, solo: boolean): void {
    if (solo) {
      this.levels = new Set([level]);
    } else if (this.levels.has(level)) {
      this.levels.delete(level);
    } else {
      this.levels.add(level);
    }
    for (const [l, chip] of this.chips) chip.setAttribute("aria-pressed", String(this.levels.has(l)));
    this.applyFilter();
  }

  private applySearch(): void {
    this.compiled = compileSearch(this.search.value);
    const invalid = this.compiled.error !== null;
    this.search.classList.toggle("invalid", invalid);
    this.searchError.classList.toggle("hidden", !invalid);
    setText(this.searchError, invalid ? "invalid regex" : "");
    this.search.title = this.compiled.error ?? "";
    this.applyFilter();
  }

  private applyFilter(): void {
    // An invalid pattern keeps the previous view rather than hiding everything.
    if (this.compiled.error !== null) return;
    this.ctx.logs.setFilter({ levels: new Set(this.levels), search: this.compiled.regex });
    this.version++;
    this.dirty = true;
    if (!this.paused) this.scrollToBottom();
  }

  private setPaused(paused: boolean): void {
    this.paused = paused;
    if (!paused) {
      this.pendingWhilePaused = 0;
      this.scrollToBottom();
    }
    this.updatePauseButton();
    this.dirty = true;
  }

  private updatePauseButton(): void {
    this.pauseBtn.replaceChildren(icon(this.paused ? ICONS.play : ICONS.pause, 12), this.paused ? "Resume" : "Pause");
    this.pauseBtn.classList.toggle("tone-warn", this.paused);
  }

  private clear(): void {
    this.ctx.logs.clear();
    this.pendingWhilePaused = 0;
    this.version++;
    this.dirty = true;
  }

  private async exportLogs(format: ExportFormat): Promise<void> {
    const ctx = this.ctx;
    const path = await ctx.run("Export", () => ctx.backend.pickExportPath(format));
    if (!path) return;
    // When nothing is filtered the backend exports its own buffer (avoids
    // shipping 50k entries over IPC); otherwise send exactly what is visible.
    const entries: SyslogEntry[] | null = ctx.logs.isFiltered() ? ctx.logs.visibleEntries() : null;
    const summary = await ctx.run("Export", () => ctx.backend.invoke("export_logs", { path, format, entries }));
    if (summary) {
      ctx.toasts.show("success", "Syslog exported", `${summary.count.toLocaleString()} entries → ${summary.path}`);
    }
  }

  private onScroll(): void {
    if (this.programmaticScroll) {
      this.programmaticScroll = false;
      return;
    }
    const v = this.viewport;
    const atBottom = v.scrollTop + v.clientHeight >= v.scrollHeight - ROW_H * 1.5;
    if (!atBottom && !this.paused) this.setPaused(true);
    else if (atBottom && this.paused) this.setPaused(false);
    this.dirty = true;
  }

  private scrollToBottom(): void {
    const v = this.viewport;
    const target = Math.max(0, this.ctx.logs.visibleCount * ROW_H - v.clientHeight);
    if (Math.abs(v.scrollTop - target) > 1) {
      this.programmaticScroll = true;
      v.scrollTop = target;
    }
  }

  private render(): void {
    if (!this.dirty) return;
    this.dirty = false;
    const logs = this.ctx.logs;
    const total = logs.visibleCount;
    this.spacer.style.height = `${total * ROW_H}px`;
    if (!this.paused) this.scrollToBottom();

    const v = this.viewport;
    const start = Math.max(0, Math.floor(v.scrollTop / ROW_H) - OVERSCAN);
    const end = Math.min(total, Math.ceil((v.scrollTop + v.clientHeight) / ROW_H) + OVERSCAN);
    if (start !== this.lastRange.start || end !== this.lastRange.end || this.version !== this.lastRange.version) {
      this.lastRange = { start, end, version: this.version };
      this.renderRows(start, end);
    }

    setText(
      this.counts,
      logs.isFiltered()
        ? `${formatCount(total)} / ${formatCount(logs.size)}`
        : `${formatCount(logs.size)} lines`,
    );
    const showNew = this.paused && this.pendingWhilePaused > 0;
    this.newBadge.classList.toggle("hidden", !showNew);
    if (showNew) {
      const label = this.newBadge.lastElementChild;
      if (label) setText(label, `${formatCount(this.pendingWhilePaused)} new lines`);
    }
  }

  private renderRows(start: number, end: number): void {
    const count = end - start;
    while (this.pool.length < count) {
      const row = h("div", { class: "log-row" });
      this.pool.push(row);
      this.rowsLayer.append(row);
    }
    const regex = this.compiled.regex;
    for (let i = 0; i < this.pool.length; i++) {
      const row = this.pool[i];
      if (!row) continue;
      const entry = i < count ? this.ctx.logs.visibleAt(start + i) : undefined;
      if (!entry) {
        row.style.display = "none";
        continue;
      }
      row.style.display = "";
      row.style.transform = `translateY(${(start + i) * ROW_H}px)`;
      const key = `${entry.seq}|${entry.timestamp}`;
      if (row.dataset.key === key && row.dataset.q === this.compiled.source) continue;
      row.dataset.key = key;
      row.dataset.q = this.compiled.source;
      row.className = `log-row tone-${rowTone(entry)}`;
      this.fillRow(row, entry, regex);
    }
  }

  private fillRow(row: HTMLDivElement, e: SyslogEntry, regex: RegExp | null): void {
    const frag = document.createDocumentFragment();
    frag.append(h("span", { class: "t" }, `${formatLogTime(e.timestamp)} `));
    frag.append(h("span", { class: "lv" }, `<${LEVEL_SHORT[e.level]}>`));
    const proc = e.subsystem ? `${e.process}(${e.subsystem})` : e.process;
    frag.append(h("span", { class: "p" }, `${proc}${e.pid !== null ? `[${e.pid}]` : ""}: `));
    for (const seg of highlightSegments(e.message, regex)) {
      if (seg.kind === "plain") frag.append(seg.text);
      else frag.append(h("span", { class: `seg-${seg.kind}` }, seg.text));
    }
    row.replaceChildren(frag);
    row.title = `${e.timestamp} ${e.deviceName}\n${e.message}`;
  }
}
