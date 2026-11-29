/** Shared services handed to every panel. */

import { errorKindTitle, toCommandError, type Backend } from "../ipc";
import type { LogStore } from "../lib/log-store";
import type { StudioState } from "../lib/reducer";
import type { Store } from "../lib/store";
import type { AppConfig, BuildRequest } from "../types";
import type { Toasts } from "./toasts";

export interface AppContext {
  backend: Backend;
  store: Store<StudioState>;
  logs: LogStore;
  toasts: Toasts;
  /** Latest loaded config (null until `get_config` returns). */
  config: AppConfig | null;
  /** Current UI build options. */
  buildRequest: BuildRequest;
  /**
   * Run an async action, surfacing failures as error toasts. Resolves to
   * `undefined` on failure; never rejects.
   */
  run<T>(label: string, action: () => Promise<T>): Promise<T | undefined>;
}

export function makeRunner(toasts: Toasts): AppContext["run"] {
  return async <T>(label: string, action: () => Promise<T>): Promise<T | undefined> => {
    try {
      return await action();
    } catch (e) {
      const err = toCommandError(e);
      const title = err.kind === "notImplemented" ? `${label}: not available yet` : `${label} failed`;
      toasts.show("error", title, err.kind === "notImplemented" ? err.message : `${errorKindTitle(err.kind)} — ${err.message}`);
      console.error(`[${label}]`, err);
      return undefined;
    }
  };
}
