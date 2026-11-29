/**
 * Guided setup: one place that walks from "no VM" to "building on the iPhone".
 *
 *   1. macOS VM        — create / recreate (VNC console) / start the container
 *   2. Install macOS   — VNC console + short checklist, auto-detects SSH
 *   3. Connect         — macOS password once → SSH key (+ passwordless sudo)
 *   4. Developer tools — Homebrew, CocoaPods, Flutter, Xcode setup (automatic)
 *   5. iPhone          — share with WSL through one admin prompt
 *
 * Polls `guided_status` while open so finishing a manual step is picked up
 * without clicking anything.
 */

import type { AppEvent, GuidedStatus, ProvisionReport, StepOutcome } from "../types";
import type { AppContext } from "./context";
import { modal } from "./dialogs";
import { h, icon, ICONS } from "./dom";

type StepState = "done" | "active" | "waiting" | "error";

const POLL_MS = 5000;

const STATE_ICON: Record<StepState, [string, string]> = {
  done: [ICONS.check, "tone-ok"],
  active: [ICONS.bolt, "tone-busy"],
  waiting: [ICONS.info, "tone-idle"],
  error: [ICONS.warning, "tone-warn"],
};

/** Overall progress through the five steps (pure; unit-tested). */
export function wizardSteps(s: GuidedStatus, report: ProvisionReport | null): StepState[] {
  const vm: StepState = !s.containerExists || s.consolePublished === false ? "active" : s.vmPhase === "running" || s.vmPhase === "booting" ? "done" : "active";
  const macos: StepState = vm !== "done" ? "waiting" : s.ssh === "needsKey" || s.ssh === "ready" ? "done" : "active";
  const connect: StepState = macos !== "done" ? "waiting" : s.ssh === "ready" && s.keyConfigured ? "done" : "active";
  const tools: StepState =
    connect !== "done" ? "waiting" : report === null ? "active" : report.steps.every((x) => isDone(x.outcome)) ? "done" : report.steps.some((x) => x.outcome.state === "failed") ? "error" : "active";
  const phone: StepState = s.iphones.some((d) => d.state === "attached") ? "done" : s.iphones.length ? "active" : "waiting";
  return [vm, macos, connect, tools, phone];
}

export function isDone(o: StepOutcome): boolean {
  return o.state === "alreadyDone" || o.state === "installed";
}

const OUTCOME_LABEL: Record<StepOutcome["state"], [string, string]> = {
  alreadyDone: ["✓ ready", "tone-ok"],
  installed: ["✓ installed", "tone-ok"],
  needsUser: ["needs you", "tone-warn"],
  blocked: ["waiting", "tone-idle"],
  failed: ["failed", "tone-error"],
};

export class SetupWizard {
  private root: HTMLElement | null = null;
  private body: HTMLElement | null = null;
  private status: GuidedStatus | null = null;
  private report: ProvisionReport | null = null;
  private busy: string | null = null;
  private live = new Map<string, string>();
  private timer: ReturnType<typeof setInterval> | null = null;
  private password = "";
  private grantSudo = true;

  constructor(private readonly ctx: AppContext) {}

  async open(): Promise<void> {
    if (this.root) return;
    this.body = h("div", { class: "flex flex-col gap-3" }, h("div", { class: "text-[12px] text-fg-3" }, "Checking your setup…"));
    const close = h("button", { class: "btn", on: { click: () => this.close() } }, "Close");
    const refresh = h("button", { class: "btn btn-ghost", on: { click: () => void this.refresh() } }, icon(ICONS.rebuild, 14), "Refresh");
    const footer = h(
      "div",
      { class: "flex w-full items-center gap-2" },
      h("div", { class: "text-[11px] text-fg-3" }, "macOS runs on Apple hardware only under Apple's license — you are responsible for compliance."),
      h("div", { class: "flex-1" }),
      refresh,
      close,
    );
    this.root = modal("Guided setup", this.body, footer, () => this.close());
    document.body.append(this.root);
    await this.refresh();
    this.timer = setInterval(() => {
      if (!this.busy) void this.refresh(true);
    }, POLL_MS);
  }

  close(): void {
    if (this.timer) clearInterval(this.timer);
    this.timer = null;
    this.root?.remove();
    this.root = null;
    this.password = "";
  }

  /** Live progress lines for provisioning (`guest-*` components). */
  onEvent(ev: AppEvent): void {
    if (ev.type !== "installProgress" || !this.root) return;
    const c = ev.payload.component;
    if (!c.startsWith("guest-") && c !== "docker-osx-image" && c !== "macos-recovery" && c !== "docker-osx-container" && c !== "vnc-viewer") return;
    this.live.set(c, ev.payload.percent !== null && !ev.payload.done ? `${ev.payload.message} (${Math.round(ev.payload.percent)}%)` : ev.payload.message);
    this.render();
  }

