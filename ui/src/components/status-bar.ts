/** Bottom status bar: USB link, device, VM, build stage, syslog rate, mirror fps. */

import {
  BUILD_STAGE_TITLE,
  DEVICE_STATE_LABEL,
  MIRROR_STATE_LABEL,
  USB_STATE_LABEL,
  VM_PHASE_LABEL,
  deviceTone,
  mirrorTone,
  usbTone,
  vmTone,
  type Tone,
} from "../lib/format";
import { RateMeter } from "../lib/rate";
import type { StudioState } from "../lib/reducer";
import type { AppContext } from "./context";
import { h, icon, ICONS, setText } from "./dom";

interface Item {
  root: HTMLElement;
  dot: HTMLElement;
  text: HTMLElement;
}

function item(glyph: string, title: string): Item {
  const dot = h("span", { class: "inline-block h-1.5 w-1.5 rounded-full bg-current" });
  const text = h("span", { class: "tabular-nums" });
  const root = h(
    "div",
    { class: "flex items-center gap-1.5 px-2.5 tone-idle", title },
    icon(glyph, 12, "text-fg-3"),
    dot,
    text,
  );
  return { root, dot, text };
}

export class StatusBar {
  readonly el: HTMLElement;
  private readonly usb = item(ICONS.usb, "usbipd-win link");
  private readonly device = item(ICONS.phone, "iOS device");
  private readonly vm = item(ICONS.server, "Docker-OSX VM");
  private readonly build = item(ICONS.package, "Build pipeline");
  private readonly syslogRate = item(ICONS.terminal, "Syslog throughput");
  private readonly mirror = item(ICONS.phone, "Screen mirror");
  private readonly dropped: HTMLElement;
  private readonly syslogMeter = new RateMeter(2000, 20);
  private droppedCount = 0;

  constructor(ctx: AppContext) {
    this.dropped = h("span", { class: "hidden px-2.5 text-warn", title: "Events dropped because the UI could not keep up" });
    const right = h(
      "div",
      { class: "ml-auto flex items-center" },
      this.dropped,
      ctx.backend.isMock
        ? h("span", { class: "mx-2 rounded bg-transient/15 px-1.5 py-0.5 text-[10px] font-bold tracking-wide text-transient" }, "DEMO DATA")
        : null,
      h("span", { class: "px-2.5 text-fg-3" }, "WinIOS Studio"),
    );
    this.el = h(
      "footer",
      { class: "flex h-7 shrink-0 items-center border-t border-stroke bg-mica/90 text-[11px] text-fg-2 backdrop-blur" },
      this.usb.root,
      this.device.root,
      this.vm.root,
      this.build.root,
      this.syslogRate.root,
      this.mirror.root,
      right,
    );
    ctx.store.subscribe((s) => this.render(s));
    setInterval(() => {
      setText(this.syslogRate.text, `${Math.round(this.syslogMeter.rate(performance.now()))} lines/s`);
    }, 500);
    setText(this.syslogRate.text, "0 lines/s");
  }

  /** Count syslog lines for the throughput readout. */
  addSyslog(n: number): void {
    this.syslogMeter.add(n, performance.now());
  }

  addDropped(n: number): void {
    this.droppedCount += n;
    this.dropped.classList.remove("hidden");
    setText(this.dropped, `${this.droppedCount.toLocaleString()} events dropped`);
  }

  private set(it: Item, tone: Tone, text: string): void {
    it.root.className = `flex items-center gap-1.5 px-2.5 tone-${tone}`;
    setText(it.text, text);
  }

  private render(s: StudioState): void {
    if (s.usb) this.set(this.usb, usbTone(s.usb.state), `USB ${s.usb.busid} · ${USB_STATE_LABEL[s.usb.state]}`);
    else this.set(this.usb, "idle", "USB —");
    this.set(this.device, deviceTone(s.device.state), DEVICE_STATE_LABEL[s.device.state]);
    this.set(this.vm, vmTone(s.vm.phase), `VM ${VM_PHASE_LABEL[s.vm.phase]}`);
    const stage = s.build.stage;
    this.set(
      this.build,
      stage === null ? "idle" : stage === "failed" ? "error" : stage === "completed" ? "ok" : stage === "cancelled" ? "warn" : "busy",
      stage === null ? "Build idle" : `Build ${BUILD_STAGE_TITLE[stage]}`,
    );
    this.set(
      this.mirror,
      mirrorTone(s.mirror.state),
      s.mirror.state === "streaming" ? `Mirror ${s.mirror.fps.toFixed(0)} fps` : `Mirror ${MIRROR_STATE_LABEL[s.mirror.state]}`,
    );
    this.syslogRate.root.className = "flex items-center gap-1.5 px-2.5 tone-idle";
  }
}
