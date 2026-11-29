/**
 * Device mirror: phone-frame canvas that renders frames from the
 * `start_mirror` Channel (JPEG/PNG via `createImageBitmap`, Annex-B H.264 via
 * WebCodecs `VideoDecoder`), translates mouse input into touch gestures and
 * exposes hardware buttons.
 */

import { classifyGesture, fitContain, resolveScreenPoints, toNormalized, type PointerSample, type Rect } from "../lib/coords";
import { DEVICE_STATE_LABEL, MIRROR_STATE_LABEL, deviceTone, mirrorTone } from "../lib/format";
import { base64ToBytes, codecFromAccessUnit } from "../lib/h264";
import { RateMeter } from "../lib/rate";
import type { StudioState } from "../lib/reducer";
import type { HardwareButton, MirrorFramePayload, ScreenSize } from "../types";
import type { AppContext } from "./context";
import { h, icon, ICONS, setText } from "./dom";

type Drawable = ImageBitmap | VideoFrame;

export class MirrorPanel {
  readonly el: HTMLElement;
  private readonly ctx: AppContext;
  private readonly canvas: HTMLCanvasElement;
  private readonly g: CanvasRenderingContext2D | null;
  private readonly placeholder: HTMLElement;
  private readonly startBtn: HTMLButtonElement;
  private readonly deviceName: HTMLElement;
  private readonly deviceMeta: HTMLElement;
  private readonly connBadge: HTMLElement;
  private readonly mirrorBadge: HTMLElement;
  private readonly fpsLabel: HTMLElement;
  private readonly screen: HTMLElement;
  private readonly frame: HTMLElement;
  private running = false;
  private starting = false;
  private frameW = 0;
  private frameH = 0;
  private content: Rect = { x: 0, y: 0, width: 0, height: 0 };
  private reportedPoints: ScreenSize | null = null;
  private latest: Drawable | null = null;
  private decoding = false;
  private pendingImage: MirrorFramePayload | null = null;
  private decoder: VideoDecoder | null = null;
  private decoderCodec: string | null = null;
  private awaitingKeyframe = true;
  private down: PointerSample | null = null;
  private trail: { x: number; y: number }[] = [];
  private readonly fps = new RateMeter(2000, 10);
  private cssW = 0;
  private cssH = 0;
  private dpr = 1;
  private needsDraw = true;

  constructor(ctx: AppContext) {
    this.ctx = ctx;
    this.canvas = h("canvas", { class: "absolute inset-0 h-full w-full touch-none", aria: { label: "Device screen" } });
    this.g = this.canvas.getContext("2d");
    this.startBtn = h("button", { class: "btn btn-accent", on: { click: () => void this.toggle() } });
    this.placeholder = h(
      "div",
      { class: "absolute inset-0 flex flex-col items-center justify-center gap-3 p-6 text-center" },
      h("div", { class: "text-fg-3" }, icon(ICONS.phone, 40)),
      h("div", { class: "text-[13px] font-semibold text-fg-2" }, "Screen mirror is off"),
      h("div", { class: "max-w-[220px] text-[11px] leading-relaxed text-fg-3" }, "Click to tap, drag to swipe, hold for a long-press."),
    );
    this.screen = h("div", { class: "phone-screen" }, this.canvas, this.placeholder);
    this.frame = h("div", { class: "phone-frame" }, this.screen);

    this.deviceName = h("div", { class: "truncate font-display text-[15px] font-semibold" }, "No device");
    this.deviceMeta = h("div", { class: "truncate text-[11px] text-fg-3" }, "Connect an iPhone over USB");
    this.connBadge = h("span", { class: "badge tone-idle" }, "Disconnected");
    this.mirrorBadge = h("span", { class: "badge tone-idle" }, "Idle");
    this.fpsLabel = h("span", { class: "font-mono text-[11px] text-fg-3 tabular-nums" }, "— fps");

    const btn = (b: HardwareButton, glyph: string, label: string) =>
      h(
        "button",
        { class: "btn btn-icon", title: label, aria: { label }, on: { click: () => void this.press(b) } },
        icon(glyph, 16),
      );

    const stage = h("div", { class: "relative flex min-h-0 flex-1 items-center justify-center p-2" }, this.frame);

    this.el = h(
      "section",
      { class: "surface flex min-h-0 flex-col", aria: { label: "Device mirror" } },
      h(
        "header",
        { class: "flex flex-col gap-2 border-b border-stroke px-4 py-3" },
        h("div", { class: "panel-title" }, icon(ICONS.phone, 14), "Device Mirror"),
        h("div", { class: "flex items-center gap-2" }, h("div", { class: "min-w-0 flex-1" }, this.deviceName, this.deviceMeta), this.connBadge),
      ),
      stage,
      h(
        "footer",
        { class: "flex flex-col gap-2 border-t border-stroke px-4 py-3" },
        h(
          "div",
          { class: "flex items-center justify-center gap-1.5" },
          btn("home", ICONS.home, "Home"),
          btn("lock", ICONS.lock, "Lock"),
          btn("volumeUp", ICONS.volUp, "Volume up"),
          btn("volumeDown", ICONS.volDown, "Volume down"),
          btn("rotate", ICONS.rotate, "Rotate"),
        ),
        h("div", { class: "flex items-center gap-2" }, this.mirrorBadge, this.fpsLabel, h("div", { class: "flex-1" }), this.startBtn),
      ),
    );

    this.updateStartButton();
    this.bindPointer();
    new ResizeObserver(() => this.layout(stage)).observe(stage);
    ctx.store.subscribe((s, prev) => this.onState(s, prev));
    const loop = () => {
      this.draw();
      requestAnimationFrame(loop);
    };
    requestAnimationFrame(loop);
    setInterval(() => setText(this.fpsLabel, this.running ? `${this.fps.rate(performance.now()).toFixed(0)} fps` : "— fps"), 500);
  }

