/**
 * Mock backend used when the UI runs in a plain browser (`npm run dev` without
 * Tauri). It emulates every command and streams synthetic events — an audio
 * waveform with transients, a busy syslog, VM telemetry, build progress and
 * mirror frames — through exactly the same interfaces as the real backend.
 */

import type { Backend, EventHandler } from "./ipc";
import { bytesToBase64 } from "./lib/h264";
import { formatLogLine } from "./lib/log-filter";
import { clamp } from "./lib/scale";
import type {
  AppConfig,
  AppEvent,
  BuildRequest,
  BuildStage,
  CommandName,
  Commands,
  DeviceInfo,
  DoctorCheck,
  ExportFormat,
  LogLevel,
  MirrorFramePayload,
  MirrorStatus,
  SyslogEntry,
  GuidedStatus,
  ProvisionReport,
  TouchGesture,
  UpdateStatus,
  VmPhase,
} from "./types";

const sleep = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));

export const MOCK_DEVICE: DeviceInfo = {
  udid: "00008130-001A2B3C4D5E6F70",
  name: "iPhone 15 Pro (demo)",
  productType: "iPhone16,1",
  productVersion: "18.1",
  buildVersion: "22B83",
  deviceClass: "iPhone",
  serialNumber: "F2LDEMO0X1",
};

export function defaultConfig(): AppConfig {
  return {
    version: 1,
    general: { logLevel: "info", wslDistro: "Ubuntu", binDir: null },
    vm: {
      mode: "remote",
      containerName: "winios-macos",
      image: "sickcodes/docker-osx:latest",
      macosVersion: "sonoma",
      cpus: 4,
      ramGb: 8,
      diskGb: 128,
      sshHost: "127.0.0.1",
      sshPort: 50922,
      sshUser: "user",
      sshKeyPath: null,
      sshTransport: "direct",
      sharedHostDir: null,
      sharedGuestDir: "/Users/user/winios-shared",
    },
    build: {
      projectDir: "C:\\dev\\demo_audio_app",
      remoteWorkspace: "/Users/user/winios-shared/workspace",
      scheme: null,
      flutterFlavor: null,
      exportMethod: "development",
      persistDependencyCaches: true,
      extraArgs: [],
    },
    signing: {
      mode: "zsign",
      certificatePath: null,
      certificatePasswordEnv: "WINIOS_P12_PASSWORD",
      provisioningProfile: null,
      teamId: null,
      bundleIdOverride: null,
    },
    usb: { autoAttach: true, pollIntervalMs: 2000, appleVendorId: "05ac" },
    telemetry: { processFilter: "Runner", defaultThresholdDb: -30, maxBufferedEntries: 50_000 },
    mirror: { backend: "usbScreenshot", wdaUrl: "http://127.0.0.1:8100", videoPort: 7100, targetFps: 60 },
    updates: {
      checkOnStartup: true,
      checkIntervalHours: 24,
      channel: "stable",
      repository: "zvielkoren/winios-studio",
      apiBaseUrl: "https://api.github.com",
      skippedVersion: null,
    },
  };
}

/** Deterministic-ish PRNG so the demo looks the same between reloads. */
export function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** One synthetic audio sample at time `t` seconds. */
export interface SynthSample {
  rmsDb: number;
  peakDb: number;
  noiseFloorDb: number;
}

/** Smooth "music-like" envelope between roughly -70 and -15 dB. */
export function synthAudio(t: number, rand: () => number): SynthSample {
  const phrase = 0.5 + 0.5 * Math.sin(t * 0.7) * Math.sin(t * 0.23 + 1.3);
  const beat = Math.max(0, Math.sin(t * Math.PI * 2 * 1.9)) ** 6;
  const rms = -62 + phrase * 34 + beat * 9 + (rand() - 0.5) * 3;
  const peak = rms + 5 + rand() * 6 + beat * 4;
  const noiseFloor = -63 + Math.sin(t * 0.11) * 1.5 + (rand() - 0.5) * 0.4;
  return {
    rmsDb: clamp(rms, -90, 0),
    peakDb: clamp(peak, -90, 0),
    noiseFloorDb: clamp(noiseFloor, -90, 0),
  };
}

const PROCESSES = ["Runner", "Runner", "Runner", "SpringBoard", "mediaserverd", "kernel", "locationd", "backboardd", "audiomxd"];

