/**
 * 60 fps audio telemetry graph: rolling ~10 s window, y = −90..0 dB, RMS
 * trace with gradient fill, peak trace, noise-floor band, draggable dashed
 * threshold line, transient markers and a hover readout.
 */

import { SeriesRing } from "../lib/ring-buffer";
import {
  DB_MAX,
  DB_MIN,
  clampDb,
  dbGridLines,
  dbToY,
  formatDb,
  timeToX,
  xToTime,
  yToDb,
  type DbScale,
  type TimeScale,
} from "../lib/scale";
import type { AudioTelemetryFrame } from "../types";
import { h, icon, ICONS, setText } from "./dom";

const WINDOW_MS = 10_000;
const CAPACITY = 2048;
const PAD = { left: 44, right: 12, top: 12, bottom: 22 };
const GRAB_PX = 6;

interface Marker {
  t: number;
  label: string;
  db: number | null;
}

type Channel = "rms" | "peak" | "floor";

export interface AudioGraphOptions {
  initialThresholdDb: number;
  /** Called while dragging (throttled by the caller) and on release (`final`). */
  onThresholdChange: (db: number, final: boolean) => void;
}

export class AudioGraph {
  readonly el: HTMLElement;
  private readonly canvas: HTMLCanvasElement;
  private readonly ctx: CanvasRenderingContext2D | null;
  private readonly series = new SeriesRing<Channel>(CAPACITY, ["rms", "peak", "floor"]);
  private markers: Marker[] = [];
  private thresholdDb: number;
  private dragging = false;
  private hoverX: number | null = null;
  private cssW = 0;
  private cssH = 0;
  private dpr = 1;
  private raf = 0;
  private frozen = false;
  private frozenAt = 0;
  private readonly readout: HTMLElement;
  private readonly thresholdLabel: HTMLElement;
  private readonly emptyHint: HTMLElement;
  private readonly freezeBtn: HTMLButtonElement;
  private readonly opts: AudioGraphOptions;

  constructor(opts: AudioGraphOptions) {
    this.opts = opts;
    this.thresholdDb = clampDb(opts.initialThresholdDb);
    this.canvas = h("canvas", { class: "absolute inset-0 h-full w-full", aria: { label: "Audio level graph" } });
    this.ctx = this.canvas.getContext("2d");
    this.readout = h("div", {
      class: "pointer-events-none absolute top-3 right-4 hidden rounded-md bg-black/60 px-2 py-1 font-mono text-[11px] text-fg-2 backdrop-blur",
    });
    this.thresholdLabel = h("span", { class: "font-mono text-[12px] text-warn tabular-nums" });
    this.emptyHint = h(
      "div",
      { class: "pointer-events-none absolute inset-0 flex items-center justify-center text-[12px] text-fg-3" },
      "Waiting for audio telemetry — start the syslog stream to see live levels",
    );
    this.freezeBtn = h(
      "button",
      { class: "btn btn-sm btn-ghost", title: "Freeze / resume the graph", on: { click: () => this.toggleFreeze() } },
      icon(ICONS.pause, 12),
      "Freeze",
    );

    const legend = h(
      "div",
      { class: "flex items-center gap-3 text-[11px] text-fg-3" },
      legendItem("#4f8cff", "RMS"),
      legendItem("#a5c4ff", "Peak"),
      legendItem("rgba(45,212,191,0.6)", "Noise floor"),
      legendItem("#f5b041", "Threshold", true),
      legendItem("#e879f9", "Transient"),
    );

    const plot = h("div", { class: "relative min-h-0 flex-1 cursor-crosshair" }, this.canvas, this.emptyHint, this.readout);

    this.el = h(
      "section",
      { class: "surface flex min-h-0 flex-col", aria: { label: "Audio telemetry" } },
      h(
        "header",
        { class: "flex items-center gap-3 px-4 pt-3 pb-2" },
        h("div", { class: "panel-title" }, icon(ICONS.wave, 14), "Audio Telemetry"),
        legend,
        h("div", { class: "flex-1" }),
        h("span", { class: "text-[11px] text-fg-3" }, "Threshold"),
        this.thresholdLabel,
        this.freezeBtn,
      ),
      plot,
    );

    this.bindPointer();
    new ResizeObserver(() => this.resize()).observe(plot);
    this.updateThresholdLabel();
    this.raf = requestAnimationFrame(this.draw);
  }