  private onState(s: StudioState, prev: StudioState): void {
    if (s.device !== prev.device || s.deviceInfo !== prev.deviceInfo || s === prev) {
      const info = s.deviceInfo;
      setText(this.deviceName, info?.name ?? (s.device.state === "disconnected" ? "No device" : "iOS device"));
      setText(
        this.deviceMeta,
        info
          ? `iOS ${info.productVersion} (${info.buildVersion}) · ${info.productType}`
          : (s.device.message ?? "Connect an iPhone over USB"),
      );
      this.connBadge.className = `badge tone-${deviceTone(s.device.state)}`;
      setText(this.connBadge, DEVICE_STATE_LABEL[s.device.state]);
      this.connBadge.title = s.device.message ?? "";
    }
    if (s.mirror !== prev.mirror || s === prev) {
      this.mirrorBadge.className = `badge tone-${mirrorTone(s.mirror.state)}`;
      setText(this.mirrorBadge, MIRROR_STATE_LABEL[s.mirror.state]);
      this.mirrorBadge.title = s.mirror.message ?? "";
      if (s.mirror.state === "error" && this.running) {
        this.running = false;
        this.updateStartButton();
      }
      if (s.mirror.latencyMs !== null) this.fpsLabel.title = `Latency ≈ ${s.mirror.latencyMs.toFixed(0)} ms`;
    }
  }

  private layout(stage: HTMLElement): void {
    // Size the phone frame to the stream aspect ratio (default iPhone 19.5:9).
    const aspect = this.frameW > 0 && this.frameH > 0 ? this.frameW / this.frameH : 1179 / 2556;
    const availW = stage.clientWidth - 16;
    const availH = stage.clientHeight - 16;
    const pad = 20;
    let w = availW;
    let hgt = (w - pad) / aspect + pad;
    if (hgt > availH) {
      hgt = availH;
      w = (hgt - pad) * aspect + pad;
    }
    this.frame.style.width = `${Math.max(120, w)}px`;
    this.frame.style.height = `${Math.max(200, hgt)}px`;
    this.frame.style.borderRadius = aspect > 1 ? "36px" : "44px";
    requestAnimationFrame(() => this.resizeCanvas());
  }

  private resizeCanvas(): void {
    const r = this.canvas.getBoundingClientRect();
    this.dpr = window.devicePixelRatio || 1;
    this.cssW = r.width;
    this.cssH = r.height;
    this.canvas.width = Math.max(1, Math.round(r.width * this.dpr));
    this.canvas.height = Math.max(1, Math.round(r.height * this.dpr));
    this.needsDraw = true;
  }

