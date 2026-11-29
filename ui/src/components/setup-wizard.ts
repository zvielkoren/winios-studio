/**
 * Guided setup: one place that walks from "no VM" to "building on the iPhone".
 *
 *   1. macOS VM        — create / recreate (VNC console) / start the container,
 *                        or, for a remote Mac, its SSH address
 *   2. Install macOS   — VNC console + short checklist (remote: Proxmox script +
 *                        Proxmox console), auto-detects SSH
 *   3. Connect         — macOS password once → SSH key (+ passwordless sudo)
 *   4. Developer tools — Homebrew, CocoaPods, Flutter, Xcode setup (automatic)
 *   5. iPhone          — share with WSL through one admin prompt
 *
 * Polls `guided_status` while open so finishing a manual step is picked up
 * without clicking anything.
 */

import type { AppConfig, AppEvent, GuidedStatus, ProvisionReport, SshTransport, StepOutcome } from "../types";
import type { AppContext } from "./context";
import { modal } from "./dialogs";
import { h, icon, ICONS } from "./dom";

type StepState = "done" | "active" | "waiting" | "error";

const POLL_MS = 5000;

/** Run on the Proxmox host to create the macOS VM (`deploy/proxmox/create-macos-vm.sh`). */
export const PROXMOX_COMMAND =
  "curl -fsSLO https://raw.githubusercontent.com/zvielkoren/winios-studio/main/deploy/proxmox/create-macos-vm.sh && bash create-macos-vm.sh";

/** Run on a Linux server with KVM + Docker (`deploy/docker-osx/compose.yaml`). */
export const DOCKER_OSX_COMMAND =
  "curl -fsSLO https://raw.githubusercontent.com/zvielkoren/winios-studio/main/deploy/docker-osx/compose.yaml && docker compose up -d";

/** Run next to Nginx Proxy Manager: SSH over WebSocket to the Mac (`deploy/ssh-bridge/compose.yaml`). */
export const SSH_BRIDGE_COMMAND =
  "curl -fsSLO https://raw.githubusercontent.com/zvielkoren/winios-studio/main/deploy/ssh-bridge/compose.yaml && MAC_SSH=<Mac IP>:22 docker compose up -d";

/** `host:port` → `[host, port]`; IPv6 hosts come back without brackets. */
export function splitAddress(address: string): [string, string] {
  const m = /^\[?(.*?)\]?:(\d+)$/.exec(address);
  return m ? [m[1] ?? address, m[2] ?? "22"] : [address, "22"];
}

const STATE_ICON: Record<StepState, [string, string]> = {
  done: [ICONS.check, "tone-ok"],
  active: [ICONS.bolt, "tone-busy"],
  waiting: [ICONS.info, "tone-idle"],
  error: [ICONS.warning, "tone-warn"],
};

