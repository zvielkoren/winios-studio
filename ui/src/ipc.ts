/**
 * Backend abstraction. In the Tauri webview this talks to `src-tauri` through
 * `invoke` / `listen` / `Channel`; in a plain browser (no
 * `window.__TAURI_INTERNALS__`) the UI runs against {@link MockBackend} so it
 * is fully demoable without the Rust side.
 */

import { Channel, invoke as tauriInvoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { open, save } from "@tauri-apps/plugin-dialog";

import {
  EVENT_APP,
  EVENT_APP_BATCH,
  EVENT_APP_LAGGED,
  type AppEvent,
  type CommandError,
  type CommandName,
  type Commands,
  type ExportFormat,
  type LaggedPayload,
  type MirrorFramePayload,
  type MirrorStatus,
} from "./types";

export type EventHandler = (events: AppEvent[]) => void;

/** Everything the UI needs from the backend. */
export interface Backend {
  /** True when running against synthetic data. */
  readonly isMock: boolean;
  /** Call a `#[tauri::command]`. Rejects with a {@link CommandError}. */
  invoke<K extends CommandName>(cmd: K, args: Commands[K]["args"]): Promise<Commands[K]["result"]>;
  /** Receive `app-event` / `app-event-batch` events. */
  subscribe(handler: EventHandler, onLagged?: (skipped: number) => void): Promise<() => void>;
  /** Start mirroring; frames arrive through `onFrame`. */
  startMirror(udid: string | null, onFrame: (frame: MirrorFramePayload) => void): Promise<MirrorStatus>;
  /** Native "open .ipa" dialog. */
  pickIpa(): Promise<string | null>;
  /** Native folder picker. */
  pickDirectory(title: string): Promise<string | null>;
  /** Native "save as" dialog for log export. */
  pickExportPath(format: ExportFormat): Promise<string | null>;
}

/** Whether the page runs inside the Tauri webview. */
export function isTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/** Normalize anything thrown by `invoke` (or our own code) into a {@link CommandError}. */
export function toCommandError(err: unknown): CommandError {
  if (err && typeof err === "object") {
    const o = err as Record<string, unknown>;
    if (typeof o.kind === "string" && typeof o.message === "string") {
      return { kind: o.kind, message: o.message };
    }
    if (err instanceof Error) return { kind: "client", message: err.message };
  }
  if (typeof err === "string") return { kind: "backend", message: err };
  return { kind: "unknown", message: String(err) };
}

/** Human-friendly title for an error kind (`notImplemented` → "Not implemented"). */
export function errorKindTitle(kind: string): string {
  const spaced = kind.replace(/([a-z0-9])([A-Z])/g, "$1 $2").toLowerCase();
  return spaced.charAt(0).toUpperCase() + spaced.slice(1);
}

function isAppEvent(v: unknown): v is AppEvent {
  return !!v && typeof v === "object" && typeof (v as { type?: unknown }).type === "string";
}

/** Production backend over Tauri IPC. */
export class TauriBackend implements Backend {
  readonly isMock = false;

  async invoke<K extends CommandName>(cmd: K, args: Commands[K]["args"]): Promise<Commands[K]["result"]> {
    try {
      return await tauriInvoke<Commands[K]["result"]>(cmd, args as Record<string, unknown>);
    } catch (e) {
      throw toCommandError(e);
    }
  }

  async subscribe(handler: EventHandler, onLagged?: (skipped: number) => void): Promise<() => void> {
    const unlisten: UnlistenFn[] = [];
    unlisten.push(
      await listen<unknown>(EVENT_APP, (e) => {
        if (isAppEvent(e.payload)) handler([e.payload]);
      }),
    );
    unlisten.push(
      await listen<unknown>(EVENT_APP_BATCH, (e) => {
        if (Array.isArray(e.payload)) handler(e.payload.filter(isAppEvent));
      }),
    );
    if (onLagged) {
      unlisten.push(
        await listen<LaggedPayload>(EVENT_APP_LAGGED, (e) => onLagged(e.payload.skipped)),
      );
    }
    return () => unlisten.forEach((u) => u());
  }

  async startMirror(udid: string | null, onFrame: (frame: MirrorFramePayload) => void): Promise<MirrorStatus> {
    const channel = new Channel<MirrorFramePayload>();
    channel.onmessage = onFrame;
    try {
      return await tauriInvoke<MirrorStatus>("start_mirror", { udid, onFrame: channel });
    } catch (e) {
      throw toCommandError(e);
    }
  }

  async pickIpa(): Promise<string | null> {
    const picked = await open({
      title: "Select an .ipa to deploy",
      multiple: false,
      directory: false,
      filters: [{ name: "iOS App Archive", extensions: ["ipa"] }],
    });
    return typeof picked === "string" ? picked : null;
  }

  async pickDirectory(title: string): Promise<string | null> {
    const picked = await open({ title, multiple: false, directory: true });
    return typeof picked === "string" ? picked : null;
  }

  async pickExportPath(format: ExportFormat): Promise<string | null> {
    const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
    return save({
      title: "Export syslog",
      defaultPath: `winios-syslog-${stamp}.${format}`,
      filters:
        format === "json"
          ? [{ name: "JSON", extensions: ["json"] }]
          : [{ name: "Log file", extensions: ["log", "txt"] }],
    });
  }
}

/** Create the right backend for the current environment. */
export async function createBackend(): Promise<Backend> {
  if (isTauri()) return new TauriBackend();
  const { MockBackend } = await import("./mock");
  return new MockBackend();
}
