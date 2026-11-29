/** Small, pure formatting helpers shared by the panels. */

import type {
  BuildStage,
  DeviceConnectionState,
  MirrorState,
  UsbLinkState,
  VmPhase,
} from "../types";

/** `1536` → `"1.5 KiB"`. */
export function formatBytes(bytes: number | null | undefined, decimals = 1): string {
  if (bytes === null || bytes === undefined || !Number.isFinite(bytes) || bytes < 0) return "—";
  const units = ["B", "KiB", "MiB", "GiB", "TiB"];
  let v = bytes;
  let u = 0;
  while (v >= 1024 && u < units.length - 1) {
    v /= 1024;
    u++;
  }
  return u === 0 ? `${Math.round(v)} B` : `${v.toFixed(decimals)} ${units[u]}`;
}

/** `83_450` → `"1:23"`, `4_000_000` → `"1:06:40"`. */
export function formatDuration(ms: number | null | undefined): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms) || ms < 0) return "—";
  const total = Math.floor(ms / 1000);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const ss = String(s).padStart(2, "0");
  return h > 0 ? `${h}:${String(m).padStart(2, "0")}:${ss}` : `${m}:${ss}`;
}

/** `12.345` → `"12.3%"`. */
export function formatPercent(p: number | null | undefined, decimals = 1): string {
  if (p === null || p === undefined || !Number.isFinite(p)) return "—";
  return `${p.toFixed(decimals)}%`;
}

/** Compact integer formatting: `12_345` → `"12.3k"`. */
export function formatCount(n: number): string {
  if (!Number.isFinite(n)) return "—";
  if (Math.abs(n) >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (Math.abs(n) >= 10_000) return `${(n / 1000).toFixed(1)}k`;
  return String(Math.round(n));
}

export const VM_PHASE_LABEL: Record<VmPhase, string> = {
  notInstalled: "Not installed",
  downloading: "Downloading",
  stopped: "Stopped",
  starting: "Starting",
  booting: "Booting macOS",
  running: "Running",
  stopping: "Stopping",
  error: "Error",
};

export const DEVICE_STATE_LABEL: Record<DeviceConnectionState, string> = {
  disconnected: "Disconnected",
  usbDetected: "USB detected",
  attachedToWsl: "Attached to WSL",
  unpaired: "Not trusted",
  ready: "Ready",
  error: "Error",
};

export const USB_STATE_LABEL: Record<UsbLinkState, string> = {
  notShared: "Not shared",
  shared: "Shared",
  attached: "Attached",
  detached: "Detached",
};

export const MIRROR_STATE_LABEL: Record<MirrorState, string> = {
  idle: "Idle",
  connecting: "Connecting",
  streaming: "Streaming",
  error: "Error",
};

export const BUILD_STAGE_LABEL: Record<BuildStage, string> = {
  queued: "Queued",
  syncingSources: "Sync",
  resolvingDependencies: "Deps",
  compiling: "Compile",
  linking: "Link",
  archiving: "Archive",
  exporting: "Export",
  signing: "Sign",
  deploying: "Deploy",
  completed: "Completed",
  failed: "Failed",
  cancelled: "Cancelled",
};

/** Long-form stage description for tooltips / status bar. */
export const BUILD_STAGE_TITLE: Record<BuildStage, string> = {
  queued: "Queued",
  syncingSources: "Syncing sources",
  resolvingDependencies: "Resolving dependencies",
  compiling: "Compiling",
  linking: "Linking",
  archiving: "Archiving",
  exporting: "Exporting IPA",
  signing: "Code signing",
  deploying: "Deploying to device",
  completed: "Completed",
  failed: "Failed",
  cancelled: "Cancelled",
};

/** Semantic tone for badges. */
export type Tone = "ok" | "warn" | "error" | "busy" | "idle";

export function vmTone(phase: VmPhase): Tone {
  switch (phase) {
    case "running":
      return "ok";
    case "error":
      return "error";
    case "starting":
    case "booting":
    case "stopping":
    case "downloading":
      return "busy";
    case "notInstalled":
      return "warn";
    case "stopped":
      return "idle";
  }
}

export function deviceTone(state: DeviceConnectionState): Tone {
  switch (state) {
    case "ready":
      return "ok";
    case "error":
      return "error";
    case "unpaired":
      return "warn";
    case "usbDetected":
    case "attachedToWsl":
      return "busy";
    case "disconnected":
      return "idle";
  }
}

export function usbTone(state: UsbLinkState): Tone {
  switch (state) {
    case "attached":
      return "ok";
    case "shared":
      return "busy";
    case "notShared":
      return "warn";
    case "detached":
      return "idle";
  }
}

export function mirrorTone(state: MirrorState): Tone {
  switch (state) {
    case "streaming":
      return "ok";
    case "connecting":
      return "busy";
    case "error":
      return "error";
    case "idle":
      return "idle";
  }
}
