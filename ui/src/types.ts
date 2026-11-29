/**
 * TypeScript mirror of `crates/core/src/events.rs` (+ the config and command
 * payloads exposed by `src-tauri`).
 *
 * Serialization contract: `AppEvent` is adjacently tagged
 * (`{ "type": "syslog", "payload": { ... } }`) and every field is camelCase.
 * `DateTime<Utc>` values arrive as RFC 3339 strings, `Option<T>` as `T | null`.
 *
 * Keep this file in sync whenever `events.rs` / `config.rs` changes.
 */

/** RFC 3339 timestamp (`chrono::DateTime<Utc>`). */
export type Timestamp = string;

// ---------------------------------------------------------------------------
// Doctor / bootstrap
// ---------------------------------------------------------------------------

export type CheckStatus = "pass" | "warn" | "fail" | "skipped";

export interface DoctorCheck {
  id: string;
  name: string;
  status: CheckStatus;
  detail: string;
  fixHint: string | null;
  autoFixable: boolean;
}

export interface InstallProgress {
  component: string;
  message: string;
  percent: number | null;
  done: boolean;
}

/** `winios_bootstrap::InstallOutcome`. */
export interface InstallOutcome {
  checkId: string;
  installed: boolean;
  message: string;
  rebootRequired: boolean;
}

// ---------------------------------------------------------------------------
// VM
// ---------------------------------------------------------------------------

export type VmPhase =
  | "notInstalled"
  | "downloading"
  | "stopped"
  | "starting"
  | "booting"
  | "running"
  | "stopping"
  | "error";

export interface VmState {
  phase: VmPhase;
  message: string | null;
}

export interface VmTelemetry {
  timestamp: Timestamp;
  cpuPercent: number;
  memUsedBytes: number;
  memLimitBytes: number;
  netRxBytes: number;
  netTxBytes: number;
  pids: number;
}

// ---------------------------------------------------------------------------
// USB / Device
// ---------------------------------------------------------------------------

export interface DeviceInfo {
  udid: string;
  name: string;
  productType: string;
  productVersion: string;
  buildVersion: string;
  deviceClass: string;
  serialNumber: string | null;
}

export type DeviceConnectionState =
  | "disconnected"
  | "usbDetected"
  | "attachedToWsl"
  | "unpaired"
  | "ready"
  | "error";

export interface DeviceStatus {
  udid: string | null;
  state: DeviceConnectionState;
  info: DeviceInfo | null;
  message: string | null;
}

export type UsbLinkState = "notShared" | "shared" | "attached" | "detached";

export interface UsbLinkStatus {
  busid: string;
  vidPid: string;
  description: string;
  state: UsbLinkState;
}

/** `winios_usb_bridge::UsbipdDevice`. */
export interface UsbipdDevice {
  busid: string;
  vid: string;
  pid: string;
  description: string;
  state: UsbLinkState;
}

// ---------------------------------------------------------------------------
// Build / sign / deploy
// ---------------------------------------------------------------------------

export type BuildStage =
  | "queued"
  | "syncingSources"
  | "resolvingDependencies"
  | "compiling"
  | "linking"
  | "archiving"
  | "exporting"
  | "signing"
  | "deploying"
  | "completed"
  | "failed"
  | "cancelled";

/** Mirrors `BuildStage::ORDER`. */
export const BUILD_STAGE_ORDER: readonly BuildStage[] = [
  "queued",
  "syncingSources",
  "resolvingDependencies",
  "compiling",
  "linking",
  "archiving",
  "exporting",
  "signing",
  "deploying",
];

/** Mirrors `BuildStage::is_terminal`. */
export function isTerminalStage(stage: BuildStage): boolean {
  return stage === "completed" || stage === "failed" || stage === "cancelled";
}

export interface BuildProgress {
  buildId: string;
  stage: BuildStage;
  percent: number | null;
  message: string;
  timestamp: Timestamp;
}

export interface BuildLogLine {
  buildId: string;
  line: string;
  isStderr: boolean;
}

export interface SignProgress {
  stage: string;
  message: string;
}

export interface DeployProgress {
  udid: string;
  message: string;
  percent: number | null;
}

export type BuildKind = "flutter" | "xcode";
export type BuildConfiguration = "debug" | "profile" | "release";

/** `winios_build_pipeline::BuildRequest`. */
export interface BuildRequest {
  kind: BuildKind;
  configuration: BuildConfiguration;
  projectDir: string | null;
  clean: boolean;
}

