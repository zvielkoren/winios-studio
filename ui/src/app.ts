/**
 * Composition root: builds the 3-column studio layout, wires backend events
 * into the store / log store / audio graph, and installs keyboard shortcuts.
 */

import { ActionsPanel } from "./components/actions-panel";
import { AudioGraph } from "./components/audio-graph";
import { makeRunner, type AppContext } from "./components/context";
import { DoctorDialog, SettingsDialog } from "./components/dialogs";
import { h, icon, ICONS } from "./components/dom";
import { MirrorPanel } from "./components/mirror-panel";
import { StatusBar } from "./components/status-bar";
import { SyslogView } from "./components/syslog-view";
import { Toasts } from "./components/toasts";
import { SetupWizard } from "./components/setup-wizard";
import { UpdateController } from "./components/update";
import type { Backend } from "./ipc";
import { LogStore } from "./lib/log-store";
import { initialState, reduceAll } from "./lib/reducer";
import { Store } from "./lib/store";
import type { AppConfig, AppEvent, SyslogEntry } from "./types";

export async function mountApp(root: HTMLElement, backend: Backend): Promise<void> {
  const toasts = new Toasts();
  const nav: AppContext["nav"] = { settings: () => {}, doctor: () => {}, setup: () => {}, useUsbMirror: () => {} };
  const ctx: AppContext = {
    backend,
    store: new Store(initialState()),
    logs: new LogStore(50_000),
    toasts,
    config: null,
    buildRequest: { kind: "flutter", configuration: "debug", projectDir: null, clean: false },
    run: makeRunner(toasts, () => ctx),
    nav,
  };

  // Threshold: optimistic local value, persisted through `set_threshold`.
  let thresholdSeq = 0;
  const graph = new AudioGraph({
    initialThresholdDb: -30,
    onThresholdChange: (db, final) => {
      actions.refreshThreshold();
      const seq = ++thresholdSeq;
      void ctx.run("Set threshold", () => backend.invoke("set_threshold", { db })).then((applied) => {
        if (final && applied !== undefined && seq === thresholdSeq) graph.setThreshold(applied);
      });
    },
  });

  const mirror = new MirrorPanel(ctx);
  const syslog = new SyslogView(ctx);
  const doctor = new DoctorDialog(ctx);
  const applyConfig = (cfg: AppConfig) => {
    ctx.config = cfg;
    ctx.logs.setCapacity(cfg.telemetry.maxBufferedEntries);
    ctx.buildRequest = { ...ctx.buildRequest, projectDir: cfg.build.projectDir };
  };
  const settings = new SettingsDialog(ctx, applyConfig);
  nav.settings = () => void settings.open();
  nav.doctor = () => doctor.open();
  const wizard = new SetupWizard(ctx);
  nav.setup = () => void wizard.open();
  nav.useUsbMirror = () =>
    void (async () => {
      const cfg = ctx.config ?? (await ctx.run("Load settings", () => backend.invoke("get_config", {})));
      if (!cfg) return;
      const next: AppConfig = { ...cfg, mirror: { ...cfg.mirror, backend: "usbScreenshot" } };
      const saved = await ctx.run("Save settings", () => backend.invoke("save_config", { config: next }));
      if (!saved) return;
      applyConfig(saved);
      toasts.show("info", "Mirror backend: USB screenshots", "Change it any time in Settings → Mirror.");
      await mirror.start();
    })();
  const actions = new ActionsPanel(ctx, {
    openDoctor: () => doctor.open(),
    openSettings: () => void settings.open(),
    openSetup: () => void wizard.open(),
    thresholdDb: () => graph.threshold,
  });
  const status = new StatusBar(ctx);
  const updates = new UpdateController(ctx);

  const titleBar = h(
    "div",
    { class: "flex h-10 shrink-0 items-center gap-3 px-4" },
    h("div", { class: "flex h-6 w-6 items-center justify-center rounded-md bg-accent text-white" }, icon(ICONS.phone, 14)),
    h("div", { class: "font-display text-[13px] font-semibold tracking-wide" }, "WinIOS Studio"),
    h("div", { class: "text-[11px] text-fg-3" }, "Build · Sign · Deploy · Mirror — iOS from Windows"),
    h("div", { class: "flex-1" }),
    h("span", { class: "kbd" }, "Ctrl+F"),
    h("span", { class: "text-[11px] text-fg-3" }, "search logs"),
    updates.el,
  );

  const center = h(
    "div",
    { class: "grid min-h-0 min-w-0 grid-rows-[minmax(220px,38%)_1fr] gap-3" },
    graph.el,
    syslog.el,
  );

  const layout = h(
    "div",
    { class: "flex h-full flex-col" },
    titleBar,
    h(
      "main",
      { class: "grid min-h-0 flex-1 grid-cols-[minmax(300px,24%)_minmax(0,1fr)_minmax(300px,22%)] gap-3 px-3 pb-3" },
      mirror.el,
      center,
      actions.el,
    ),
    status.el,
  );
  root.replaceChildren(layout, toasts.el);

  // --- Events -----------------------------------------------------------------
  const onEvents = (events: AppEvent[]) => {
    let syslogBatch: SyslogEntry[] | null = null;
    const stateEvents: AppEvent[] = [];
    for (const ev of events) {
      switch (ev.type) {
        case "syslog":
          (syslogBatch ??= []).push(ev.payload);
          break;
        case "audioTelemetry":
          graph.push(ev.payload);
          stateEvents.push(ev);
          break;
        case "notification":
          toasts.show(ev.payload.level, ev.payload.title, ev.payload.message);
          break;
        case "installProgress":
          updates.onEvent(ev);
          wizard.onEvent(ev);
          stateEvents.push(ev);
          break;
        default:
          stateEvents.push(ev);
      }
    }
    if (syslogBatch) {
      const visible = ctx.logs.append(syslogBatch);
      syslog.onAppended(visible);
      status.addSyslog(syslogBatch.length);
    }
    if (stateEvents.length) ctx.store.update((s) => reduceAll(s, stateEvents));
  };
  await backend.subscribe(onEvents, (skipped) => status.addDropped(skipped));

  // --- Shortcuts ---------------------------------------------------------------
  window.addEventListener(
    "keydown",
    (e) => {
      const key = e.key.toLowerCase();
      if (e.ctrlKey && !e.shiftKey && !e.altKey && key === "r") {
        e.preventDefault(); // never reload the webview
        void actions.hotReload();
      } else if (e.ctrlKey && e.shiftKey && key === "b") {
        e.preventDefault();
        void actions.rebuildAndDeploy();
      } else if (e.ctrlKey && !e.shiftKey && key === "f") {
        e.preventDefault();
        syslog.focusSearch();
      } else if (e.key === "F5") {
        e.preventDefault();
      }
    },
    { capture: true },
  );

  // --- Initial state -------------------------------------------------------------
  const cfg = await ctx.run("Load config", () => backend.invoke("get_config", {}));
  if (cfg) {
    applyConfig(cfg);
    graph.setThreshold(cfg.telemetry.defaultThresholdDb);
    actions.refreshThreshold();
  }
  const runtime = await ctx.run("Runtime status", () => backend.invoke("get_runtime_status", {}));
  if (runtime) {
    graph.setThreshold(runtime.thresholdDb);
    syslog.setStreaming(runtime.syslogRunning);
    ctx.store.update((s) => ({ ...s, mirror: runtime.mirror }));
  }
  const [vm, devices] = await Promise.all([
    backend.invoke("vm_status", {}).catch(() => null),
    backend.invoke("list_devices", {}).catch(() => null),
  ]);
  if (vm) ctx.store.update((s) => ({ ...s, vm }));
  const first = devices?.ios[0];
  if (first) {
    ctx.store.update((s) => ({
      ...s,
      device: { udid: first.udid, state: "ready", info: first, message: null },
      deviceInfo: first,
    }));
  }
  for (const w of devices?.warnings ?? []) toasts.show("warning", "Devices", w);

  // Nudge towards guided setup until macOS is reachable with the WinIOS key.
  void backend
    .invoke("guided_status", {})
    .then((g) => {
      if (!(g.ssh === "ready" && g.keyConfigured)) {
        toasts.show("info", "Finish setting up", "macOS isn't ready for builds yet — guided setup takes you through the remaining steps.", 12000, { label: "Open guided setup", run: () => void wizard.open() });
      }
    })
    .catch(() => undefined);

  // Respects updates.checkOnStartup / checkIntervalHours; silent on failure.
  void updates.check(false);

  // Demo mode: start the stream and VM automatically so the studio comes alive.
  if (backend.isMock) {
    await ctx.run("Start syslog", () => backend.invoke("start_syslog", { filter: null, udid: null }));
    syslog.setStreaming(true);
    void ctx.run("Start VM", () => backend.invoke("vm_start", {}));
    void mirror.start();
  }
}
