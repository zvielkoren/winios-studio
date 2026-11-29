/**
 * Right column: build actions + stepper, Docker-OSX card, audio metrics card
 * and the Doctor / Settings entry points.
 */

import {
  BUILD_STAGE_LABEL,
  BUILD_STAGE_TITLE,
  VM_PHASE_LABEL,
  formatBytes,
  formatDuration,
  formatPercent,
  vmTone,
} from "../lib/format";
import { STEPPER_STAGES, buildActive, stepStatus, type StudioState } from "../lib/reducer";
import { formatDb } from "../lib/scale";
import type { BuildConfiguration, BuildKind } from "../types";
import type { AppContext } from "./context";
import { h, icon, ICONS, setText } from "./dom";

export interface ActionsCallbacks {
  openDoctor(): void;
  openSettings(): void;
  openSetup(): void;
  thresholdDb(): number;
}

export class ActionsPanel {
  readonly el: HTMLElement;
  private readonly ctx: AppContext;
  private readonly cb: ActionsCallbacks;
  private readonly hotReloadBtn: HTMLButtonElement;
  private readonly hotRestartBtn: HTMLButtonElement;
  private readonly rebuildBtn: HTMLButtonElement;
  private readonly deployIpaBtn: HTMLButtonElement;
  private readonly steps = new Map<string, HTMLElement>();
  private readonly stageLabel: HTMLElement;
  private readonly buildMessage: HTMLElement;
  private readonly buildElapsed: HTMLElement;
  private readonly progress: HTMLElement;
  private readonly progressFill: HTMLElement;
  private readonly buildLog: HTMLElement;
  private readonly vmBadge: HTMLElement;
  private readonly vmMessage: HTMLElement;
  private readonly vmStart: HTMLButtonElement;
  private readonly vmStop: HTMLButtonElement;
  private readonly cpuValue: HTMLElement;
  private readonly spark: HTMLCanvasElement;
  private readonly ramValue: HTMLElement;
  private readonly ramFill: HTMLElement;
  private readonly vmExtra: HTMLElement;
  private readonly metrics: Record<string, HTMLElement> = {};
  private readonly counters: HTMLElement;
  private hotBusy = false;
  private rebuildBusy = false;
  private vmBusy = false;