/** `winios_build_pipeline::BuildArtifact`. */
export interface BuildArtifact {
  buildId: string;
  ipaPath: string;
  bundleId: string | null;
  durationMs: number;
}

/** `src-tauri::commands::DeployReport`. */
export interface DeployReport {
  buildId: string;
  ipaPath: string;
  signed: boolean;
  bundleId: string | null;
  udid: string | null;
  launched: boolean;
  durationMs: number;
}

// ---------------------------------------------------------------------------
// Syslog & audio telemetry
// ---------------------------------------------------------------------------

export type LogLevel = "debug" | "info" | "notice" | "warning" | "error" | "fault";

/** Ordered from least to most severe (mirrors `LogLevel`'s `Ord`). */
export const LOG_LEVELS: readonly LogLevel[] = [
  "debug",
  "info",
  "notice",
  "warning",
  "error",
  "fault",
];

export interface SyslogEntry {
  seq: number;
  timestamp: Timestamp;
  deviceName: string;
  process: string;
  subsystem: string | null;
  pid: number | null;
  level: LogLevel;
  message: string;
}

export interface TransientEvent {
  label: string;
  magnitudeDb: number | null;
}

export interface AudioCounter {
  name: string;
  value: number;
}

export interface AudioTelemetryFrame {
  seq: number;
  timestamp: Timestamp;
  peakDb: number | null;
  rmsDb: number | null;
  noiseFloorDb: number | null;
  thresholdDb: number | null;
  transient: TransientEvent | null;
  counter: AudioCounter | null;
  source: string;
}

/** `winios_telemetry::LogFilter`. */
export interface LogFilter {
  process: string | null;
  pattern: string | null;
  minLevel: LogLevel | null;
}

// ---------------------------------------------------------------------------
// Mirror
// ---------------------------------------------------------------------------

export type MirrorState = "idle" | "connecting" | "streaming" | "error";

export interface MirrorStatus {
  state: MirrorState;
  fps: number;
  width: number;
  height: number;
  latencyMs: number | null;
  message: string | null;
}

export type HardwareButton = "home" | "lock" | "volumeUp" | "volumeDown" | "rotate";

/** Internally tagged with `kind`; coordinates in device points. */
export type TouchGesture =
  | { kind: "tap"; x: number; y: number }
  | { kind: "longPress"; x: number; y: number; durationMs: number }
  | {
      kind: "swipe";
      fromX: number;
      fromY: number;
      toX: number;
      toY: number;
      durationMs: number;
    };

export type FrameFormat = "jpeg" | "png" | "h264";

/**
 * One mirror frame delivered over the `start_mirror` `Channel`.
 * `data` is base64 (see `src-tauri/src/mirror.rs` for why).
 */
export interface MirrorFramePayload {
  seq: number;
  width: number;
  height: number;
  format: FrameFormat;
  keyframe: boolean;
  timestampUs: number;
  data: string;
}

// ---------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------

export type NotificationLevel = "info" | "success" | "warning" | "error";

export interface Notification {
  level: NotificationLevel;
  title: string;
  message: string;
}

// ---------------------------------------------------------------------------
// AppEvent
// ---------------------------------------------------------------------------

export type AppEvent =
  | { type: "doctorCheck"; payload: DoctorCheck }
  | { type: "installProgress"; payload: InstallProgress }
  | { type: "vmState"; payload: VmState }
  | { type: "vmTelemetry"; payload: VmTelemetry }
  | { type: "deviceStatus"; payload: DeviceStatus }
  | { type: "usbLink"; payload: UsbLinkStatus }
  | { type: "buildProgress"; payload: BuildProgress }
  | { type: "buildLog"; payload: BuildLogLine }
  | { type: "signProgress"; payload: SignProgress }
  | { type: "deployProgress"; payload: DeployProgress }
  | { type: "syslog"; payload: SyslogEntry }
  | { type: "audioTelemetry"; payload: AudioTelemetryFrame }
  | { type: "mirrorStatus"; payload: MirrorStatus }
  | { type: "notification"; payload: Notification };

export type AppEventType = AppEvent["type"];

/** Payload type for a given event tag. */
export type EventPayload<T extends AppEventType> = Extract<AppEvent, { type: T }>["payload"];