  /** Feed one telemetry frame (timestamped on arrival for a smooth scroll). */
  push(frame: AudioTelemetryFrame, now = performance.now()): void {
    if (frame.peakDb === null && frame.rmsDb === null && frame.noiseFloorDb === null && !frame.transient) return;
    this.series.push(now, { rms: frame.rmsDb, peak: frame.peakDb, floor: frame.noiseFloorDb });
    if (frame.transient) {
      this.markers.push({ t: now, label: frame.transient.label || "CLICK", db: frame.transient.magnitudeDb ?? frame.peakDb });
      if (this.markers.length > 200) this.markers.splice(0, this.markers.length - 200);
    }
  }

  get threshold(): number {
    return this.thresholdDb;
  }

  /** Set the threshold programmatically (e.g. from config / backend). */
  setThreshold(db: number): void {
    if (this.dragging) return;
    this.thresholdDb = clampDb(db);
    this.updateThresholdLabel();
  }

  clear(): void {
    this.series.clear();
    this.markers = [];
  }

  destroy(): void {
    cancelAnimationFrame(this.raf);
  }

  private toggleFreeze(): void {
    this.frozen = !this.frozen;
    this.frozenAt = performance.now();
    this.freezeBtn.replaceChildren(icon(this.frozen ? ICONS.play : ICONS.pause, 12), this.frozen ? "Resume" : "Freeze");
  }

  private updateThresholdLabel(): void {
    setText(this.thresholdLabel, `${this.thresholdDb.toFixed(1)} dB`);
  }

  private resize(): void {
    const rect = this.canvas.getBoundingClientRect();
    this.dpr = window.devicePixelRatio || 1;
    this.cssW = Math.max(1, rect.width);
    this.cssH = Math.max(1, rect.height);
    this.canvas.width = Math.round(this.cssW * this.dpr);
    this.canvas.height = Math.round(this.cssH * this.dpr);
  }

  private dbScale(): DbScale {
    return { minDb: DB_MIN, maxDb: DB_MAX, top: PAD.top, bottom: this.cssH - PAD.bottom };
  }

  private timeScale(now: number): TimeScale {
    return { now, windowMs: WINDOW_MS, left: PAD.left, right: this.cssW - PAD.right };
  }

  private bindPointer(): void {
    const c = this.canvas;
    const local = (e: PointerEvent) => {
      const r = c.getBoundingClientRect();
      return { x: e.clientX - r.left, y: e.clientY - r.top };
    };
    const nearThreshold = (y: number) => Math.abs(y - dbToY(this.thresholdDb, this.dbScale())) <= GRAB_PX;
    let lastSent = 0;

    c.addEventListener("pointerdown", (e) => {
      const p = local(e);
      if (e.button !== 0 || !nearThreshold(p.y)) return;
      this.dragging = true;
      c.setPointerCapture(e.pointerId);
      e.preventDefault();
    });
    c.addEventListener("pointermove", (e) => {
      const p = local(e);
      this.hoverX = p.x;
      if (this.dragging) {
        this.thresholdDb = Math.round(yToDb(p.y, this.dbScale()) * 10) / 10;
        this.updateThresholdLabel();
        const now = performance.now();
        if (now - lastSent > 120) {
          lastSent = now;
          this.opts.onThresholdChange(this.thresholdDb, false);
        }
      }
      c.style.cursor = this.dragging || nearThreshold(p.y) ? "ns-resize" : "crosshair";
    });
    const end = (e: PointerEvent) => {
      if (!this.dragging) return;
      this.dragging = false;
      if (c.hasPointerCapture(e.pointerId)) c.releasePointerCapture(e.pointerId);
      this.opts.onThresholdChange(this.thresholdDb, true);
    };
    c.addEventListener("pointerup", end);
    c.addEventListener("pointercancel", end);
    c.addEventListener("pointerleave", () => {
      if (!this.dragging) this.hoverX = null;
    });
    // Keyboard nudging for accessibility: focus the canvas, use ↑/↓.
    c.tabIndex = 0;
    c.addEventListener("keydown", (e) => {
      if (e.key !== "ArrowUp" && e.key !== "ArrowDown") return;
      e.preventDefault();
      const step = e.shiftKey ? 5 : 1;
      this.thresholdDb = clampDb(this.thresholdDb + (e.key === "ArrowUp" ? step : -step));
      this.updateThresholdLabel();
      this.opts.onThresholdChange(this.thresholdDb, true);
    });
  }

