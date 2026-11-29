/**
 * Pure event reducer: folds backend `AppEvent`s into the studio's view state.
 * High-rate syslog entries are *not* stored here (they live in `LogStore`);
 * the reducer only counts them. Audio frames update the metrics card while
 * the raw samples go to the graph's ring buffers.
 */

import {
  BUILD_STAGE_ORDER,
  isTerminalStage,
  type AppEvent,
  type BuildStage,
  type DeviceInfo,
  type DeviceStatus,
  type DoctorCheck,
  type InstallProgress,
  type MirrorStatus,
  type UsbLinkStatus,
  type VmState,
  type VmTelemetry,
} from "../types";

/** Max CPU samples kept for the sparkline. */
export const CPU_HISTORY = 60;
/** Max build console lines kept. */
export const BUILD_LOG_LINES = 500;

export interface BuildView {
  buildId: string | null;
  stage: BuildStage | null;
  percent: number | null;
  message: string;
  /** Wall-clock ms when the current build was first seen. */
  startedAt: number | null;
  /** Wall-clock ms when it reached a terminal stage. */
  finishedAt: number | null;
  /** Furthest non-terminal stage reached (for the stepper). */
  furthest: BuildStage | null;
  /** Stage active when the pipeline failed. */
  failedAt: BuildStage | null;
  log: { line: string; isStderr: boolean }[];
}

export interface AudioView {
  peakDb: number | null;
  rmsDb: number | null;
  noiseFloorDb: number | null;
  /** Threshold reported by the device (the UI's draggable value is separate). */
  deviceThresholdDb: number | null;
  transientCount: number;
  lastTransient: { label: string; magnitudeDb: number | null; at: number } | null;
  counters: Record<string, number>;
  frames: number;
  /** Max peak seen since the last reset. */
  maxPeakDb: number | null;
}

export interface StudioState {
  vm: VmState;
  vmTelemetry: VmTelemetry | null;
  cpuHistory: number[];
  device: DeviceStatus;
  /** Last known info per udid (survives disconnect events without info). */
  deviceInfo: DeviceInfo | null;
  usb: UsbLinkStatus | null;
  build: BuildView;
  signMessage: string | null;
  deployMessage: { message: string; percent: number | null } | null;
  mirror: MirrorStatus;
  audio: AudioView;
  syslogTotal: number;
  doctor: Record<string, DoctorCheck>;
  install: Record<string, InstallProgress>;
}

export function initialBuild(): BuildView {
  return {
    buildId: null,
    stage: null,
    percent: null,
    message: "Idle",
    startedAt: null,
    finishedAt: null,
    furthest: null,
    failedAt: null,
    log: [],
  };
}

export function initialAudio(): AudioView {
  return {
    peakDb: null,
    rmsDb: null,
    noiseFloorDb: null,
    deviceThresholdDb: null,
    transientCount: 0,
    lastTransient: null,
    counters: {},
    frames: 0,
    maxPeakDb: null,
  };
}

export function initialState(): StudioState {
  return {
    vm: { phase: "stopped", message: null },
    vmTelemetry: null,
    cpuHistory: [],
    device: { udid: null, state: "disconnected", info: null, message: null },
    deviceInfo: null,
    usb: null,
    build: initialBuild(),
    signMessage: null,
    deployMessage: null,
    mirror: { state: "idle", fps: 0, width: 0, height: 0, latencyMs: null, message: null },
    audio: initialAudio(),
    syslogTotal: 0,
    doctor: {},
    install: {},
  };
}

/** Rank of a stage in `BuildStage::ORDER` (-1 for terminal stages). */
export function stageRank(stage: BuildStage | null): number {
  return stage ? BUILD_STAGE_ORDER.indexOf(stage) : -1;
}

function reduceBuild(prev: BuildView, ev: Extract<AppEvent, { type: "buildProgress" }>["payload"], now: number): BuildView {
  const sameBuild = prev.buildId === ev.buildId;
  // A new build id, or a fresh `queued` after a finished run, restarts the view.
  const restart = !sameBuild || (ev.stage === "queued" && prev.stage !== null && isTerminalStage(prev.stage));
  const base: BuildView = restart
    ? { ...initialBuild(), buildId: ev.buildId, startedAt: now }
    : { ...prev };
  // Deploy steps after a pipeline-level `completed` continue the same run.
  if (!restart && prev.stage && isTerminalStage(prev.stage) && !isTerminalStage(ev.stage)) {
    base.finishedAt = null;
    base.failedAt = null;
  }
  base.stage = ev.stage;
  base.percent = ev.percent;
  base.message = ev.message;
  if (!isTerminalStage(ev.stage)) {
    if (stageRank(ev.stage) > stageRank(base.furthest)) base.furthest = ev.stage;
  } else {
    base.finishedAt = now;
    if (ev.stage === "failed" || ev.stage === "cancelled") base.failedAt = base.furthest;
    if (ev.stage === "completed") base.percent = 100;
  }
  return base;
}