const NOISE_MESSAGES: readonly [LogLevel, string][] = [
  ["notice", "Flutter: frame rendered in 6.1 ms (raster 3.2 ms)"],
  ["info", "Lifecycle state: resumed"],
  ["debug", "AVAudioSession category=playAndRecord mode=measurement"],
  ["notice", "AudioEngine: render cycle ok, buffer 256 frames @ 48000 Hz"],
  ["info", "[NetworkMonitor] path satisfied (wifi)"],
  ["debug", "CADisplayLink tick drift 0.08 ms"],
  ["notice", "RunningBoard: assertion acquired for com.winios.demo"],
  ["warning", "AudioEngine: input buffer underrun (1 frame)"],
  ["info", "Dart VM service listening on http://127.0.0.1:50211/"],
  ["warning", "Low Power Mode changed: thermal state fair"],
  ["error", "nw_connection_copy_connected_local_endpoint [C3] Connection has no local endpoint"],
  ["notice", "DSP: biquad coefficients updated (fc=1200 Hz, Q=0.707)"],
  ["fault", "CoreAudio: HALC_ProxyIOContext::IOWorkLoop: skipping cycle due to overload"],
];

interface MockBuild {
  id: string;
  cancelled: boolean;
}

/** Synthetic backend. */
export class MockBackend implements Backend {
  readonly isMock = true;

  private handlers = new Set<EventHandler>();
  private queue: AppEvent[] = [];
  private flushTimer: ReturnType<typeof setTimeout> | null = null;
  private readonly rand = mulberry32(0x5eed);
  private readonly started = performance.now();
  private config = defaultConfig();
  private threshold = -30;
  /** Demo guided-setup state: an old VM without console, macOS not installed. */
  private guided: GuidedStatus = {
    containerExists: true,
    consolePublished: false,
    vmPhase: "booting",
    ssh: "unreachable",
    keyConfigured: false,
    vncViewer: null,
    vncAddress: "localhost:5999",
    sshUser: "user",
    iphones: [{ busid: "1-9", vid: "05ac", pid: "12a8", description: "Apple Mobile Device USB Composite Device", state: "notShared" }],
    warnings: [],
    remote: false,
    remoteAddress: null,
    cloudflareTunnel: false,
  };
  private provisionRuns = 0;
  private vmPhase: VmPhase = "stopped";
  private syslogOn = false;
  private syslogSeq = 0;
  private audioSeq = 0;
  private transientCount = 0;
  private readonly history: SyslogEntry[] = [];
  private build: MockBuild | null = null;
  private mirrorTimer: ReturnType<typeof setInterval> | null = null;
  private landscape = false;
  private lastTouch: { x: number; y: number; at: number } | null = null;
  private timers: ReturnType<typeof setInterval>[] = [];
  private cpu = 18;

  constructor() {
    this.timers.push(setInterval(() => this.tickAudio(), 1000 / 60));
    this.timers.push(setInterval(() => this.tickSyslog(), 50));
    this.timers.push(setInterval(() => this.tickVm(), 1000));
    // Announce the demo device shortly after boot, like the USB watcher would.
    setTimeout(() => {
      this.emit({
        type: "usbLink",
        payload: { busid: "2-4", vidPid: "05ac:12a8", description: "Apple Mobile Device USB Driver", state: "attached" },
      });
      this.emit({ type: "deviceStatus", payload: { udid: MOCK_DEVICE.udid, state: "ready", info: MOCK_DEVICE, message: null } });
      this.emit({
        type: "notification",
        payload: {
          level: "info",
          title: "Demo mode",
          message: "No Tauri backend detected — streaming synthetic device, VM and audio data.",
        },
      });
    }, 400);
  }

  // -- event plumbing --------------------------------------------------------

  private emit(event: AppEvent): void {
    this.queue.push(event);
    if (this.flushTimer === null) {
      this.flushTimer = setTimeout(() => {
        this.flushTimer = null;
        const batch = this.queue;
        this.queue = [];
        for (const h of this.handlers) h(batch);
      }, 16);
    }
  }

  async subscribe(handler: EventHandler): Promise<() => void> {
    this.handlers.add(handler);
    return () => this.handlers.delete(handler);
  }

  private now(): string {
    return new Date().toISOString();
  }