  private async refresh(quiet = false): Promise<void> {
    const s = quiet
      ? await this.ctx.backend.invoke("guided_status", {}).catch(() => null)
      : await this.ctx.run("Setup status", () => this.ctx.backend.invoke("guided_status", {}));
    if (!s || !this.root) return;
    this.status = s;
    this.render();
  }

  private async act<T>(label: string, fn: () => Promise<T>): Promise<T | undefined> {
    this.busy = label;
    this.render();
    const r = await this.ctx.run(label, fn);
    this.busy = null;
    await this.refresh(true);
    return r;
  }

  private render(): void {
    const s = this.status;
    if (!this.body || !s) return;
    const states = wizardSteps(s, this.report);
    const cards = [
      this.vmCard(s, states[0] ?? "waiting"),
      this.macosCard(s, states[1] ?? "waiting"),
      this.connectCard(s, states[2] ?? "waiting"),
      this.toolsCard(states[3] ?? "waiting"),
      this.phoneCard(s, states[4] ?? "waiting"),
    ];
    const warnings = s.warnings.map((w) => h("div", { class: "rounded-md bg-black/20 px-3 py-2 text-[11px] tone-warn" }, w));
    // Keep a focused password field alive across re-renders.
    const focused = document.activeElement;
    if (focused instanceof HTMLInputElement && focused.type === "password" && this.body.contains(focused)) return;
    this.body.replaceChildren(...warnings, ...cards);
  }

  private card(n: number, title: string, state: StepState, ...content: (HTMLElement | string | null)[]): HTMLElement {
    const [glyph, tone] = STATE_ICON[state];
    return h(
      "section",
      { class: `flex flex-col gap-2 rounded-lg border border-stroke p-3 ${state === "waiting" ? "opacity-60" : ""}` },
      h(
        "div",
        { class: "flex items-center gap-2" },
        h("span", { class: `shrink-0 ${tone}` }, icon(glyph, 16)),
        h("div", { class: "font-semibold" }, `${n}. ${title}`),
        state === "done" ? h("span", { class: "badge tone-ok ml-auto" }, "Done") : null,
      ),
      ...(state === "waiting" ? [] : content),
    );
  }

  private button(label: string, run: () => void, primary = false): HTMLButtonElement {
    const b = h("button", { class: `btn btn-sm ${primary ? "btn-accent" : ""}`, on: { click: run } }, label);
    b.disabled = this.busy !== null;
    return b;
  }

  private note(text: string): HTMLElement {
    return h("div", { class: "text-[12px] leading-relaxed text-fg-2" }, text);
  }

  private liveLines(prefix: string[]): HTMLElement | null {
    const lines = [...this.live.entries()].filter(([k]) => prefix.some((p) => k.startsWith(p))).map(([, v]) => v);
    return lines.length ? h("div", { class: "rounded-md bg-black/20 p-2 font-mono text-[11px] text-fg-3" }, ...lines.slice(-6).map((l) => h("div", { class: "truncate" }, l))) : null;
  }

  private vmCard(s: GuidedStatus, state: StepState): HTMLElement {
    const busy = this.busy === "Create VM" ? this.note("Downloading Docker-OSX and the macOS recovery image from Apple — this can take a while…") : null;
    const live = this.liveLines(["docker-osx", "macos-recovery"]);
    if (!s.containerExists) {
      return this.card(1, "macOS VM", state, this.note("Creates the Docker-OSX container and downloads macOS from Apple's recovery servers."), busy, live, h("div", {}, this.button("Create VM", () => void this.act("Create VM", () => this.ctx.backend.invoke("guided_recreate_vm", {})), true)));
    }
    if (s.consolePublished === false) {
      return this.card(
        1,
        "macOS VM",
        state,
        this.note("This VM was created before the VNC console existed, so macOS can't be installed. Recreating it erases the unfinished install inside it."),
        busy,
        live,
        h(
          "div",
          {},
          this.button(
            "Recreate VM",
            () => {
              if (window.confirm("Delete the current macOS VM (and anything installed in it) and create a new one?")) void this.act("Create VM", () => this.ctx.backend.invoke("guided_recreate_vm", {}));
            },
            true,
          ),
        ),
      );
    }
    if (state !== "done") {
      return this.card(1, "macOS VM", state, this.note(`The VM is ${s.vmPhase}.`), h("div", {}, this.button("Start VM", () => void this.act("Start VM", () => this.ctx.backend.invoke("guided_boot_vm", {})), true)));
    }
    return this.card(1, "macOS VM", state);
  }