/** Tauri event names emitted by `src-tauri/src/events.rs`. */
export const EVENT_APP = "app-event";
export const EVENT_APP_BATCH = "app-event-batch";
export const EVENT_APP_LAGGED = "app-event-lagged";

/** Payload of `app-event-lagged`. */
export interface LaggedPayload {
  skipped: number;
}

// ---------------------------------------------------------------------------
// Configuration (`crates/core/src/config.rs`)
// ---------------------------------------------------------------------------

export type SigningMode = "zsign" | "sideloader" | "appleDeveloper" | "none";
export type VideoBackend = "uxPlay" | "quickTimeUsb" | "wdaScreenshot" | "usbScreenshot";

export interface GeneralConfig {
  logLevel: string;
  wslDistro: string;
  binDir: string | null;
}

/** Where macOS runs: a remote Mac over SSH, or the local Docker-OSX VM. */
export type VmMode = "remote" | "local";

/** How a remote Mac is reached: plain SSH, or SSH through a Cloudflare Tunnel (`cloudflared`). */
export type SshTransport = "direct" | "cloudflareTunnel";

export interface VmConfig {
  /** `null`/absent in configs from before 1.0.6, which mean the local VM. */
  mode?: VmMode | null;
  containerName: string;
  image: string;
  macosVersion: string;
  cpus: number;
  ramGb: number;
  diskGb: number;
  sshHost: string;
  sshPort: number;
  sshUser: string;
  sshKeyPath: string | null;
  /** Remote Mac only. */
  sshTransport: SshTransport;
  sharedHostDir: string | null;
  sharedGuestDir: string;
}

export interface BuildConfig {
  projectDir: string | null;
  remoteWorkspace: string;
  scheme: string | null;
  flutterFlavor: string | null;
  exportMethod: string;
  persistDependencyCaches: boolean;
  extraArgs: string[];
}

export interface SigningConfig {
  mode: SigningMode;
  certificatePath: string | null;
  certificatePasswordEnv: string | null;
  provisioningProfile: string | null;
  teamId: string | null;
  bundleIdOverride: string | null;
}

export interface UsbConfig {
  autoAttach: boolean;
  pollIntervalMs: number;
  appleVendorId: string;
}

export interface TelemetryConfig {
  processFilter: string | null;
  defaultThresholdDb: number;
  maxBufferedEntries: number;
}

export interface MirrorConfig {
  backend: VideoBackend;
  wdaUrl: string;
  videoPort: number;
  targetFps: number;
}

export type UpdateChannel = "stable" | "prerelease";

export interface UpdateConfig {
  checkOnStartup: boolean;
  checkIntervalHours: number;
  channel: UpdateChannel;
  /** GitHub `owner/name` whose Releases are checked. */
  repository: string;
  apiBaseUrl: string;
  skippedVersion: string | null;
}

export interface AppConfig {
  version: number;
  general: GeneralConfig;
  vm: VmConfig;
  build: BuildConfig;
  signing: SigningConfig;
  usb: UsbConfig;
  telemetry: TelemetryConfig;
  mirror: MirrorConfig;
  updates: UpdateConfig;
}

// ---------------------------------------------------------------------------
// src-tauri command payloads
// ---------------------------------------------------------------------------

/** Serialized `CommandError` (`src-tauri/src/error.rs`). */
export interface CommandError {
  kind: string;
  message: string;
}

export interface DeviceList {
  usb: UsbipdDevice[];
  ios: DeviceInfo[];
  warnings: string[];
}

export interface SetupRequest {
  installDependencies: boolean;
  setupVm: boolean;
  forceRedownload: boolean;
}

export interface SetupReport {
  checks: DoctorCheck[];
  outcomes: InstallOutcome[];
  vmSetup: boolean;
  rebootRequired: boolean;
}

export type ExportFormat = "log" | "json";

export interface ExportSummary {
  path: string;
  count: number;
  bytes: number;
}

export interface RuntimeStatus {
  version: string;
  configPath: string;
  thresholdDb: number;
  syslogRunning: boolean;
  mirror: MirrorStatus;
  bufferedLogEntries: number;
}

/** Point size of the device screen as reported by WebDriverAgent. */
export interface ScreenSize {
  width: number;
  height: number;
}

export type AssetKind = "nsisInstaller" | "msiInstaller" | "cliArchive" | "checksums" | "other";

export interface ReleaseAsset {
  name: string;
  downloadUrl: string;
  size: number;
  sha256: string | null;
  kind: AssetKind;
}