  constructor(ctx: AppContext, cb: ActionsCallbacks) {
    this.ctx = ctx;
    this.cb = cb;

    // --- Build card -----------------------------------------------------------
    this.hotReloadBtn = h(
      "button",
      { class: "btn btn-accent h-10 flex-1 text-[14px]", title: "Flutter hot reload (Ctrl+R)", on: { click: () => void this.hotReload() } },
      icon(ICONS.bolt, 16),
      "Hot Reload",
      h("span", { class: "kbd ml-1 border-white/25 text-white/70" }, "Ctrl+R"),
    );
    this.hotRestartBtn = h(
      "button",
      { class: "btn h-10 btn-icon w-10", title: "Hot restart", aria: { label: "Hot restart" }, on: { click: () => void this.hotRestart() } },
      icon(ICONS.rebuild, 16),
    );
    this.rebuildBtn = h(
      "button",
      { class: "btn h-10 w-full text-[14px]", title: "Build, sign and deploy (Ctrl+Shift+B)", on: { click: () => void this.rebuildAndDeploy() } },
      icon(ICONS.package, 16),
      "Full Rebuild & Deploy",
      h("span", { class: "kbd ml-1" }, "Ctrl+Shift+B"),
    );
    this.deployIpaBtn = h(
      "button",
      { class: "btn btn-sm", title: "Install an existing .ipa", on: { click: () => void this.deployIpa() } },
      icon(ICONS.download, 12),
      "Deploy .ipa…",
    );

    const kindSel = select<BuildKind>(
      [
        ["flutter", "Flutter"],
        ["xcode", "Xcode"],
      ],
      ctx.buildRequest.kind,
      (v) => (ctx.buildRequest = { ...ctx.buildRequest, kind: v }),
      "Toolchain",
    );
    const confSel = select<BuildConfiguration>(
      [
        ["debug", "Debug"],
        ["profile", "Profile"],
        ["release", "Release"],
      ],
      ctx.buildRequest.configuration,
      (v) => (ctx.buildRequest = { ...ctx.buildRequest, configuration: v }),
      "Configuration",
    );
    const clean = h("input", { type: "checkbox", class: "accent-accent", aria: { label: "Clean build" } });
    clean.checked = ctx.buildRequest.clean;
    clean.addEventListener("change", () => (ctx.buildRequest = { ...ctx.buildRequest, clean: clean.checked }));

    const stepper = h("div", { class: "relative flex items-start" });
    stepper.append(h("div", { class: "absolute top-[5px] right-[6%] left-[6%] h-px bg-layer-3" }));
    for (const stage of STEPPER_STAGES) {
      const step = h("div", { class: "step relative", title: BUILD_STAGE_TITLE[stage] }, h("span", { class: "dot" }), BUILD_STAGE_LABEL[stage]);
      this.steps.set(stage, step);
      stepper.append(step);
    }
    this.stageLabel = h("span", { class: "font-semibold" }, "Idle");
    this.buildElapsed = h("span", { class: "font-mono text-[11px] text-fg-3 tabular-nums" });
    this.buildMessage = h("div", { class: "truncate text-[11px] text-fg-3" }, "No build has run in this session");
    this.progressFill = h("div", { class: "progress-fill", style: { width: "0%" } });
    this.progress = h("div", { class: "progress-track" }, this.progressFill);
    this.buildLog = h("div", {
      class: "hidden max-h-28 overflow-y-auto rounded-md bg-black/30 p-2 font-mono text-[11px] leading-[16px] text-fg-3 select-text",
    });
    const logToggle = h("button", { class: "btn btn-sm btn-ghost", on: { click: () => this.buildLog.classList.toggle("hidden") } }, icon(ICONS.terminal, 12), "Console");

    const buildCard = h(
      "div",
      { class: "card flex flex-col gap-3" },
      h("div", { class: "flex items-center gap-2" }, this.hotReloadBtn, this.hotRestartBtn),
      this.rebuildBtn,
      h(
        "div",
        { class: "flex items-center gap-2 text-[12px] text-fg-2" },
        kindSel,
        confSel,
        h("label", { class: "flex items-center gap-1.5" }, clean, "Clean"),
      ),
      h("div", { class: "pt-1" }, stepper),
      h("div", { class: "flex items-center gap-2 text-[12px]" }, this.stageLabel, h("div", { class: "flex-1" }), this.buildElapsed),
      this.progress,
      this.buildMessage,
      h("div", { class: "flex items-center justify-between" }, logToggle, this.deployIpaBtn),
      this.buildLog,
    );

    // --- VM card --------------------------------------------------------------
    this.vmBadge = h("span", { class: "badge tone-idle" }, "Stopped");
    this.vmMessage = h("div", { class: "truncate text-[11px] text-fg-3" }, "");
    this.vmStart = h("button", { class: "btn btn-sm", on: { click: () => void this.vm("start") } }, icon(ICONS.play, 12), "Start");
    this.vmStop = h("button", { class: "btn btn-sm", on: { click: () => void this.vm("stop") } }, icon(ICONS.stop, 12), "Stop");
    this.cpuValue = h("span", { class: "metric-value text-[15px]" }, "—");
    this.spark = h("canvas", { class: "h-8 w-full" });
    this.ramValue = h("span", { class: "font-mono text-[11px] text-fg-2 tabular-nums" }, "—");
    this.ramFill = h("div", { class: "progress-fill", style: { width: "0%", background: "var(--color-audio)" } });
    this.vmExtra = h("div", { class: "flex justify-between font-mono text-[10px] text-fg-3" });

    const vmCard = h(
      "div",
      { class: "card flex flex-col gap-2.5" },
      h(
        "div",
        { class: "flex items-center gap-2" },
        h("div", { class: "panel-title" }, icon(ICONS.server, 14), "Docker-OSX"),
        h("div", { class: "flex-1" }),
        this.vmBadge,
      ),
      this.vmMessage,
      h(
        "div",
        { class: "flex items-end gap-3" },
        h("div", { class: "flex w-16 flex-col" }, h("span", { class: "metric-label" }, "CPU"), this.cpuValue),
        h("div", { class: "min-w-0 flex-1" }, this.spark),
      ),
      h(
        "div",
        { class: "flex flex-col gap-1" },
        h("div", { class: "flex justify-between" }, h("span", { class: "metric-label" }, "Memory"), this.ramValue),
        h("div", { class: "progress-track h-1.5" }, this.ramFill),
      ),
      this.vmExtra,
      h("div", { class: "flex gap-2" }, this.vmStart, this.vmStop),
    );

    // --- Audio metrics card ---------------------------------------------------
    const metric = (key: string, label: string, tone = "") => {
      const v = h("span", { class: `metric-value text-[15px] ${tone}` }, "—");
      this.metrics[key] = v;
      return h("div", { class: "flex flex-col rounded-md bg-black/20 px-2.5 py-2" }, h("span", { class: "metric-label" }, label), v);
    };
    this.counters = h("div", { class: "flex flex-wrap gap-1.5" });
    const audioCard = h(
      "div",
      { class: "card flex flex-col gap-2.5" },
      h("div", { class: "panel-title" }, icon(ICONS.wave, 14), "Audio Metrics"),
      h(
        "div",
        { class: "grid grid-cols-2 gap-2" },
        metric("peak", "Peak"),
        metric("rms", "RMS"),
        metric("floor", "Noise floor", "text-audio"),
        metric("threshold", "Threshold", "text-warn"),
        metric("transients", "Transients", "text-transient"),
        metric("max", "Max peak"),
      ),
      this.counters,
    );

    const toolsCard = h(
      "div",
      { class: "flex flex-wrap gap-2" },
      h("button", { class: "btn btn-accent w-full", on: { click: () => cb.openSetup() } }, icon(ICONS.bolt, 14), "Guided setup"),
      h("button", { class: "btn flex-1", on: { click: () => cb.openDoctor() } }, icon(ICONS.stethoscope, 14), "Doctor & Setup"),
      h("button", { class: "btn flex-1", on: { click: () => cb.openSettings() } }, icon(ICONS.settings, 14), "Settings"),
    );

    this.el = h(
      "aside",
      { class: "surface flex min-h-0 flex-col gap-3 overflow-y-auto p-3", aria: { label: "Actions and metrics" } },
      h("div", { class: "panel-title px-1" }, icon(ICONS.bolt, 14), "Actions"),
      buildCard,
      vmCard,
      audioCard,
      toolsCard,
    );

    ctx.store.subscribe((s, prev) => this.render(s, prev));
    setInterval(() => this.tickElapsed(), 500);
  }