  private async mockProvision(): Promise<ProvisionReport> {
    const first = this.provisionRuns++ === 0;
    const steps: ProvisionReport["steps"] = [];
    const ids: [string, string][] = [["clt", "Xcode Command Line Tools"], ["homebrew", "Homebrew"], ["cocoapods", "CocoaPods"], ["flutter", "Flutter SDK (stable)"], ["xcode", "Xcode"], ["xcode-config", "Xcode license & first launch"], ["flutter-ios", "Flutter iOS artifacts"]];
    for (const [id, title] of ids) {
      if (first && id === "xcode") {
        steps.push({ id, title, outcome: { state: "needsUser", detail: "Open the App Store inside the VM (VNC console), sign in with your Apple ID and install Xcode, then run setup again." } });
        continue;
      }
      if (first && (id === "xcode-config" || id === "flutter-ios")) {
        steps.push({ id, title, outcome: { state: "blocked", detail: "needs Xcode" } });
        continue;
      }
      this.emit({ type: "installProgress", payload: { component: `guest-${id}`, message: `Installing ${title}…`, percent: null, done: false } });
      await sleep(350);
      this.emit({ type: "installProgress", payload: { component: `guest-${id}`, message: `${title} installed`, percent: 100, done: true } });
      steps.push({ id, title, outcome: first || id.startsWith("xcode") || id === "flutter-ios" ? { state: "installed" } : { state: "alreadyDone" } });
    }
    return { steps };
  }

  /** Demo: pretend a newer release exists. */
  private updateStatus(): UpdateStatus {
    const version = "0.2.0";
    return {
      currentVersion: "0.1.0",
      latest: {
        version,
        tag: `v${version}`,
        name: `WinIOS Studio ${version}`,
        notes: ["## Highlights", "- Faster incremental Flutter builds", "- QuickTime USB mirroring at 60 fps", "- Syslog export to JSON"].join("\n"),
        htmlUrl: `https://github.com/${this.config.updates.repository}/releases/tag/v${version}`,
        publishedAt: this.now(),
        prerelease: false,
        installer: { name: `WinIOS Studio_${version}_x64-setup.exe`, downloadUrl: "", size: 9_830_400, sha256: "0".repeat(64), kind: "nsisInstaller" },
        assets: [],
      },
      updateAvailable: true,
      skipped: this.config.updates.skippedVersion === version,
      checkedAt: this.now(),
    };
  }

  // -- generators ------------------------------------------------------------

  private tickAudio(): void {
    if (!this.syslogOn) return;
    const t = (performance.now() - this.started) / 1000;
    const s = synthAudio(t, this.rand);
    let peak = s.peakDb;
    let transient: { label: string; magnitudeDb: number } | null = null;
    if (this.rand() < 0.006) {
      peak = -4 - this.rand() * 8;
      transient = { label: "CLICK", magnitudeDb: Math.round(peak * 10) / 10 };
      this.transientCount++;
      this.pushLog("Runner", "notice", `TRANSIENT ONSET DETECTED magnitude=${transient.magnitudeDb} dB`);
    }
    this.emit({
      type: "audioTelemetry",
      payload: {
        seq: ++this.audioSeq,
        timestamp: this.now(),
        peakDb: Math.round(peak * 10) / 10,
        rmsDb: Math.round(s.rmsDb * 10) / 10,
        noiseFloorDb: Math.round(s.noiseFloorDb * 10) / 10,
        thresholdDb: this.threshold,
        transient,
        counter: transient ? { name: "onsets", value: this.transientCount } : this.audioSeq % 120 === 0 ? { name: "xruns", value: Math.floor(this.audioSeq / 2400) } : null,
        source: "Runner",
      },
    });
    if (this.audioSeq % 6 === 0) {
      this.pushLog("Runner", "notice", `Peak (dB): ${peak.toFixed(1)} RMS (dB): ${s.rmsDb.toFixed(1)}`);
    }
    if (this.audioSeq % 90 === 0) {
      this.pushLog("Runner", "info", `Noise Floor: ${s.noiseFloorDb.toFixed(1)} dB, Threshold: ${this.threshold.toFixed(1)} dB`);
    }
  }

  private tickSyslog(): void {
    if (!this.syslogOn) return;
    const n = 4 + Math.floor(this.rand() * 6);
    for (let i = 0; i < n; i++) {
      const [level, message] = NOISE_MESSAGES[Math.floor(this.rand() * NOISE_MESSAGES.length)] ?? ["info", "tick"];
      // Errors and faults are rare.
      if ((level === "error" || level === "fault") && this.rand() > 0.08) continue;
      const proc = PROCESSES[Math.floor(this.rand() * PROCESSES.length)] ?? "Runner";
      this.pushLog(proc, level, message);
    }
  }

  private pushLog(process: string, level: LogLevel, message: string): void {
    const entry: SyslogEntry = {
      seq: ++this.syslogSeq,
      timestamp: this.now(),
      deviceName: MOCK_DEVICE.name,
      process,
      subsystem: process === "Runner" ? "com.winios.demo" : null,
      pid: process === "kernel" ? 0 : 400 + (process.length * 37) % 500,
      level,
      message,
    };
    this.history.push(entry);
    if (this.history.length > 55_000) this.history.splice(0, 5_000);
    this.emit({ type: "syslog", payload: entry });
  }