  private macosCard(s: GuidedStatus, state: StepState): HTMLElement {
    if (state === "done") return this.card(2, "Install macOS", state);
    const openBtn = s.vncViewer
      ? this.button("Open macOS console", () => void this.act("Open console", () => this.ctx.backend.invoke("guided_open_console", {})), true)
      : this.button("Install VNC viewer", () => void this.act("Install VNC viewer", () => this.ctx.backend.invoke("guided_install_vnc_viewer", {})), true);
    const steps = [
      "In the boot menu choose “macOS Base System”.",
      "Disk Utility → erase the largest disk (APFS), quit Disk Utility.",
      "Reinstall macOS onto that disk (about 30–60 minutes; it restarts a few times).",
      `Create the user account named “${s.sshUser}” (or change the user in Settings → macOS VM).`,
      "System Settings → General → Sharing → turn on Remote Login.",
    ];
    return this.card(
      2,
      "Install macOS",
      state,
      this.note(`Apple's installer has no unattended mode, so this is the one part you click through. The console is at ${s.vncAddress}.`),
      h("ol", { class: "ml-5 list-decimal text-[12px] leading-relaxed text-fg-2" }, ...steps.map((t) => h("li", {}, t))),
      h("div", { class: "flex items-center gap-2" }, openBtn, h("span", { class: "text-[11px] text-fg-3" }, "Waiting for Remote Login… checked every few seconds")),
      this.liveLines(["vnc-viewer"]),
    );
  }

  private connectCard(s: GuidedStatus, state: StepState): HTMLElement {
    if (state === "done") return this.card(3, "Connect WinIOS to macOS", state);
    const pw = h("input", { type: "password", class: "input w-64", placeholder: `Password of “${s.sshUser}”`, autocomplete: "off", aria: { label: "macOS password" } });
    pw.value = this.password;
    pw.addEventListener("input", () => (this.password = pw.value));
    const sudo = h("input", { type: "checkbox", class: "h-4 w-4 accent-accent", aria: { label: "Allow admin commands without a password" } });
    sudo.checked = this.grantSudo;
    sudo.addEventListener("change", () => (this.grantSudo = sudo.checked));
    const connect = () => {
      const password = this.password;
      this.password = "";
      void this.act("Connect to macOS", () => this.ctx.backend.invoke("guided_authorize", { password, grantSudo: this.grantSudo })).then((cfg) => {
        if (cfg) this.ctx.config = cfg;
      });
    };
    pw.addEventListener("keydown", (e) => {
      if (e.key === "Enter") connect();
    });
    return this.card(
      3,
      "Connect WinIOS to macOS",
      state,
      this.note("Your macOS password is used once to install a WinIOS SSH key in the VM. It is not saved anywhere."),
      h("div", { class: "flex items-center gap-2" }, pw, this.button("Connect", connect, true)),
      h("label", { class: "flex items-center gap-2 text-[12px] text-fg-2" }, sudo, "Let WinIOS run admin commands in the VM without asking (needed to install Homebrew and set up Xcode)"),
    );
  }

  private toolsCard(state: StepState): HTMLElement {
    const r = this.report;
    const rows = r
      ? h(
          "div",
          { class: "flex flex-col gap-1" },
          ...r.steps.map((x) => {
            const [label, tone] = OUTCOME_LABEL[x.outcome.state];
            const detail = "detail" in x.outcome ? x.outcome.detail : "";
            return h(
              "div",
              { class: "flex flex-col text-[12px]" },
              h("div", { class: "flex items-center gap-2" }, h("span", { class: "w-48 text-fg-2" }, x.title), h("span", { class: `text-[11px] ${tone}` }, label)),
              detail ? h("div", { class: "ml-2 whitespace-pre-wrap text-[11px] text-fg-3" }, detail) : null,
            );
          }),
        )
      : null;
    const run = this.button(r ? "Check again" : "Install developer tools", () => void this.act("Install developer tools", async () => {
      this.report = await this.ctx.backend.invoke("guided_provision", {});
      return this.report;
    }), true);
    return this.card(
      4,
      "Developer tools in macOS",
      state,
      r ? null : this.note("Installs Command Line Tools, Homebrew, CocoaPods and Flutter, then sets up Xcode. Xcode itself must come from the App Store inside the VM (Apple ID sign-in)."),
      this.busy === "Install developer tools" ? this.liveLines(["guest-"]) : null,
      rows,
      state === "done" ? null : h("div", {}, run),
    );
  }

  private phoneCard(s: GuidedStatus, state: StepState): HTMLElement {
    if (state === "done") return this.card(5, "iPhone", state, this.note(s.iphones.map((d) => `${d.description} (${d.busid}) — attached to WSL`).join("\n")));
    if (!s.iphones.length) return this.card(5, "iPhone", "active", this.note("Connect the iPhone with a USB cable, unlock it and tap “Trust”."));
    return this.card(
      5,
      "iPhone",
      state,
      this.note(`Found ${s.iphones.map((d) => `${d.busid} (${d.state === "notShared" ? "not shared" : d.state})`).join(", ")}. Sharing it with WSL needs administrator rights once — Windows will ask.`),
      h("div", {}, this.button("Share iPhone", () => void this.act("Share iPhone", () => this.ctx.backend.invoke("guided_share_iphone", {})), true)),
    );
  }
}