  // -- actions ---------------------------------------------------------------

  async hotReload(): Promise<void> {
    if (this.hotBusy) return;
    this.hotBusy = true;
    this.refreshButtons();
    await this.ctx.run("Hot reload", () => this.ctx.backend.invoke("hot_reload", {}));
    this.hotBusy = false;
    this.refreshButtons();
  }

  private async hotRestart(): Promise<void> {
    if (this.hotBusy) return;
    this.hotBusy = true;
    this.refreshButtons();
    await this.ctx.run("Hot restart", () => this.ctx.backend.invoke("hot_restart", {}));
    this.hotBusy = false;
    this.refreshButtons();
  }

  async rebuildAndDeploy(): Promise<void> {
    if (this.rebuildBusy || buildActive(this.ctx.store.get().build)) return;
    this.rebuildBusy = true;
    this.refreshButtons();
    const ctx = this.ctx;
    const udid = ctx.store.get().device.udid;
    const report = await ctx.run("Rebuild & deploy", () =>
      ctx.backend.invoke("full_rebuild_and_deploy", { request: ctx.buildRequest, udid }),
    );
    if (report) {
      ctx.toasts.show(
        "success",
        "Deployed",
        `${report.bundleId ?? "App"} ${report.launched ? "installed and launched" : "installed"} in ${formatDuration(report.durationMs)}`,
      );
    }
    this.rebuildBusy = false;
    this.refreshButtons();
  }

  private async deployIpa(): Promise<void> {
    const ctx = this.ctx;
    const path = await ctx.run("Pick .ipa", () => ctx.backend.pickIpa());
    if (!path) return;
    const udid = ctx.store.get().device.udid;
    const ok = await ctx.run("Deploy", () => ctx.backend.invoke("deploy_ipa", { path, udid }));
    if (ok !== undefined && !ctx.backend.isMock) ctx.toasts.show("success", "Deployed", path);
  }