  private tickVm(): void {
    if (this.vmPhase !== "running") return;
    const building = this.build !== null;
    const target = building ? 240 + this.rand() * 120 : 12 + this.rand() * 10;
    this.cpu += (target - this.cpu) * 0.35;
    const limit = this.config.vm.ramGb * 1024 ** 3;
    this.emit({
      type: "vmTelemetry",
      payload: {
        timestamp: this.now(),
        cpuPercent: Math.round(this.cpu * 10) / 10,
        memUsedBytes: Math.round(limit * (building ? 0.72 : 0.46) + this.rand() * 2e8),
        memLimitBytes: limit,
        netRxBytes: Math.round(performance.now() * 1200),
        netTxBytes: Math.round(performance.now() * 300),
        pids: building ? 412 : 287,
      },
    });
  }

  private setVm(phase: VmPhase, message: string | null = null): void {
    this.vmPhase = phase;
    this.emit({ type: "vmState", payload: { phase, message } });
  }

  // -- builds ----------------------------------------------------------------

  private progress(id: string, stage: BuildStage, percent: number | null, message: string): void {
    this.emit({ type: "buildProgress", payload: { buildId: id, stage, percent, message, timestamp: this.now() } });
  }

  private log(id: string, line: string, isStderr = false): void {
    this.emit({ type: "buildLog", payload: { buildId: id, line, isStderr } });
  }

  private async runBuild(request: BuildRequest, deploy: boolean): Promise<{ id: string; ipa: string; ms: number }> {
    if (this.build) throw { kind: "busy", message: "A build is already running." };
    if (this.vmPhase !== "running") {
      throw { kind: "notRunning", message: "The macOS VM is not running — start Docker-OSX first." };
    }
    const id = `b-${Date.now().toString(36)}`;
    this.build = { id, cancelled: false };
    const t0 = performance.now();
    try {
      const steps: [BuildStage, number, string][] = [
        ["queued", 200, "Waiting for build slot"],
        ["syncingSources", 900, "rsync 1,284 files (3.2 MiB)"],
        ["resolvingDependencies", 1200, request.kind === "flutter" ? "flutter pub get · pod install" : "Resolving Swift packages"],
        ["compiling", 2600, `Compiling ${request.configuration} (${request.kind})`],
        ["linking", 700, "Linking Runner"],
        ["archiving", 900, "xcodebuild archive"],
        ["exporting", 700, "Exporting IPA (development)"],
      ];
      if (deploy) {
        steps.push(["signing", 800, "zsign: re-signing with development profile"]);
        steps.push(["deploying", 1300, "ideviceinstaller: installing"]);
      }
      for (const [stage, ms, msg] of steps) {
        const parts = 4;
        for (let i = 0; i < parts; i++) {
          const pct = Math.round(((i + 1) / parts) * 100);
          this.progress(id, stage, stage === "queued" ? null : pct, msg);
          if (i === 1) this.log(id, `[${stage}] ${msg}`);
          if (stage === "compiling" && i === 2) this.log(id, "warning: 'UIApplication.keyWindow' was deprecated in iOS 13.0", true);
          if (stage === "signing" && i === 0) this.emit({ type: "signProgress", payload: { stage: "zsign", message: "Signing Runner.app" } });
          if (stage === "deploying") {
            this.emit({ type: "deployProgress", payload: { udid: MOCK_DEVICE.udid, message: "Installing package", percent: pct } });
          }
          await sleep(ms / parts);
        }
      }
      const elapsed = Math.round(performance.now() - t0);
      this.progress(id, "completed", 100, deploy ? "Deployed and launched on device" : "Build succeeded");
      if (deploy) this.pushLog("Runner", "notice", "Application launched: com.winios.demo");
      return { id, ipa: "C:\\Users\\demo\\AppData\\Local\\WinIOS-Studio\\cache\\builds\\Runner.ipa", ms: elapsed };
    } finally {
      this.build = null;
    }
  }

  // -- mirror ----------------------------------------------------------------

