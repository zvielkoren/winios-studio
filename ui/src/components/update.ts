/** App update check: title-bar badge + "Update available" dialog. */

import type { AppEvent, InstallProgress, UpdateStatus } from "../types";
import type { AppContext } from "./context";
import { modal } from "./dialogs";
import { h, icon, ICONS, setText } from "./dom";

/** `InstallProgress.component` used by `src-tauri/src/updates.rs`. */
export const UPDATE_COMPONENT = "app-update";

function humanSize(bytes: number): string {
  const units = ["B", "KB", "MB", "GB"];
  let v = bytes;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return i === 0 ? `${bytes} B` : `${v.toFixed(1)} ${units[i]}`;
}

/** Owns the title-bar update badge and the update dialog. */
export class UpdateController {
  /** Title-bar element (hidden until an update is found). */
  readonly el: HTMLElement;
  private readonly badge: HTMLButtonElement;
  private readonly badgeLabel: HTMLElement;
  private status: UpdateStatus | null = null;
  private root: HTMLElement | null = null;
  private progressText: HTMLElement | null = null;
  private progressBar: HTMLElement | null = null;
  private installBtn: HTMLButtonElement | null = null;
  private installing = false;

  constructor(private readonly ctx: AppContext) {
    this.badgeLabel = h("span", {}, "Update available");
    this.badge = h(
      "button",
      { class: "btn btn-sm btn-accent hidden", title: "A new version of WinIOS Studio is available", on: { click: () => this.open() } },
      icon(ICONS.download, 12),
      this.badgeLabel,
    );
    const checkBtn = h(
      "button",
      { class: "btn btn-ghost btn-sm", title: "Check for updates", aria: { label: "Check for updates" }, on: { click: () => void this.check(true) } },
      icon(ICONS.rebuild, 12),
    );
    this.el = h("div", { class: "flex items-center gap-1.5" }, this.badge, checkBtn);
  }

  /** Check GitHub Releases. `force = false` respects the configured interval. */
  async check(force: boolean): Promise<void> {
    const status = force
      ? await this.ctx.run("Check for updates", () => this.ctx.backend.invoke("check_for_updates", { force }))
      : await this.ctx.backend.invoke("check_for_updates", { force }).catch(() => undefined); // silent on startup
    if (!status) return;
    this.status = status;
    const latest = status.latest;
    const show = status.updateAvailable && latest !== null && (force || !status.skipped);
    this.badge.classList.toggle("hidden", !show);
    if (show && latest) {
      setText(this.badgeLabel, `Update ${latest.version}`);
      if (force) this.open();
      else this.ctx.toasts.show("info", "Update available", `WinIOS Studio ${latest.version} is ready to install.`);
    } else if (force) {
      this.ctx.toasts.show(
        "success",
        "You're up to date",
        latest ? `WinIOS Studio ${status.currentVersion} is the latest release.` : `No releases published yet (running ${status.currentVersion}).`,
      );
    }
  }

  /** Forward `installProgress` events for the app update into the dialog. */
  onEvent(ev: AppEvent): void {
    if (ev.type !== "installProgress" || ev.payload.component !== UPDATE_COMPONENT) return;
    this.renderProgress(ev.payload);
  }

  private renderProgress(p: InstallProgress): void {
    if (!this.progressText || !this.progressBar) return;
    this.progressText.textContent = p.percent !== null ? `${p.message} — ${Math.round(p.percent)}%` : p.message;
    this.progressBar.style.width = `${p.percent ?? 0}%`;
  }

  open(): void {
    const latest = this.status?.latest;
    if (this.root || !this.status || !latest) return;
    const inst = latest.installer;
    const notes = latest.notes.trim() || "No release notes.";
    this.progressText = h("div", { class: "text-[11px] text-fg-3" });
    this.progressBar = h("div", { class: "h-full rounded bg-accent transition-[width]", style: { width: "0%" } });
    const body = h(
      "div",
      { class: "flex flex-col gap-3" },
      h(
        "div",
        { class: "text-[13px]" },
        "WinIOS Studio ",
        h("b", {}, latest.version),
        ` is available — you have ${this.status.currentVersion}.`,
        latest.prerelease ? h("span", { class: "ml-2 text-[11px] tone-warn" }, "pre-release") : null,
      ),
      h("pre", { class: "max-h-64 overflow-y-auto whitespace-pre-wrap rounded-md bg-black/20 p-3 font-mono text-[11px] text-fg-2" }, notes),
      h(
        "div",
        { class: "text-[11px] text-fg-3" },
        inst ? `Installer: ${inst.name} (${humanSize(inst.size)})${inst.sha256 ? " · SHA-256 verified before launch" : " · no checksum published — install is refused"}` : "This release has no Windows installer attached.",
      ),
      h("div", { class: "text-[11px] text-fg-3 select-text" }, latest.htmlUrl),
      h("div", { class: "h-1.5 overflow-hidden rounded bg-black/25" }, this.progressBar),
      this.progressText,
    );
    this.installBtn = h("button", { class: "btn btn-accent", on: { click: () => void this.install() } }, icon(ICONS.download, 14), "Download & install");
    this.installBtn.disabled = !inst || !inst.sha256;
    const skip = h("button", { class: "btn", on: { click: () => void this.skip(latest.version) } }, "Skip this version");
    const later = h("button", { class: "btn btn-ghost", on: { click: () => this.close() } }, "Later");
    const footer = h("div", { class: "flex w-full items-center gap-2" }, skip, h("div", { class: "flex-1" }), later, this.installBtn);
    this.root = modal("Update WinIOS Studio", body, footer, () => this.close());
    document.body.append(this.root);
  }

  close(): void {
    if (this.installing) return;
    this.root?.remove();
    this.root = null;
  }

  private async skip(version: string): Promise<void> {
    const cfg = await this.ctx.run("Skip update", () => this.ctx.backend.invoke("skip_update", { version }));
    if (!cfg) return;
    this.ctx.config = cfg;
    this.badge.classList.add("hidden");
    this.ctx.toasts.show("info", "Update skipped", `You won't be reminded about ${version}. Use the refresh button to check again.`);
    this.close();
  }

  private async install(): Promise<void> {
    if (this.installing || !this.installBtn) return;
    this.installing = true;
    this.installBtn.disabled = true;
    const result = await this.ctx.run("Install update", () => this.ctx.backend.invoke("install_update", {}));
    this.installing = false;
    if (!result) {
      this.installBtn.disabled = false;
      return;
    }
    if (!result.updateAvailable) {
      this.ctx.toasts.show("success", "Already up to date", "No newer release was found.");
      this.close();
    } else if (this.ctx.backend.isMock) {
      this.ctx.toasts.show("info", "Demo mode", "The installer would start now and WinIOS Studio would close.");
      this.close();
    }
    // Real backend: the installer is running and the app exits shortly.
  }
}