  private updateStartButton(): void {
    this.startBtn.disabled = this.starting;
    this.startBtn.replaceChildren(icon(this.running ? ICONS.stop : ICONS.play, 12), this.running ? "Stop mirror" : "Start mirror");
    this.startBtn.classList.toggle("btn-accent", !this.running);
    this.placeholder.style.display = this.running && this.latest ? "none" : "flex";
  }

  private async toggle(): Promise<void> {
    if (this.running) {
      await this.stop();
    } else {
      await this.start();
    }
  }

  async start(): Promise<void> {
    if (this.running || this.starting) return;
    this.starting = true;
    this.updateStartButton();
    const ctx = this.ctx;
    const udid = ctx.store.get().device.udid;
    this.awaitingKeyframe = true;
    this.fps.reset();
    const status = await ctx.run("Start mirror", () => ctx.backend.startMirror(udid, (f) => this.onFrame(f)));
    this.starting = false;
    if (status) {
      this.running = true;
      ctx.store.update((s) => ({ ...s, mirror: status }));
      this.reportedPoints = (await ctx.run("Screen size", () => ctx.backend.invoke("mirror_screen_size", {}))) ?? null;
    }
    this.updateStartButton();
  }

  async stop(): Promise<void> {
    const ctx = this.ctx;
    await ctx.run("Stop mirror", () => ctx.backend.invoke("stop_mirror", {}));
    this.running = false;
    this.resetDecoder();
    this.releaseLatest();
    this.needsDraw = true;
    this.updateStartButton();
  }

  private async press(button: HardwareButton): Promise<void> {
    const ctx = this.ctx;
    await ctx.run("Button", () => ctx.backend.invoke("press_button", { button }));
    if (button === "rotate" && this.running) {
      this.reportedPoints = (await ctx.run("Screen size", () => ctx.backend.invoke("mirror_screen_size", {}))) ?? this.reportedPoints;
    }
  }

  // -- frames -----------------------------------------------------------------

  private onFrame(f: MirrorFramePayload): void {
    if (!this.running && !this.starting) return;
    this.fps.add(1, performance.now());
    if (f.width !== this.frameW || f.height !== this.frameH) {
      this.frameW = f.width;
      this.frameH = f.height;
      const stage = this.frame.parentElement;
      if (stage) this.layout(stage);
    }
    if (f.format === "h264") this.decodeH264(f);
    else this.decodeImage(f);
  }

  private decodeImage(f: MirrorFramePayload): void {
    // Keep only the newest frame while a decode is in flight (drop, never queue).
    if (this.decoding) {
      this.pendingImage = f;
      return;
    }
    this.decoding = true;
    const blob = new Blob([base64ToBytes(f.data) as BlobPart], { type: f.format === "png" ? "image/png" : "image/jpeg" });
    createImageBitmap(blob)
      .then((bmp) => this.setLatest(bmp))
      .catch((e: unknown) => console.warn("mirror: image decode failed", e))
      .finally(() => {
        this.decoding = false;
        const next = this.pendingImage;
        this.pendingImage = null;
        if (next) this.decodeImage(next);
      });
  }

  private decodeH264(f: MirrorFramePayload): void {
    if (typeof VideoDecoder === "undefined") {
      this.ctx.toasts.show("error", "H.264 unsupported", "WebCodecs VideoDecoder is unavailable in this webview.");
      void this.stop();
      return;
    }
    const bytes = base64ToBytes(f.data);
    if (this.awaitingKeyframe && !f.keyframe) return;
    const codec = f.keyframe ? codecFromAccessUnit(bytes) : null;
    if (!this.decoder || this.decoder.state === "closed" || (codec && codec !== this.decoderCodec)) {
      if (!codec) return; // need an SPS to configure
      this.resetDecoder();
      this.decoder = new VideoDecoder({
        output: (frame) => this.setLatest(frame),
        error: (e) => {
          console.warn("mirror: decoder error", e);
          this.awaitingKeyframe = true;
          this.decoderCodec = null;
        },
      });
      // No `description`: the decoder then expects Annex-B input.
      this.decoder.configure({ codec, optimizeForLatency: true, hardwareAcceleration: "prefer-hardware" });
      this.decoderCodec = codec;
    }
    // Drop deltas if the decoder is backlogged; wait for the next keyframe.
    if (this.decoder.decodeQueueSize > 6 && !f.keyframe) {
      this.awaitingKeyframe = true;
      return;
    }
    this.awaitingKeyframe = false;
    try {
      this.decoder.decode(
        new EncodedVideoChunk({ type: f.keyframe ? "key" : "delta", timestamp: f.timestampUs, data: bytes }),
      );
    } catch (e) {
      console.warn("mirror: decode() threw", e);
      this.awaitingKeyframe = true;
    }
  }