export interface ReleaseInfo {
  version: string;
  tag: string;
  name: string;
  notes: string;
  htmlUrl: string;
  publishedAt: string | null;
  prerelease: boolean;
  installer: ReleaseAsset | null;
  assets: ReleaseAsset[];
}

/** `winios_updater::UpdateStatus`. */
export interface UpdateStatus {
  currentVersion: string;
  latest: ReleaseInfo | null;
  updateAvailable: boolean;
  skipped: boolean;
  checkedAt: string;
}

// ---------------------------------------------------------------------------
// Guided setup (src-tauri/src/guided.rs, winios_vm_engine::provision)
// ---------------------------------------------------------------------------

export type GuestSshStatus = "unreachable" | "needsKey" | "ready";

export type StepOutcome =
  | { state: "alreadyDone" }
  | { state: "installed" }
  | { state: "needsUser"; detail: string }
  | { state: "blocked"; detail: string }
  | { state: "failed"; detail: string };

export interface ProvisionStepResult {
  id: string;
  title: string;
  outcome: StepOutcome;
}

export interface ProvisionReport {
  steps: ProvisionStepResult[];
}

export interface GuidedStatus {
  containerExists: boolean;
  consolePublished: boolean | null;
  vmPhase: VmPhase;
  ssh: GuestSshStatus | null;
  keyConfigured: boolean;
  vncViewer: string | null;
  vncAddress: string;
  sshUser: string;
  iphones: UsbipdDevice[];
  warnings: string[];
  /** macOS is a remote Mac (e.g. a Proxmox VM), not the local VM. */
  remote: boolean;
  /** `host:port` of the remote Mac; `null` until an address is entered. */
  remoteAddress: string | null;
  /** SSH to the remote Mac goes through a Cloudflare Tunnel. */
  cloudflareTunnel: boolean;
}

type NoArgs = Record<string, never>;

/** Typed map of every Tauri command: name → (args, result). */
export interface Commands {
  get_config: { args: NoArgs; result: AppConfig };
  save_config: { args: { config: AppConfig }; result: AppConfig };
  get_runtime_status: { args: NoArgs; result: RuntimeStatus };
  run_doctor: { args: NoArgs; result: DoctorCheck[] };
  run_setup: { args: { request: SetupRequest | null }; result: SetupReport };
  vm_status: { args: NoArgs; result: VmState };
  vm_start: { args: NoArgs; result: VmState };
  vm_stop: { args: NoArgs; result: VmState };
  list_devices: { args: NoArgs; result: DeviceList };
  attach_devices: { args: NoArgs; result: UsbipdDevice[] };
  build_app: { args: { request: BuildRequest }; result: BuildArtifact };
  full_rebuild_and_deploy: {
    args: { request: BuildRequest | null; udid: string | null };
    result: DeployReport;
  };
  hot_reload: { args: NoArgs; result: null };
  hot_restart: { args: NoArgs; result: null };
  deploy_ipa: { args: { path: string; udid: string | null }; result: null };
  start_syslog: { args: { filter: LogFilter | null; udid: string | null }; result: null };
  stop_syslog: { args: NoArgs; result: null };
  export_logs: {
    args: { path: string; format: ExportFormat; entries: SyslogEntry[] | null };
    result: ExportSummary;
  };
  stop_mirror: { args: NoArgs; result: null };
  mirror_screen_size: { args: NoArgs; result: ScreenSize | null };
  send_touch: { args: { gesture: TouchGesture }; result: null };
  press_button: { args: { button: HardwareButton }; result: null };
  set_threshold: { args: { db: number }; result: number };
  check_for_updates: { args: { force: boolean }; result: UpdateStatus | null };
  install_update: { args: NoArgs; result: UpdateStatus };
  skip_update: { args: { version: string }; result: AppConfig };
  guided_status: { args: NoArgs; result: GuidedStatus };
  guided_recreate_vm: { args: NoArgs; result: null };
  guided_boot_vm: { args: NoArgs; result: null };
  guided_open_console: { args: NoArgs; result: string | null };
  guided_install_vnc_viewer: { args: NoArgs; result: InstallOutcome };
  guided_authorize: { args: { password: string; grantSudo: boolean }; result: AppConfig };
  guided_provision: { args: NoArgs; result: ProvisionReport };
  guided_share_iphone: { args: NoArgs; result: UsbipdDevice[] };
}

export type CommandName = keyof Commands;