  private async vm(action: "start" | "stop"): Promise<void> {
    if (this.vmBusy) return;
    this.vmBusy = true;
    this.refreshButtons();
    const ctx = this.ctx;
    const state = await ctx.run(action === "start" ? "Start VM" : "Stop VM", () =>
      ctx.backend.invoke(action === "start" ? "vm_start" : "vm_stop", {}),
    );
    if (state) ctx.store.update((s) => ({ ...s, vm: state }));
    this.vmBusy = false;
    this.refreshButtons();
  }

  // -- rendering -------------------------------------------------------------

  private refreshButtons(): void {
    const s = this.ctx.store.get();
    const building = buildActive(s.build) || this.rebuildBusy;
    this.hotReloadBtn.disabled = this.hotBusy;
    this.hotRestartBtn.disabled = this.hotBusy;
    this.rebuildBtn.disabled = building;
    this.deployIpaBtn.disabled = building;
    const phase = s.vm.phase;
    const transitional = phase === "starting" || phase === "booting" || phase === "stopping" || phase === "downloading";
    this.vmStart.disabled = this.vmBusy || transitional || phase === "running";
    this.vmStop.disabled = this.vmBusy || transitional || phase === "stopped" || phase === "notInstalled";
  }

  private tickElapsed(): void {
    const b = this.ctx.store.get().build;
    if (b.startedAt === null) {
      setText(this.buildElapsed, "");
      return;
    }
    setText(this.buildElapsed, formatDuration((b.finishedAt ?? Date.now()) - b.startedAt));
  }

  private render(s: StudioState, prev: StudioState): void {
    const first = s === prev;
    if (first || s.build !== prev.build) this.renderBuild(s);
    if (first || s.vm !== prev.vm || s.vmTelemetry !== prev.vmTelemetry || s.cpuHistory !== prev.cpuHistory) this.renderVm(s);
    if (first || s.audio !== prev.audio) this.renderAudio(s);
    if (first || s.signMessage !== prev.signMessage || s.deployMessage !== prev.deployMessage) {
      if (buildActive(s.build)) {
        const extra = s.build.stage === "signing" ? s.signMessage : s.build.stage === "deploying" ? s.deployMessage?.message : null;
        if (extra) setText(this.buildMessage, extra);
      }
    }
    this.refreshButtons();
  }

  private renderBuild(s: StudioState): void {
    const b = s.build;
    for (const [stage, el] of this.steps) {
      const st = stepStatus(b, stage as (typeof STEPPER_STAGES)[number]);
      el.className = `step relative ${st}`;
    }
    const label = b.stage ? BUILD_STAGE_TITLE[b.stage] : "Idle";
    setText(this.stageLabel, label);
    this.stageLabel.className = `font-semibold ${b.stage === "failed" ? "text-err" : b.stage === "completed" ? "text-ok" : ""}`;
    setText(this.buildMessage, b.message || (b.stage ? "" : "No build has run in this session"));
    const active = buildActive(b);
    const indeterminate = active && b.percent === null;
    this.progress.classList.toggle("progress-indeterminate", indeterminate);
    const overall = overallPercent(b.stage, b.percent);
    this.progressFill.style.width = `${overall}%`;
    this.progressFill.style.background = b.stage === "failed" ? "var(--color-err)" : b.stage === "completed" ? "var(--color-ok)" : "";
    // Console.
    const lines = b.log.slice(-200);
    this.buildLog.replaceChildren(
      ...lines.map((l) => h("div", { class: l.isStderr ? "text-warn" : "" }, l.line)),
    );
    this.buildLog.scrollTop = this.buildLog.scrollHeight;
  }

  private renderVm(s: StudioState): void {
    this.vmBadge.className = `badge tone-${vmTone(s.vm.phase)}`;
    setText(this.vmBadge, VM_PHASE_LABEL[s.vm.phase]);
    setText(this.vmMessage, s.vm.message ?? (s.vm.phase === "notInstalled" ? "Open Guided setup to create the macOS VM" : ""));
    const t = s.vmTelemetry;
    const live = s.vm.phase === "running" && t !== null;
    setText(this.cpuValue, live && t ? formatPercent(t.cpuPercent, 0) : "—");
    setText(this.ramValue, live && t ? `${formatBytes(t.memUsedBytes)} / ${formatBytes(t.memLimitBytes)}` : "—");
    const ratio = live && t && t.memLimitBytes > 0 ? Math.min(1, t.memUsedBytes / t.memLimitBytes) : 0;
    this.ramFill.style.width = `${(ratio * 100).toFixed(1)}%`;
    this.ramFill.style.background = ratio > 0.9 ? "var(--color-err)" : ratio > 0.75 ? "var(--color-warn)" : "var(--color-audio)";
    setText(
      this.vmExtra,
      "",
    );
    if (live && t) {
      this.vmExtra.replaceChildren(
        h("span", {}, `pids ${t.pids}`),
        h("span", {}, `rx ${formatBytes(t.netRxBytes)}`),
        h("span", {}, `tx ${formatBytes(t.netTxBytes)}`),
      );
    }
    drawSparkline(this.spark, live ? s.cpuHistory : [], (this.ctx.config?.vm.cpus ?? 4) * 100);
  }