  private resetDecoder(): void {
    if (this.decoder && this.decoder.state !== "closed") this.decoder.close();
    this.decoder = null;
    this.decoderCodec = null;
    this.awaitingKeyframe = true;
  }

  private setLatest(d: Drawable): void {
    this.releaseLatest();
    this.latest = d;
    this.needsDraw = true;
    if (this.placeholder.style.display !== "none" && this.running) this.placeholder.style.display = "none";
  }

  private releaseLatest(): void {
    if (this.latest) this.latest.close();
    this.latest = null;
  }

  private draw(): void {
    const g = this.g;
    if (!g || !this.needsDraw) return;
    this.needsDraw = false;
    g.setTransform(this.dpr, 0, 0, this.dpr, 0, 0);
    g.fillStyle = "#000";
    g.fillRect(0, 0, this.cssW, this.cssH);
    const d = this.latest;
    if (!d) return;
    const w = "displayWidth" in d ? d.displayWidth : d.width;
    const hh = "displayHeight" in d ? d.displayHeight : d.height;
    this.content = fitContain({ x: 0, y: 0, width: this.cssW, height: this.cssH }, w, hh);
    g.imageSmoothingQuality = "high";
    g.drawImage(d, this.content.x, this.content.y, this.content.width, this.content.height);
    // Drag trail feedback.
    if (this.trail.length > 1) {
      g.strokeStyle = "rgba(255,255,255,0.55)";
      g.lineWidth = 3;
      g.lineCap = "round";
      g.beginPath();
      this.trail.forEach((p, i) => (i === 0 ? g.moveTo(p.x, p.y) : g.lineTo(p.x, p.y)));
      g.stroke();
    }
    if (this.down) {
      g.fillStyle = "rgba(255,255,255,0.35)";
      g.beginPath();
      const last = this.trail[this.trail.length - 1] ?? this.down;
      g.arc(last.x, last.y, 14, 0, Math.PI * 2);
      g.fill();
    }
  }

  // -- input -----------------------------------------------------------------

  private bindPointer(): void {
    const c = this.canvas;
    const local = (e: PointerEvent): PointerSample => {
      const r = c.getBoundingClientRect();
      return { x: e.clientX - r.left, y: e.clientY - r.top, t: performance.now() };
    };
    c.addEventListener("pointerdown", (e) => {
      if (e.button !== 0 || !this.running || !this.latest) return;
      const p = local(e);
      if (!toNormalized(p.x, p.y, this.content)) return;
      this.down = p;
      this.trail = [{ x: p.x, y: p.y }];
      c.setPointerCapture(e.pointerId);
      this.needsDraw = true;
    });
    c.addEventListener("pointermove", (e) => {
      if (!this.down) return;
      const p = local(e);
      this.trail.push({ x: p.x, y: p.y });
      if (this.trail.length > 64) this.trail.shift();
      this.needsDraw = true;
    });
    const finish = (e: PointerEvent, cancelled: boolean) => {
      const down = this.down;
      this.down = null;
      this.trail = [];
      this.needsDraw = true;
      if (c.hasPointerCapture(e.pointerId)) c.releasePointerCapture(e.pointerId);
      if (!down || cancelled) return;
      const screen = this.points();
      const gesture = classifyGesture(down, local(e), this.content, screen);
      if (gesture) void this.ctx.run("Touch", () => this.ctx.backend.invoke("send_touch", { gesture }));
    };
    c.addEventListener("pointerup", (e) => finish(e, false));
    c.addEventListener("pointercancel", (e) => finish(e, true));
    c.addEventListener("contextmenu", (e) => e.preventDefault());
  }

  private points(): ScreenSize {
    return resolveScreenPoints(this.frameW, this.frameH, this.reportedPoints);
  }
}