  async startMirror(_udid: string | null, onFrame: (frame: MirrorFramePayload) => void): Promise<MirrorStatus> {
    this.stopMirrorTimer();
    if (typeof OffscreenCanvas === "undefined") {
      throw { kind: "unsupported", message: "OffscreenCanvas is not available in this browser." };
    }
    if (this.config.mirror.backend === "uxPlay") {
      // Like a typical PC: UxPlay has no Windows installer.
      throw { kind: "binaryNotFound", message: "required binary `uxplay` was not found on PATH or in the WinIOS bin directory" };
    }
    this.emit({ type: "mirrorStatus", payload: { state: "connecting", fps: 0, width: 0, height: 0, latencyMs: null, message: "Starting demo capture" } });
    await sleep(300);
    let seq = 0;
    let busy = false;
    const fps = 24;
    this.mirrorTimer = setInterval(() => {
      if (busy) return;
      busy = true;
      void this.renderMockFrame(++seq)
        .then((frame) => {
          if (frame) onFrame(frame);
        })
        .finally(() => {
          busy = false;
        });
      if (seq % fps === 0) {
        const [w, h] = this.landscape ? [1179 * 0.5, 2556 * 0.5].reverse() : [1179 * 0.5, 2556 * 0.5];
        this.emit({
          type: "mirrorStatus",
          payload: { state: "streaming", fps, width: Math.round(w ?? 0), height: Math.round(h ?? 0), latencyMs: 38 + this.rand() * 12, message: null },
        });
      }
    }, 1000 / fps);
    return { state: "connecting", fps: 0, width: 0, height: 0, latencyMs: null, message: null };
  }

  private stopMirrorTimer(): void {
    if (this.mirrorTimer !== null) clearInterval(this.mirrorTimer);
    this.mirrorTimer = null;
  }

  private async renderMockFrame(seq: number): Promise<MirrorFramePayload | null> {
    const pw = 590;
    const ph = 1278;
    const [w, h] = this.landscape ? [ph, pw] : [pw, ph];
    const canvas = new OffscreenCanvas(w, h);
    const ctx = canvas.getContext("2d");
    if (!ctx) return null;
    const t = (performance.now() - this.started) / 1000;
    const g = ctx.createLinearGradient(0, 0, w, h);
    g.addColorStop(0, `hsl(${(220 + Math.sin(t * 0.2) * 20).toFixed(0)} 70% 22%)`);
    g.addColorStop(1, `hsl(${(280 + Math.cos(t * 0.15) * 20).toFixed(0)} 60% 12%)`);
    ctx.fillStyle = g;
    ctx.fillRect(0, 0, w, h);
    // Status bar.
    ctx.fillStyle = "rgba(255,255,255,0.92)";
    ctx.font = "600 26px 'Segoe UI Variable', 'Segoe UI', sans-serif";
    const clock = new Date();
    ctx.fillText(`${clock.getHours()}:${String(clock.getMinutes()).padStart(2, "0")}`, 48, 58);
    ctx.fillText("􀙇 100%", w - 150, 58);
    // App title.
    ctx.font = "700 44px 'Segoe UI Variable', 'Segoe UI', sans-serif";
    ctx.fillText("Audio Lab", 48, 150);
    ctx.font = "400 24px 'Segoe UI Variable', 'Segoe UI', sans-serif";
    ctx.fillStyle = "rgba(255,255,255,0.6)";
    ctx.fillText(`Demo mirror · frame ${seq}`, 48, 190);
    // Live level meter.
    const s = synthAudio(t, Math.random);
    const meterW = w - 96;
    const level = (s.rmsDb + 90) / 90;
    ctx.fillStyle = "rgba(255,255,255,0.08)";
    ctx.beginPath();
    ctx.roundRect(48, 240, meterW, 36, 18);
    ctx.fill();
    ctx.fillStyle = "#4f8cff";
    ctx.beginPath();
    ctx.roundRect(48, 240, Math.max(36, meterW * level), 36, 18);
    ctx.fill();
    // Waveform.
    ctx.strokeStyle = "rgba(94, 234, 212, 0.9)";
    ctx.lineWidth = 4;
    ctx.beginPath();
    for (let x = 0; x <= meterW; x += 6) {
      const y = 420 + Math.sin(x / 28 + t * 6) * 60 * level * Math.sin(x / 200 + t);
      if (x === 0) ctx.moveTo(48 + x, y);
      else ctx.lineTo(48 + x, y);
    }
    ctx.stroke();
    // Cards.
    for (let i = 0; i < 3; i++) {
      ctx.fillStyle = "rgba(255,255,255,0.07)";
      ctx.beginPath();
      ctx.roundRect(48, 560 + i * 150, w - 96, 126, 28);
      ctx.fill();
      ctx.fillStyle = "rgba(255,255,255,0.85)";
      ctx.font = "600 28px 'Segoe UI Variable', 'Segoe UI', sans-serif";
      ctx.fillText(["Threshold", "Transients", "Noise floor"][i] ?? "", 80, 612 + i * 150);
      ctx.font = "400 24px 'Segoe UI Variable', 'Segoe UI', sans-serif";
      ctx.fillStyle = "rgba(255,255,255,0.55)";
      ctx.fillText(
        [`${this.threshold.toFixed(1)} dB`, `${this.transientCount} detected`, `${s.noiseFloorDb.toFixed(1)} dB`][i] ?? "",
        80,
        652 + i * 150,
      );
    }
    // Touch ripple.
    if (this.lastTouch) {
      const age = performance.now() - this.lastTouch.at;
      if (age < 600) {
        const scale = w / (this.landscape ? 852 : 393);
        ctx.strokeStyle = `rgba(255,255,255,${(1 - age / 600).toFixed(2)})`;
        ctx.lineWidth = 6;
        ctx.beginPath();
        ctx.arc(this.lastTouch.x * scale, this.lastTouch.y * scale, 20 + age / 8, 0, Math.PI * 2);
        ctx.stroke();
      }
    }
    // Home indicator.
    ctx.fillStyle = "rgba(255,255,255,0.8)";
    ctx.beginPath();
    ctx.roundRect(w / 2 - 70, h - 24, 140, 8, 4);
    ctx.fill();
    const blob = await canvas.convertToBlob({ type: "image/jpeg", quality: 0.82 });
    const bytes = new Uint8Array(await blob.arrayBuffer());
    return {
      seq,
      width: w,
      height: h,
      format: "jpeg",
      keyframe: true,
      timestampUs: Math.round(performance.now() * 1000),
      data: bytesToBase64(bytes),
    };
  }

