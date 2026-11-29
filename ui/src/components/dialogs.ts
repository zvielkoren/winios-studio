/** Modal dialogs: Doctor & Setup, and Settings. */

import type { StudioState } from "../lib/reducer";
import type { AppConfig, CheckStatus, DoctorCheck, SigningMode, SshTransport, VideoBackend, VmMode } from "../types";
import type { AppContext } from "./context";
import { h, icon, ICONS, setText } from "./dom";

export function modal(title: string, body: HTMLElement, footer: HTMLElement, onClose: () => void): HTMLElement {
  const close = h("button", { class: "btn btn-ghost btn-icon", aria: { label: "Close" }, on: { click: onClose } }, icon(ICONS.close, 14));
  const backdrop = h(
    "div",
    { class: "modal-backdrop", role: "dialog", aria: { modal: "true", label: title } },
    h(
      "div",
      { class: "modal" },
      h("header", { class: "flex items-center gap-2 border-b border-stroke px-5 py-3" }, h("h2", { class: "font-display text-[16px] font-semibold" }, title), h("div", { class: "flex-1" }), close),
      h("div", { class: "min-h-0 flex-1 overflow-y-auto px-5 py-4" }, body),
      h("footer", { class: "flex items-center gap-2 border-t border-stroke bg-black/15 px-5 py-3" }, footer),
    ),
  );
  backdrop.addEventListener("mousedown", (e) => {
    if (e.target === backdrop) onClose();
  });
  backdrop.addEventListener("keydown", (e) => {
    if (e.key === "Escape") {
      e.stopPropagation();
      onClose();
    }
  });
  return backdrop;
}

const STATUS_ICON: Record<CheckStatus, [string, string]> = {
  pass: [ICONS.check, "tone-ok"],
  warn: [ICONS.warning, "tone-warn"],
  fail: [ICONS.error, "tone-error"],
  skipped: [ICONS.info, "tone-idle"],
};

/** Doctor & Setup dialog. */
export class DoctorDialog {
  private root: HTMLElement | null = null;
  private list: HTMLElement | null = null;
  private progress: HTMLElement | null = null;
  private summary: HTMLElement | null = null;
  private runBtn: HTMLButtonElement | null = null;
  private fixBtn: HTMLButtonElement | null = null;
  private vmBtn: HTMLButtonElement | null = null;
  private busy = false;
  private unsubscribe: (() => void) | null = null;

  constructor(private readonly ctx: AppContext) {}

  open(): void {
    if (this.root) return;
    this.list = h("div", { class: "flex flex-col gap-2" });
    this.progress = h("div", { class: "flex flex-col gap-1.5" });
    this.summary = h("div", { class: "text-[12px] text-fg-3" }, "Checks the Windows 11 toolchain: virtualization, WSL 2, KVM, Docker, usbipd-win, libimobiledevice and signing tools.");
    this.runBtn = h("button", { class: "btn btn-accent", on: { click: () => void this.runChecks() } }, icon(ICONS.stethoscope, 14), "Run checks");
    this.fixBtn = h("button", { class: "btn", on: { click: () => void this.setup(false) } }, icon(ICONS.bolt, 14), "Fix automatically");
    this.vmBtn = h("button", { class: "btn", title: "Pull Docker-OSX and fetch macOS from Apple's recovery servers", on: { click: () => void this.setup(true) } }, icon(ICONS.server, 14), "Set up macOS VM");
    const body = h(
      "div",
      { class: "flex flex-col gap-4" },
      this.summary,
      this.list,
      this.progress,
      h(
        "p",
        { class: "rounded-md border border-warn/25 bg-warn/5 p-3 text-[11px] leading-relaxed text-fg-3" },
        "macOS licensing: Apple's EULA only permits running macOS on Apple-branded hardware. WinIOS Studio never bundles macOS; images are fetched from Apple's recovery servers only on your explicit request. You are responsible for license compliance.",
      ),
    );
    const footer = h("div", { class: "flex w-full items-center gap-2" }, this.runBtn, this.fixBtn, this.vmBtn, h("div", { class: "flex-1" }), h("button", { class: "btn", on: { click: () => this.close() } }, "Close"));
    this.root = modal("Doctor & Setup", body, footer, () => this.close());
    document.body.append(this.root);
    this.runBtn.focus();
    this.unsubscribe = this.ctx.store.subscribe((s) => this.render(s));
    const known = Object.values(this.ctx.store.get().doctor);
    if (known.length === 0) void this.runChecks();
  }

  close(): void {
    this.unsubscribe?.();
    this.unsubscribe = null;
    this.root?.remove();
    this.root = null;
  }

  private setBusy(b: boolean): void {
    this.busy = b;
    for (const btn of [this.runBtn, this.fixBtn, this.vmBtn]) if (btn) btn.disabled = b;
  }