/**
 * Apply one event. Returns the same object when nothing changed so callers can
 * skip re-rendering.
 */
export function reduce(state: StudioState, event: AppEvent, now: number = Date.now()): StudioState {
  switch (event.type) {
    case "vmState":
      return { ...state, vm: event.payload };
    case "vmTelemetry": {
      const cpuHistory = [...state.cpuHistory, event.payload.cpuPercent];
      if (cpuHistory.length > CPU_HISTORY) cpuHistory.splice(0, cpuHistory.length - CPU_HISTORY);
      return { ...state, vmTelemetry: event.payload, cpuHistory };
    }
    case "deviceStatus": {
      // Keep the last known info so the panel can still show the device name
      // while it reconnects; a different udid invalidates it.
      const sameDevice = event.payload.udid === null || event.payload.udid === state.deviceInfo?.udid;
      const info = event.payload.info ?? (sameDevice ? state.deviceInfo : null);
      return { ...state, device: event.payload, deviceInfo: info };
    }
    case "usbLink":
      return { ...state, usb: event.payload };
    case "buildProgress":
      return { ...state, build: reduceBuild(state.build, event.payload, now) };
    case "buildLog": {
      const log = [...state.build.log, { line: event.payload.line, isStderr: event.payload.isStderr }];
      if (log.length > BUILD_LOG_LINES) log.splice(0, log.length - BUILD_LOG_LINES);
      return { ...state, build: { ...state.build, log } };
    }
    case "signProgress":
      return { ...state, signMessage: `${event.payload.stage}: ${event.payload.message}` };
    case "deployProgress":
      return {
        ...state,
        deployMessage: { message: event.payload.message, percent: event.payload.percent },
      };
    case "mirrorStatus":
      return { ...state, mirror: event.payload };
    case "audioTelemetry": {
      const f = event.payload;
      const a: AudioView = { ...state.audio, frames: state.audio.frames + 1 };
      if (f.peakDb !== null) {
        a.peakDb = f.peakDb;
        a.maxPeakDb = a.maxPeakDb === null ? f.peakDb : Math.max(a.maxPeakDb, f.peakDb);
      }
      if (f.rmsDb !== null) a.rmsDb = f.rmsDb;
      if (f.noiseFloorDb !== null) a.noiseFloorDb = f.noiseFloorDb;
      if (f.thresholdDb !== null) a.deviceThresholdDb = f.thresholdDb;
      if (f.transient) {
        a.transientCount = state.audio.transientCount + 1;
        a.lastTransient = { label: f.transient.label, magnitudeDb: f.transient.magnitudeDb, at: now };
      }
      if (f.counter) a.counters = { ...state.audio.counters, [f.counter.name]: f.counter.value };
      return { ...state, audio: a };
    }
    case "syslog":
      return { ...state, syslogTotal: state.syslogTotal + 1 };
    case "doctorCheck":
      return { ...state, doctor: { ...state.doctor, [event.payload.id]: event.payload } };
    case "installProgress":
      return { ...state, install: { ...state.install, [event.payload.component]: event.payload } };
    case "notification":
      return state;
  }
}

/** Apply a batch of events. */
export function reduceAll(state: StudioState, events: readonly AppEvent[], now: number = Date.now()): StudioState {
  let s = state;
  for (const e of events) s = reduce(s, e, now);
  return s;
}

/** Status of one stepper step relative to the current build view. */
export type StepStatus = "pending" | "active" | "done" | "failed";

/** Stepper steps (Queued is implicit). */
export const STEPPER_STAGES: readonly BuildStage[] = BUILD_STAGE_ORDER.filter((s) => s !== "queued");

export function stepStatus(build: BuildView, step: BuildStage): StepStatus {
  const rank = stageRank(step);
  if (build.stage === null) return "pending";
  if (build.stage === "completed") {
    // Steps skipped by a build-only run stay pending.
    return rank <= stageRank(build.furthest) ? "done" : "pending";
  }
  if (build.stage === "failed" || build.stage === "cancelled") {
    const failedRank = stageRank(build.failedAt);
    if (rank < failedRank) return "done";
    if (rank === failedRank) return "failed";
    return "pending";
  }
  const current = stageRank(build.stage);
  if (rank < current) return "done";
  if (rank === current) return "active";
  return "pending";
}

/** Whether a build is currently running. */
export function buildActive(build: BuildView): boolean {
  return build.stage !== null && !isTerminalStage(build.stage);
}