  private readonly draw = (): void => {
    this.raf = requestAnimationFrame(this.draw);
    const ctx = this.ctx;
    if (!ctx || this.cssW < 2 || this.cssH < 2) return;
    const now = this.frozen ? this.frozenAt : performance.now();
    const ds = this.dbScale();
    const ts = this.timeScale(now);
    ctx.setTransform(this.dpr, 0, 0, this.dpr, 0, 0);
    ctx.clearRect(0, 0, this.cssW, this.cssH);

    this.emptyHint.style.display = this.series.length === 0 ? "flex" : "none";

    // Grid.
    ctx.font = "10px 'Cascadia Mono', Consolas, monospace";
    ctx.textBaseline = "middle";
    ctx.textAlign = "right";
    for (const db of dbGridLines(ds, 10)) {
      const y = Math.round(dbToY(db, ds)) + 0.5;
      ctx.strokeStyle = db === 0 ? "rgba(255,255,255,0.12)" : "rgba(255,255,255,0.05)";
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.moveTo(PAD.left, y);
      ctx.lineTo(ts.right, y);
      ctx.stroke();
      ctx.fillStyle = "rgba(169,175,189,0.7)";
      ctx.fillText(String(db), PAD.left - 8, y);
    }
    ctx.textAlign = "center";
    ctx.textBaseline = "alphabetic";
    for (let s = 0; s <= WINDOW_MS / 1000; s += 2) {
      const x = Math.round(timeToX(now - s * 1000, ts)) + 0.5;
      ctx.strokeStyle = "rgba(255,255,255,0.04)";
      ctx.beginPath();
      ctx.moveTo(x, ds.top);
      ctx.lineTo(x, ds.bottom);
      ctx.stroke();
      ctx.fillStyle = "rgba(111,118,134,0.9)";
      ctx.fillText(s === 0 ? "now" : `-${s}s`, x, this.cssH - 6);
    }

    ctx.save();
    ctx.beginPath();
    ctx.rect(PAD.left, ds.top, ts.right - PAD.left, ds.bottom - ds.top);
    ctx.clip();

    const n = this.series.length;
    const time = this.series.time;
    // First visible sample (binary search on the time axis).
    const first = Math.max(0, this.series.nearestIndex(now - WINDOW_MS) - 1);

    // Noise floor band (area from the floor down to −90 dB, with a soft edge).
    const floor = this.series.channel("floor");
    this.areaPath(ctx, first, n, (i) => floor.at(i), ts, ds, ds.bottom);
    ctx.fillStyle = "rgba(45,212,191,0.07)";
    ctx.fill();
    this.linePath(ctx, first, n, (i) => floor.at(i), ts, ds);
    ctx.strokeStyle = "rgba(45,212,191,0.55)";
    ctx.lineWidth = 1;
    ctx.setLineDash([2, 3]);
    ctx.stroke();
    ctx.setLineDash([]);

    // RMS area + line.
    const rms = this.series.channel("rms");
    const grad = ctx.createLinearGradient(0, ds.top, 0, ds.bottom);
    grad.addColorStop(0, "rgba(79,140,255,0.35)");
    grad.addColorStop(1, "rgba(79,140,255,0.02)");
    this.areaPath(ctx, first, n, (i) => rms.at(i), ts, ds, ds.bottom);
    ctx.fillStyle = grad;
    ctx.fill();
    this.linePath(ctx, first, n, (i) => rms.at(i), ts, ds);
    ctx.strokeStyle = "#4f8cff";
    ctx.lineWidth = 1.6;
    ctx.lineJoin = "round";
    ctx.stroke();

    // Peak trace.
    const peak = this.series.channel("peak");
    this.linePath(ctx, first, n, (i) => peak.at(i), ts, ds);
    ctx.strokeStyle = "rgba(165,196,255,0.75)";
    ctx.lineWidth = 1;
    ctx.stroke();

    // Points above the threshold are highlighted.
    ctx.fillStyle = "#f5b041";
    for (let i = first; i < n; i++) {
      const v = peak.at(i);
      if (Number.isFinite(v) && v >= this.thresholdDb) {
        ctx.fillRect(timeToX(time.at(i), ts) - 1, dbToY(v, ds) - 1, 2, 2);
      }
    }

    // Transient markers.
    const cutoff = now - WINDOW_MS - 1000;
    if (this.markers.length && (this.markers[0]?.t ?? 0) < cutoff) {
      this.markers = this.markers.filter((m) => m.t >= cutoff);
    }
    ctx.textAlign = "center";
    ctx.font = "600 10px 'Segoe UI Variable', 'Segoe UI', sans-serif";
    for (const m of this.markers) {
      if (m.t > now) continue;
      const x = timeToX(m.t, ts);
      ctx.strokeStyle = "rgba(232,121,249,0.45)";
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.moveTo(x + 0.5, ds.top + 18);
      ctx.lineTo(x + 0.5, ds.bottom);
      ctx.stroke();
      ctx.fillStyle = "#e879f9";
      ctx.fillText(`▲ ${m.label.toUpperCase()}`, x, ds.top + 12);
    }
    ctx.restore();

    // Threshold line.
    const ty = Math.round(dbToY(this.thresholdDb, ds)) + 0.5;
    ctx.strokeStyle = this.dragging ? "#ffd27a" : "#f5b041";
    ctx.lineWidth = this.dragging ? 2 : 1.4;
    ctx.setLineDash([6, 4]);
    ctx.beginPath();
    ctx.moveTo(PAD.left, ty);
    ctx.lineTo(ts.right, ty);
    ctx.stroke();
    ctx.setLineDash([]);
    ctx.fillStyle = "#f5b041";
    ctx.textAlign = "left";
    ctx.textBaseline = "bottom";
    ctx.font = "600 10px 'Segoe UI Variable', 'Segoe UI', sans-serif";
    ctx.fillText(`Threshold (dB) ${this.thresholdDb.toFixed(1)}`, PAD.left + 6, ty - 3);
    // Grab handle.
    ctx.beginPath();
    ctx.arc(ts.right - 6, ty, this.dragging ? 5 : 4, 0, Math.PI * 2);
    ctx.fill();

    this.drawHover(ctx, ts, ds);
  };