  // -- dialogs ---------------------------------------------------------------

  async pickIpa(): Promise<string | null> {
    return "C:\\Users\\demo\\Downloads\\Runner.ipa";
  }

  async pickDirectory(): Promise<string | null> {
    return "C:\\dev\\demo_audio_app";
  }

  async pickExportPath(format: ExportFormat): Promise<string | null> {
    return `winios-syslog-demo.${format}`;
  }

  private download(name: string, content: string, mime: string): void {
    if (typeof document === "undefined") return;
    const url = URL.createObjectURL(new Blob([content], { type: mime }));
    const a = document.createElement("a");
    a.href = url;
    a.download = name;
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  // -- commands --------------------------------------------------------------

  async invoke<K extends CommandName>(cmd: K, args: Commands[K]["args"]): Promise<Commands[K]["result"]> {
    const result = await this.dispatch(cmd, args as Record<string, unknown>);
    return result as Commands[K]["result"];
  }

  private async dispatch(cmd: CommandName, args: Record<string, unknown>): Promise<unknown> {
    switch (cmd) {
      case "get_config":
        return structuredClone(this.config);
      case "save_config":
        this.config = structuredClone(args.config as AppConfig);
        await sleep(120);
        return structuredClone(this.config);
      case "get_runtime_status":
        return {
          version: "0.1.0-demo",
          configPath: "%APPDATA%\\WinIOS-Studio\\config.toml",
          thresholdDb: this.threshold,
          syslogRunning: this.syslogOn,
          mirror: { state: this.mirrorTimer ? "streaming" : "idle", fps: 0, width: 0, height: 0, latencyMs: null, message: null },
          bufferedLogEntries: this.history.length,
        };
      case "run_doctor": {
        const checks = mockDoctorChecks();
        for (const c of checks) {
          await sleep(140);
          this.emit({ type: "doctorCheck", payload: c });
        }
        return checks;
      }
      case "run_setup": {
        const checks = mockDoctorChecks();
        for (const c of checks.filter((c) => c.status === "fail" && c.autoFixable)) {
          for (let p = 0; p <= 100; p += 25) {
            this.emit({ type: "installProgress", payload: { component: c.id, message: p < 100 ? `Installing ${c.name}…` : `${c.name} installed`, percent: p, done: p === 100 } });
            await sleep(250);
          }
        }
        return { checks, outcomes: [{ checkId: "usbipd", installed: true, message: "usbipd-win 4.3.0 installed via winget", rebootRequired: false }], vmSetup: false, rebootRequired: false };
      }
      case "vm_status":
        return { phase: this.vmPhase, message: null };
      case "vm_start": {
        if (this.vmPhase === "running") return { phase: "running", message: null };
        this.setVm("starting", "docker start winios-macos");
        await sleep(900);
        this.setVm("booting", "Waiting for SSH on 127.0.0.1:50922");
        await sleep(1600);
        this.setVm("running", "macOS Sonoma 14.6 · Xcode 16.1");
        return { phase: "running", message: null };
      }
      case "vm_stop": {
        this.setVm("stopping", "Shutting down macOS");
        await sleep(900);
        this.setVm("stopped");
        return { phase: "stopped", message: null };
      }
      case "list_devices":
        return {
          usb: [{ busid: "2-4", vid: "05ac", pid: "12a8", description: "Apple Mobile Device USB Driver", state: "attached" }],
          ios: [MOCK_DEVICE],
          warnings: [],
        };
      case "attach_devices":
        await sleep(400);
        return [{ busid: "2-4", vid: "05ac", pid: "12a8", description: "Apple Mobile Device USB Driver", state: "attached" }];
      case "build_app": {
        const r = await this.runBuild(args.request as BuildRequest, false);
        return { buildId: r.id, ipaPath: r.ipa, bundleId: "com.winios.demo", durationMs: r.ms };
      }
      case "full_rebuild_and_deploy": {
        const req = (args.request as BuildRequest | null) ?? { kind: "flutter", configuration: "debug", projectDir: null, clean: false };
        const r = await this.runBuild(req, true);
        return { buildId: r.id, ipaPath: r.ipa, signed: true, bundleId: "com.winios.demo", udid: MOCK_DEVICE.udid, launched: true, durationMs: r.ms };
      }
      case "hot_reload":
      case "hot_restart": {
        await sleep(cmd === "hot_reload" ? 240 : 900);
        const ms = cmd === "hot_reload" ? 180 + Math.round(this.rand() * 120) : 820;
        this.pushLog("Runner", "notice", cmd === "hot_reload" ? `Reloaded 3 of 812 libraries in ${ms}ms.` : `Restarted application in ${ms}ms.`);
        this.emit({ type: "notification", payload: { level: "success", title: cmd === "hot_reload" ? "Hot reload" : "Hot restart", message: `Completed in ${ms} ms` } });
        return null;
      }
      case "deploy_ipa": {
        for (let p = 0; p <= 100; p += 20) {
          this.emit({ type: "deployProgress", payload: { udid: MOCK_DEVICE.udid, message: p < 100 ? "Installing package" : "Install complete", percent: p } });
          await sleep(250);
        }
        this.emit({ type: "notification", payload: { level: "success", title: "Deployed", message: `${String(args.path)} installed on ${MOCK_DEVICE.name}` } });
        return null;
      }
      case "start_syslog":
        this.syslogOn = true;
        return null;
      case "stop_syslog":
        this.syslogOn = false;
        return null;
      case "export_logs": {
        const entries = (args.entries as SyslogEntry[] | null) ?? this.history;
        const format = args.format as ExportFormat;
        const content = format === "json" ? JSON.stringify(entries, null, 2) : `${entries.map(formatLogLine).join("\n")}\n`;
        this.download(String(args.path), content, format === "json" ? "application/json" : "text/plain");
        return { path: String(args.path), count: entries.length, bytes: content.length };
      }
      case "stop_mirror":
        this.stopMirrorTimer();
        this.emit({ type: "mirrorStatus", payload: { state: "idle", fps: 0, width: 0, height: 0, latencyMs: null, message: null } });
        return null;
      case "mirror_screen_size":
        return this.landscape ? { width: 852, height: 393 } : { width: 393, height: 852 };
      case "send_touch": {
        const g = args.gesture as TouchGesture;
        const [x, y] = g.kind === "swipe" ? [g.toX, g.toY] : [g.x, g.y];
        this.lastTouch = { x, y, at: performance.now() };
        this.pushLog("backboardd", "debug", `HID ${g.kind} at (${x.toFixed(0)}, ${y.toFixed(0)})`);
        return null;
      }
      case "press_button": {
        if (args.button === "rotate") this.landscape = !this.landscape;
        this.pushLog("SpringBoard", "info", `Hardware button: ${String(args.button)}`);
        return null;
      }
      case "guided_status": {
        await sleep(150);
        const vm = this.config.vm;
        const remote = vm.mode === "remote";
        const host = vm.sshHost.trim();
        const remoteAddress = remote && host && host !== "127.0.0.1" && host !== "localhost" ? `${host}:${vm.sshPort}` : null;
        if (!remote) return structuredClone({ ...this.guided, remote, remoteAddress: null, cloudflareTunnel: false });
        return structuredClone({
          ...this.guided,
          remote,
          remoteAddress,
          cloudflareTunnel: vm.sshTransport === "cloudflareTunnel",
          containerExists: false,
          consolePublished: null,
          vmPhase: remoteAddress ? "stopped" : "notInstalled",
          ssh: remoteAddress ? "unreachable" : null,
        });
      }
      case "guided_recreate_vm":
        for (const [c, m] of [["docker-osx-image", "Pulling sickcodes/docker-osx"], ["macos-recovery", "Downloading macOS recovery from Apple"], ["docker-osx-container", "Creating container winios-macos"]] as const) {
          for (let p = 0; p <= 100; p += 50) {
            this.emit({ type: "installProgress", payload: { component: c, message: m, percent: p, done: p === 100 } });
            await sleep(250);
          }
        }
        this.guided = { ...this.guided, containerExists: true, consolePublished: true, vmPhase: "booting", ssh: "unreachable" };
        return null;
      case "guided_boot_vm":
        this.guided.vmPhase = "booting";
        return null;
      case "guided_install_vnc_viewer":
        await sleep(800);
        this.guided.vncViewer = "C:\\Program Files\\TigerVNC\\vncviewer.exe";
        return { checkId: "vnc-viewer", installed: true, message: "TigerVNC Viewer installed", rebootRequired: false };
      case "guided_open_console":
        // Demo: pretend macOS gets installed and Remote Login turned on.
        setTimeout(() => (this.guided.ssh = "needsKey"), 4000);
        return this.guided.vncViewer;
      case "guided_authorize": {
        await sleep(600);
        if (!String(args.password ?? "")) throw { kind: "invalidArgument", message: "enter the macOS password" };
        this.guided = { ...this.guided, ssh: "ready", keyConfigured: true, vmPhase: "running" };
        this.config.vm.sshKeyPath = "C:\\Users\\demo\\AppData\\Local\\WinIOS-Studio\\ssh\\winios_ed25519";
        return structuredClone(this.config);
      }
      case "guided_provision":
        return this.mockProvision();
      case "guided_share_iphone":
        await sleep(700);
        this.guided.iphones = this.guided.iphones.map((d) => ({ ...d, state: "attached" as const }));
        return structuredClone(this.guided.iphones);
      case "check_for_updates":
        await sleep(300);
        return this.updateStatus();
      case "skip_update": {
        const v = String(args.version ?? "").trim();
        this.config.updates.skippedVersion = v === "" ? null : v;
        return structuredClone(this.config);
      }
      case "install_update": {
        for (let p = 0; p <= 100; p += 20) {
          this.emit({ type: "installProgress", payload: { component: "app-update", message: "Downloading WinIOS Studio_0.2.0_x64-setup.exe", percent: p, done: false } });
          await sleep(150);
        }
        this.emit({ type: "installProgress", payload: { component: "app-update", message: "Demo mode — nothing was installed", percent: 100, done: true } });
        return this.updateStatus();
      }
      case "set_threshold": {
        const db = Number(args.db);
        if (!Number.isFinite(db)) throw { kind: "invalidArgument", message: "threshold must be a finite number" };
        this.threshold = Math.round(clamp(db, -90, 0) * 10) / 10;
        return this.threshold;
      }
    }
  }
}

export function mockDoctorChecks(): DoctorCheck[] {
  return [
    { id: "virtualization", name: "Hardware virtualization", status: "pass", detail: "VT-x enabled, Hyper-V platform present", fixHint: null, autoFixable: false },
    { id: "wsl2", name: "WSL 2", status: "pass", detail: "WSL 2.3.26 · kernel 5.15.167.4 · Ubuntu", fixHint: null, autoFixable: true },
    { id: "kvm", name: "Nested KVM in WSL", status: "warn", detail: "/dev/kvm present but nestedVirtualization not set in .wslconfig", fixHint: "Add `nestedVirtualization=true` under [wsl2] in %UserProfile%\\.wslconfig", autoFixable: true },
    { id: "docker", name: "Docker Engine", status: "pass", detail: "Docker 27.3.1 (WSL integration)", fixHint: null, autoFixable: false },
    { id: "usbipd", name: "usbipd-win", status: "fail", detail: "usbipd not found on PATH", fixHint: "winget install --exact dorssel.usbipd-win", autoFixable: true },
    { id: "libimobiledevice", name: "libimobiledevice", status: "pass", detail: "idevice_id 1.3.0, ideviceinstaller 1.1.1", fixHint: null, autoFixable: true },
    { id: "zsign", name: "zsign", status: "skipped", detail: "Signing mode does not require zsign yet", fixHint: null, autoFixable: true },
  ];
}