/** Overall progress through the five steps (pure; unit-tested). */
export function wizardSteps(s: GuidedStatus, report: ProvisionReport | null): StepState[] {
  const sshUp = s.ssh === "needsKey" || s.ssh === "ready";
  const vm: StepState = s.remote ? (s.remoteAddress ? "done" : "active") : !s.containerExists || s.consolePublished === false ? "active" : s.vmPhase === "running" || s.vmPhase === "booting" ? "done" : "active";
  const macos: StepState = vm !== "done" ? "waiting" : sshUp ? "done" : "active";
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
  private hostKind: "proxmox" | "linux" | "mac" = "proxmox";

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

  /** Change `vm` settings (mode / address) and refresh. */
  private async saveVm(patch: Partial<AppConfig["vm"]>): Promise<void> {
    await this.act("Save macOS settings", async () => {
      const cfg = await this.ctx.backend.invoke("get_config", {});
      const saved = await this.ctx.backend.invoke("save_config", { config: { ...cfg, vm: { ...cfg.vm, ...patch } } });
      this.ctx.config = saved;
      return saved;
    });
  }

  private remoteCard(s: GuidedStatus, state: StepState): HTMLElement {
    const [curHost, curPort] = s.remoteAddress ? splitAddress(s.remoteAddress) : ["", "22"];
    const via = h("select", { class: "input w-auto", aria: { label: "Connect via" } });
    for (const [value, label] of [["cloudflareTunnel", "Cloudflare Tunnel / Nginx Proxy Manager (HTTPS, no open port)"], ["direct", "Direct SSH (LAN, VPN or forwarded port)"]] satisfies [SshTransport, string][]) {
      const o = h("option", { value }, label);
      o.selected = (s.cloudflareTunnel ? "cloudflareTunnel" : "direct") === value;
      via.append(o);
    }
    const host = h("input", { type: "text", class: "input w-56", aria: { label: "Remote Mac address" } });
    host.value = curHost;
    const port = h("input", { type: "number", class: "input w-24", placeholder: "22", aria: { label: "SSH port" } });
    port.value = curPort;
    const user = h("input", { type: "text", class: "input w-32", placeholder: "user", aria: { label: "macOS user" } });
    user.value = s.sshUser;
    const hint = this.note("");
    const sync = () => {
      const tunnel = via.value === "cloudflareTunnel";
      port.hidden = tunnel;
      host.placeholder = tunnel ? "mac-ssh.example.com" : "mac.example.com or 203.0.113.7";
      hint.textContent = tunnel
        ? "Enter the HTTPS hostname that leads to the Mac (a Cloudflare Tunnel hostname or a Nginx Proxy Manager proxy host). WinIOS carries SSH over it with cloudflared on this PC (Doctor installs it), so no SSH port is open."
        : "Enter an address and SSH port this PC can reach: a LAN IP, a VPN address, or a port your router forwards.";
    };
    via.addEventListener("change", sync);
    sync();
    const save = () => {
      const sshTransport = via.value as SshTransport;
      const sshHost = host.value.trim();
      const sshPort = sshTransport === "cloudflareTunnel" ? 22 : Number.parseInt(port.value, 10);
      if (!sshHost || !Number.isInteger(sshPort) || sshPort < 1 || sshPort > 65535) {
        this.ctx.toasts.show("warning", "Remote Mac", "Enter the Mac's address and a port between 1 and 65535");
        return;
      }
      void this.saveVm({ mode: "remote", sshTransport, sshHost, sshPort, sshUser: user.value.trim() || s.sshUser });
    };
    const local = h("button", { class: "btn btn-ghost btn-sm", on: { click: () => void this.saveVm({ mode: "local", sshTransport: "direct", sshHost: "127.0.0.1", sshPort: 50922 }) } }, "Use a VM on this PC instead");
    local.disabled = this.busy !== null;
    return this.card(
      1,
      "Remote Mac",
      state,
      this.note(
        state === "done"
          ? `WinIOS connects to ${s.remoteAddress ?? ""}${s.cloudflareTunnel ? " through Cloudflare Tunnel" : ""} as “${s.sshUser}”.`
          : "macOS runs on another machine: a Mac, or a macOS VM on your server.",
      ),
      h("div", { class: "flex flex-wrap items-center gap-2" }, via),
      hint,
      h("div", { class: "flex flex-wrap items-center gap-2" }, host, port, user, this.button(state === "done" ? "Update" : "Save", save, state !== "done")),
      h("div", {}, local),
    );
  }

  /** Steps to get macOS running on the chosen kind of machine. */
  private hostSteps(s: GuidedStatus): { steps: string[]; command: string | null } {
    const account = `Create the user account named “${s.sshUser}”, then System Settings → General → Sharing → turn on Remote Login.`;
    switch (this.hostKind) {
      case "proxmox":
        return {
          command: PROXMOX_COMMAND,
          steps: [
            "In the Proxmox host's shell (Datacenter → your node → Shell), run the command below. It downloads OpenCore and the macOS recovery image from Apple and creates the VM (macOS Tahoe 26 by default).",
            "Open the new VM's Console in Proxmox and start it. In the OpenCore menu choose the macOS recovery entry (not “EFI”).",
            "Disk Utility → erase the largest disk (APFS), quit Disk Utility, then Reinstall macOS onto it (1–2 hours). After each restart pick “macOS Installer”, finally the disk you erased.",
            account,
          ],
        };
      case "linux":
        return {
          command: DOCKER_OSX_COMMAND,
          steps: [
            "On a Linux server with KVM (/dev/kvm) and Docker, run the command below. It starts Docker-OSX with the settings WinIOS uses on this PC.",
            "Open the console over SSH: ssh -L 5999:localhost:5999 <server>, then point a VNC viewer at localhost:5999.",
            "In the boot menu choose “macOS Base System”, erase the largest disk (APFS) in Disk Utility, then Reinstall macOS onto it.",
            account,
          ],
        };
      case "mac":
        return {
          command: null,
          steps: [`On the Mac, sign in as “${s.sshUser}” (or enter your account name above), then System Settings → General → Sharing → turn on Remote Login.`],
        };
    }
  }

  /** Steps that make the Mac reachable from this PC. */
  private reachSteps(s: GuidedStatus): string[] {
    const linux = this.hostKind === "linux";
    const url = linux ? "<server IP>:50922" : "<Mac IP>:22";
    if (s.cloudflareTunnel) {
      const name = s.remoteAddress ? `“${splitAddress(s.remoteAddress)[0]}”` : "a hostname (e.g. mac-ssh.example.com)";
      return [
        `With Nginx Proxy Manager: on the Docker host next to NPM, run the SSH bridge command below with MAC_SSH=${url}. In NPM add a Proxy Host ${name} → http://<that host's IP>:8022 with “Websockets Support” on and an SSL certificate.`,
        `Or with only a Cloudflare Tunnel: in Zero Trust → Networks → Tunnels → your tunnel → Public hostnames, add ${name} with service type SSH and URL ${url}.`,
      ];
    }
    const target = linux ? "port 50922 of the Linux server" : "port 22 of the Mac";
    return [`Give the ${linux ? "server" : "Mac"} a fixed IP and make ${target} reachable from this PC: on the LAN, over a VPN, or through a router port forward (you entered ${s.remoteAddress ?? "none yet"}).`];
  }

  private serverCard(s: GuidedStatus, state: StepState): HTMLElement {
    if (state === "done") return this.card(2, "Set up macOS", state);
    const kinds = h("div", { class: "flex flex-wrap gap-1", role: "tablist" });
    for (const [kind, label] of [["proxmox", "Proxmox server"], ["linux", "Other Linux server"], ["mac", "A Mac"]] as const) {
      const selected = this.hostKind === kind;
      kinds.append(
        h(
          "button",
          {
            class: `btn btn-sm ${selected ? "btn-accent" : "btn-ghost"}`,
            role: "tab",
            aria: { selected: String(selected) },
            on: {
              click: () => {
                this.hostKind = kind;
                this.render();
              },
            },
          },
          label,
        ),
      );
    }
    const { steps, command } = this.hostSteps(s);
    const commandRow = (cmd: string, label: string) =>
      h(
        "div",
        { class: "flex items-center gap-2" },
        h("span", { class: "w-24 shrink-0 text-[11px] text-fg-3" }, label),
        h("code", { class: "min-w-0 flex-1 truncate rounded-md bg-black/20 px-2 py-1 font-mono text-[11px] text-fg-2", title: cmd }, cmd),
        this.button("Copy", () => void navigator.clipboard?.writeText(cmd)),
      );
    return this.card(
      2,
      "Set up macOS",
      state,
      kinds,
      h("ol", { class: "ml-5 list-decimal text-[12px] leading-relaxed text-fg-2" }, ...[...steps, ...this.reachSteps(s)].map((t) => h("li", {}, t))),
      command ? commandRow(command, this.hostKind === "proxmox" ? "Proxmox shell" : "Linux server") : null,
      s.cloudflareTunnel ? commandRow(SSH_BRIDGE_COMMAND, "SSH bridge (NPM)") : null,
      this.note("Once WinIOS's key is installed (next step), password login to the Mac is turned off, so only this PC's key can log in."),
      h("span", { class: "text-[11px] text-fg-3" }, "Waiting for SSH… checked every few seconds"),
    );
  }

  private vmCard(s: GuidedStatus, state: StepState): HTMLElement {
    if (s.remote) return this.remoteCard(s, state);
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
    if (s.remote) return this.serverCard(s, state);
    if (state === "done") return this.card(2, "Install macOS", state);
    const openBtn = s.vncViewer
      ? this.button("Open macOS console", () => void this.act("Open console", () => this.ctx.backend.invoke("guided_open_console", {})), true)
      : this.button("Install VNC viewer", () => void this.act("Install VNC viewer", () => this.ctx.backend.invoke("guided_install_vnc_viewer", {})), true);
    const steps = [
      "In the boot menu choose “macOS Base System” (not “EFI”, which stays on a black screen).",
      "Disk Utility → erase the largest disk (APFS), quit Disk Utility.",
      "Reinstall macOS onto that disk (about 1–2 hours, needs internet). It restarts a few times: pick “macOS Installer” in the boot menu each time, and finally the disk you erased.",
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