  private drawHover(ctx: CanvasRenderingContext2D, ts: TimeScale, ds: DbScale): void {
    const x = this.hoverX;
    if (x === null || x < ts.left || x > ts.right || this.series.length === 0 || this.dragging) {
      this.readout.classList.add("hidden");
      return;
    }
    const t = xToTime(x, ts);
    const i = this.series.nearestIndex(t);
    const st = this.series.time.at(i);
    if (i < 0 || Math.abs(st - t) > 250) {
      this.readout.classList.add("hidden");
      return;
    }
    const sx = timeToX(st, ts);
    ctx.strokeStyle = "rgba(255,255,255,0.25)";
    ctx.lineWidth = 1;
    ctx.beginPath();
    ctx.moveTo(Math.round(sx) + 0.5, ds.top);
    ctx.lineTo(Math.round(sx) + 0.5, ds.bottom);
    ctx.stroke();
    const rms = this.series.channel("rms").at(i);
    if (Number.isFinite(rms)) {
      ctx.fillStyle = "#4f8cff";
      ctx.beginPath();
      ctx.arc(sx, dbToY(rms, ds), 3, 0, Math.PI * 2);
      ctx.fill();
    }
    const ago = ((ts.now - st) / 1000).toFixed(2);
    setText(
      this.readout,
      `t −${ago}s  RMS ${formatDb(rms)}  Peak ${formatDb(this.series.channel("peak").at(i))}  Floor ${formatDb(this.series.channel("floor").at(i))}`,
    );
    this.readout.classList.remove("hidden");
  }

  private linePath(
    ctx: CanvasRenderingContext2D,
    from: number,
    to: number,
    value: (i: number) => number,
    ts: TimeScale,
    ds: DbScale,
  ): void {
    ctx.beginPath();
    let pen = false;
    for (let i = from; i < to; i++) {
      const v = value(i);
      if (!Number.isFinite(v)) {
        pen = false;
        continue;
      }
      const x = timeToX(this.series.time.at(i), ts);
      const y = dbToY(v, ds);
      if (pen) ctx.lineTo(x, y);
      else ctx.moveTo(x, y);
      pen = true;
    }
  }

  private areaPath(
    ctx: CanvasRenderingContext2D,
    from: number,
    to: number,
    value: (i: number) => number,
    ts: TimeScale,
    ds: DbScale,
    baseline: number,
  ): void {
    ctx.beginPath();
    let startX: number | null = null;
    let lastX = 0;
    const close = () => {
      if (startX !== null) {
        ctx.lineTo(lastX, baseline);
        ctx.lineTo(startX, baseline);
        ctx.closePath();
      }
      startX = null;
    };
    for (let i = from; i < to; i++) {
      const v = value(i);
      if (!Number.isFinite(v)) {
        close();
        continue;
      }
      const x = timeToX(this.series.time.at(i), ts);
      const y = dbToY(v, ds);
      if (startX === null) {
        startX = x;
        ctx.moveTo(x, y);
      } else ctx.lineTo(x, y);
      lastX = x;
    }
    close();
  }
}

function legendItem(color: string, label: string, dashed = false): HTMLElement {
  return h(
    "span",
    { class: "inline-flex items-center gap-1.5" },
    h("span", {
      class: "inline-block h-0 w-3",
      style: { borderTop: `2px ${dashed ? "dashed" : "solid"} ${color}` },
    }),
    label,
  );
}