  private async runChecks(): Promise<void> {
    if (this.busy) return;
    this.setBusy(true);
    this.ctx.store.update((s) => ({ ...s, doctor: {} }));
    const checks = await this.ctx.run("Doctor", () => this.ctx.backend.invoke("run_doctor", {}));
    if (checks) this.applyChecks(checks);
    this.setBusy(false);
  }

  private applyChecks(checks: DoctorCheck[]): void {
    const doctor: Record<string, DoctorCheck> = {};
    for (const c of checks) doctor[c.id] = c;
    this.ctx.store.update((s) => ({ ...s, doctor }));
  }

  private async setup(setupVm: boolean): Promise<void> {
    if (this.busy) return;
    this.setBusy(true);
    const report = await this.ctx.run("Setup", () =>
      this.ctx.backend.invoke("run_setup", {
        request: { installDependencies: !setupVm, setupVm, forceRedownload: false },
      }),
    );
    if (report) {
      this.applyChecks(report.checks);
      const installed = report.outcomes.filter((o) => o.installed).length;
      this.ctx.toasts.show(
        report.rebootRequired ? "warning" : "success",
        "Setup finished",
        `${installed} component(s) installed${report.vmSetup ? ", macOS VM ready" : ""}${report.rebootRequired ? " — a reboot is required" : ""}.`,
      );
    }
    this.setBusy(false);
  }

  private render(s: StudioState): void {
    if (!this.list || !this.progress || !this.summary) return;
    const checks = Object.values(s.doctor);
    this.list.replaceChildren(
      ...checks.map((c) => {
        const [glyph, tone] = STATUS_ICON[c.status];
        return h(
          "div",
          { class: "flex gap-3 rounded-md border border-stroke bg-layer-2/50 p-3" },
          h("div", { class: `mt-0.5 ${tone}` }, icon(glyph, 16)),
          h(
            "div",
            { class: "min-w-0 flex-1" },
            h("div", { class: "flex items-center gap-2" }, h("span", { class: "font-semibold" }, c.name), c.autoFixable && c.status !== "pass" ? h("span", { class: "chip text-accent" }, "auto-fix") : null),
            h("div", { class: "mt-0.5 font-mono text-[11px] break-words text-fg-3 select-text" }, c.detail),
            c.fixHint && c.status !== "pass" ? h("div", { class: "mt-1 text-[11px] text-fg-2 select-text" }, `Fix: ${c.fixHint}`) : null,
          ),
        );
      }),
    );
    if (checks.length > 0) {
      const fails = checks.filter((c) => c.status === "fail").length;
      const warns = checks.filter((c) => c.status === "warn").length;
      setText(this.summary, fails + warns === 0 ? `All ${checks.length} checks passed.` : `${fails} failing, ${warns} warning(s) out of ${checks.length} checks.`);
    }
    this.progress.replaceChildren(
      ...Object.values(s.install).map((p) =>
        h(
          "div",
          { class: "flex flex-col gap-1" },
          h("div", { class: "flex justify-between text-[11px]" }, h("span", {}, `${p.component}: ${p.message}`), h("span", { class: "text-fg-3" }, p.done ? "done" : p.percent !== null ? `${p.percent.toFixed(0)}%` : "")),
          h("div", { class: `progress-track ${p.percent === null && !p.done ? "progress-indeterminate" : ""}` }, h("div", { class: "progress-fill", style: { width: `${p.done ? 100 : (p.percent ?? 0)}%` } })),
        ),
      ),
    );
  }
}

type FieldKind = "text" | "number" | "bool" | "select" | "dir" | "list";

interface FieldDef {
  label: string;
  path: string;
  kind: FieldKind;
  options?: [string, string][];
  hint?: string;
}

/** Text fields that must stay strings (never become `null` when emptied). */
const REQUIRED_TEXT = new Set(["mirror.wdaUrl"]);