  private renderAudio(s: StudioState): void {
    const a = s.audio;
    const set = (k: string, v: string) => {
      const el = this.metrics[k];
      if (el) setText(el, v);
    };
    set("peak", formatDb(a.peakDb));
    set("rms", formatDb(a.rmsDb));
    set("floor", formatDb(a.noiseFloorDb));
    set("threshold", formatDb(this.cb.thresholdDb()));
    set("transients", String(a.transientCount));
    set("max", formatDb(a.maxPeakDb));
    const entries = Object.entries(a.counters);
    if (entries.length !== this.counters.childElementCount || entries.length > 0) {
      this.counters.replaceChildren(
        ...entries.map(([name, value]) =>
          h("span", { class: "chip text-fg-2" }, name, h("span", { class: "font-mono text-fg" }, String(value))),
        ),
      );
    }
  }

  /** Refresh the threshold tile (called when the graph line is dragged). */
  refreshThreshold(): void {
    const el = this.metrics.threshold;
    if (el) setText(el, formatDb(this.cb.thresholdDb()));
  }
}

/** Overall pipeline progress (stage rank + percent within stage) for the bar. */
export function overallPercent(stage: StudioState["build"]["stage"], percent: number | null): number {
  if (stage === null) return 0;
  if (stage === "completed") return 100;
  const idx = STEPPER_STAGES.indexOf(stage);
  if (idx < 0) return stage === "queued" ? 2 : 100;
  const within = percent === null ? 0.5 : Math.min(100, Math.max(0, percent)) / 100;
  return Math.round(((idx + within) / STEPPER_STAGES.length) * 100);
}

function select<T extends string>(
  options: [T, string][],
  value: T,
  onChange: (v: T) => void,
  label: string,
): HTMLSelectElement {
  const sel = h("select", { class: "input h-7 px-2 text-[12px]", aria: { label } });
  for (const [v, text] of options) {
    const o = h("option", { value: v }, text);
    if (v === value) o.selected = true;
    sel.append(o);
  }
  sel.addEventListener("change", () => onChange(sel.value as T));
  return sel;
}

/** Draw a DPR-aware sparkline with a soft fill. */
export function drawSparkline(canvas: HTMLCanvasElement, values: readonly number[], max: number): void {
  const dpr = window.devicePixelRatio || 1;
  const w = canvas.clientWidth;
  const hh = canvas.clientHeight;
  if (w === 0 || hh === 0) return;
  if (canvas.width !== Math.round(w * dpr)) canvas.width = Math.round(w * dpr);
  if (canvas.height !== Math.round(hh * dpr)) canvas.height = Math.round(hh * dpr);
  const g = canvas.getContext("2d");
  if (!g) return;
  g.setTransform(dpr, 0, 0, dpr, 0, 0);
  g.clearRect(0, 0, w, hh);
  g.strokeStyle = "rgba(255,255,255,0.06)";
  g.beginPath();
  g.moveTo(0, hh - 0.5);
  g.lineTo(w, hh - 0.5);
  g.stroke();
  if (values.length < 2) return;
  const top = Math.max(max, ...values);
  const step = w / (values.length - 1);
  const y = (v: number) => hh - 2 - (Math.max(0, v) / top) * (hh - 4);
  g.beginPath();
  values.forEach((v, i) => (i === 0 ? g.moveTo(0, y(v)) : g.lineTo(i * step, y(v))));
  g.strokeStyle = "#4f8cff";
  g.lineWidth = 1.5;
  g.stroke();
  g.lineTo(w, hh);
  g.lineTo(0, hh);
  g.closePath();
  g.fillStyle = "rgba(79,140,255,0.15)";
  g.fill();
}