const SECTIONS: { title: string; fields: FieldDef[] }[] = [
  {
    title: "Build",
    fields: [
      { label: "Project directory", path: "build.projectDir", kind: "dir", hint: "Flutter: folder with pubspec.yaml · Xcode: folder with the .xcodeproj" },
      { label: "Xcode scheme", path: "build.scheme", kind: "text", hint: "xcodebuild only" },
      { label: "Flutter flavor", path: "build.flutterFlavor", kind: "text" },
      { label: "Export method", path: "build.exportMethod", kind: "select", options: [["development", "Development"], ["ad-hoc", "Ad hoc"], ["app-store", "App Store"], ["enterprise", "Enterprise"]] },
      { label: "Persist dependency caches", path: "build.persistDependencyCaches", kind: "bool" },
      { label: "Extra build args", path: "build.extraArgs", kind: "list", hint: "space separated" },
    ],
  },
  {
    title: "Signing",
    fields: [
      { label: "Mode", path: "signing.mode", kind: "select", options: [["zsign", "zsign (local re-sign)"], ["sideloader", "AltServer / Sideloadly"], ["appleDeveloper", "Apple Developer certificate"], ["none", "Don't sign"]] satisfies [SigningMode, string][] },
      { label: "Certificate (.p12)", path: "signing.certificatePath", kind: "text" },
      { label: "Password env variable", path: "signing.certificatePasswordEnv", kind: "text", hint: "Name only — the password itself is never stored" },
      { label: "Provisioning profile", path: "signing.provisioningProfile", kind: "text" },
      { label: "Team ID", path: "signing.teamId", kind: "text" },
      { label: "Bundle ID override", path: "signing.bundleIdOverride", kind: "text" },
    ],
  },
  {
    title: "macOS VM",
    fields: [
      // "local" first: configs from before 1.0.6 have no mode and mean the local VM.
      { label: "macOS runs on", path: "vm.mode", kind: "select", options: [["local", "A VM on this PC (Docker-OSX)"], ["remote", "A remote Mac / server VM (SSH)"]] satisfies [VmMode, string][] },
      { label: "Connect via", path: "vm.sshTransport", kind: "select", options: [["direct", "Direct SSH (LAN, VPN or forwarded port)"], ["cloudflareTunnel", "Cloudflare Tunnel / Nginx Proxy Manager (cloudflared over HTTPS)"]] satisfies [SshTransport, string][], hint: "Remote Mac only" },
      { label: "SSH address", path: "vm.sshHost", kind: "text", hint: "Remote Mac: its address, or the HTTPS hostname (Cloudflare Tunnel / NPM). Local VM: 127.0.0.1" },
      { label: "SSH port", path: "vm.sshPort", kind: "number", hint: "Cloudflare Tunnel / NPM: 22. Local VM: 50922" },
      { label: "macOS user", path: "vm.sshUser", kind: "text" },
      { label: "macOS version", path: "vm.macosVersion", kind: "select", options: [["sonoma", "Sonoma 14"], ["sequoia", "Sequoia 15"], ["tahoe", "Tahoe 26 (experimental in Docker-OSX)"], ["ventura", "Ventura 13"], ["monterey", "Monterey 12"]], hint: "Local VM only" },
      { label: "CPUs", path: "vm.cpus", kind: "number", hint: "Local VM only" },
      { label: "RAM (GB)", path: "vm.ramGb", kind: "number", hint: "Local VM only" },
      { label: "Disk (GB)", path: "vm.diskGb", kind: "number", hint: "Local VM only" },
    ],
  },
  {
    title: "Device & telemetry",
    fields: [
      { label: "Auto-attach iPhones to WSL", path: "usb.autoAttach", kind: "bool" },
      { label: "USB poll interval (ms)", path: "usb.pollIntervalMs", kind: "number" },
      { label: "Syslog process filter", path: "telemetry.processFilter", kind: "text", hint: "e.g. Runner — empty for all" },
      { label: "Max buffered log entries", path: "telemetry.maxBufferedEntries", kind: "number" },
      { label: "Mirror backend", path: "mirror.backend", kind: "select", options: [["usbScreenshot", "USB screenshots (no install, ~5 fps)"], ["uxPlay", "UxPlay (AirPlay)"], ["quickTimeUsb", "QuickTime USB"], ["wdaScreenshot", "WDA screenshots"]] satisfies [VideoBackend, string][] },
      { label: "WebDriverAgent URL", path: "mirror.wdaUrl", kind: "text" },
      { label: "Target FPS", path: "mirror.targetFps", kind: "number" },
    ],
  },
  {
    title: "Updates",
    fields: [
      { label: "Check on startup", path: "updates.checkOnStartup", kind: "bool" },
      { label: "Check interval (hours)", path: "updates.checkIntervalHours", kind: "number", hint: "1–720" },
      { label: "Channel", path: "updates.channel", kind: "select", options: [["stable", "Stable"], ["prerelease", "Pre-release"]] },
    ],
  },
];

/** `…\ios\Runner.xcodeproj` → `…\ios` (the build pipeline also maps a Flutter `ios` folder to its root). */
export function stripXcodeContainer(path: string): string {
  return path.replace(/[\\/][^\\/]+\.(xcodeproj|xcworkspace)[\\/]?$/i, "") || path;
}

function getPath(obj: unknown, path: string): unknown {
  return path.split(".").reduce<unknown>((o, k) => (o && typeof o === "object" ? (o as Record<string, unknown>)[k] : undefined), obj);
}

function setPath(obj: Record<string, unknown>, path: string, value: unknown): void {
  const keys = path.split(".");
  let o: Record<string, unknown> = obj;
  for (const k of keys.slice(0, -1)) o = o[k] as Record<string, unknown>;
  const last = keys[keys.length - 1];
  if (last) o[last] = value;
}

/** Settings dialog editing the persisted `AppConfig`. */
export class SettingsDialog {
  private root: HTMLElement | null = null;

  constructor(
    private readonly ctx: AppContext,
    private readonly onSaved: (cfg: AppConfig) => void,
  ) {}

  async open(): Promise<void> {
    if (this.root) return;
    const loaded = await this.ctx.run("Load settings", () => this.ctx.backend.invoke("get_config", {}));
    if (!loaded) return;
    const draft = structuredClone(loaded) as unknown as Record<string, unknown>;
    const body = h("div", { class: "flex flex-col gap-5" });
    for (const section of SECTIONS) {
      const grid = h("div", { class: "grid grid-cols-[200px_1fr] items-center gap-x-4 gap-y-2" });
      for (const f of section.fields) grid.append(...this.field(f, draft));
      body.append(h("section", { class: "flex flex-col gap-2" }, h("h3", { class: "panel-title" }, section.title), grid));
    }
    const save = h("button", { class: "btn btn-accent" }, "Save");
    save.addEventListener("click", async () => {
      save.disabled = true;
      const saved = await this.ctx.run("Save settings", () =>
        this.ctx.backend.invoke("save_config", { config: draft as unknown as AppConfig }),
      );
      save.disabled = false;
      if (saved) {
        this.onSaved(saved);
        this.ctx.toasts.show("success", "Settings saved", "Engines were reloaded with the new configuration.");
        this.close();
      }
    });
    const footer = h("div", { class: "flex w-full items-center gap-2" }, h("div", { class: "flex-1" }), h("button", { class: "btn", on: { click: () => this.close() } }, "Cancel"), save);
    this.root = modal("Settings", body, footer, () => this.close());
    document.body.append(this.root);
  }

  close(): void {
    this.root?.remove();
    this.root = null;
  }

  private field(f: FieldDef, draft: Record<string, unknown>): HTMLElement[] {
    const value = getPath(draft, f.path);
    const label = h("label", { class: "text-[12px] text-fg-2" }, f.label, f.hint ? h("div", { class: "text-[10px] text-fg-3" }, f.hint) : null);
    let control: HTMLElement;
    switch (f.kind) {
      case "bool": {
        const cb = h("input", { type: "checkbox", class: "h-4 w-4 accent-accent justify-self-start", aria: { label: f.label } });
        cb.checked = value === true;
        cb.addEventListener("change", () => setPath(draft, f.path, cb.checked));
        control = cb;
        break;
      }
      case "select": {
        const sel = h("select", { class: "input", aria: { label: f.label } });
        for (const [v, t] of f.options ?? []) {
          const o = h("option", { value: v }, t);
          if (v === value) o.selected = true;
          sel.append(o);
        }
        sel.addEventListener("change", () => setPath(draft, f.path, sel.value));
        control = sel;
        break;
      }
      case "number": {
        const inp = h("input", { type: "number", class: "input w-32", aria: { label: f.label } });
        inp.value = String(value ?? "");
        inp.addEventListener("input", () => {
          const n = Number(inp.value);
          inp.classList.toggle("invalid", !Number.isFinite(n) || n < 0);
          if (Number.isFinite(n) && n >= 0) setPath(draft, f.path, Math.round(n));
        });
        control = inp;
        break;
      }
      case "list": {
        const inp = h("input", { type: "text", class: "input font-mono", aria: { label: f.label } });
        inp.value = Array.isArray(value) ? value.join(" ") : "";
        inp.addEventListener("input", () => setPath(draft, f.path, inp.value.split(/\s+/).filter(Boolean)));
        control = inp;
        break;
      }
      case "dir":
      case "text": {
        const inp = h("input", { type: "text", class: "input min-w-0 flex-1", spellcheck: "false", aria: { label: f.label } });
        inp.value = typeof value === "string" ? value : "";
        // Optional fields become `null` when emptied.
        const nullable = value === null || !REQUIRED_TEXT.has(f.path);
        const clean = (v: string) => (f.kind === "dir" ? stripXcodeContainer(v.trim()) : v.trim());
        inp.addEventListener("input", () => setPath(draft, f.path, inp.value.trim() === "" && nullable ? null : clean(inp.value)));
        if (f.kind === "dir") inp.addEventListener("change", () => (inp.value = clean(inp.value)));
        if (f.kind === "dir") {
          const browse = h("button", { class: "btn btn-sm" }, "Browse…");
          browse.addEventListener("click", async () => {
            const dir = await this.ctx.run("Browse", () => this.ctx.backend.pickDirectory(f.label));
            if (dir) {
              inp.value = clean(dir);
              setPath(draft, f.path, inp.value);
            }
          });
          control = h("div", { class: "flex gap-2" }, inp, browse);
        } else control = inp;
        break;
      }
    }
    return [label, control];
  }
}
