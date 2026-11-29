/** Shared services handed to every panel. */

import { errorKindTitle, toCommandError, type Backend } from "../ipc";
import type { LogStore } from "../lib/log-store";
import type { StudioState } from "../lib/reducer";
import type { Store } from "../lib/store";
import type { AppConfig, BuildRequest } from "../types";
import { hintFor, type HintTarget } from "../lib/hints";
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
  /** Navigation targets for actionable error hints (set once dialogs exist). */
  nav: Record<HintTarget, () => void>;
}

export function makeRunner(toasts: Toasts, ctx: () => Pick<AppContext, "config" | "nav">): AppContext["run"] {
  return async <T>(label: string, action: () => Promise<T>): Promise<T | undefined> => {
    try {
      return await action();
    } catch (e) {
      const err = toCommandError(e);
      const { config, nav } = ctx();
      const hint = hintFor(err, config);
      if (hint) {
        const target = hint.action?.target;
        toasts.show("warning", hint.title, hint.message, 12000, hint.action && target ? { label: hint.action.label, run: () => nav[target]() } : undefined);
        console.warn(`[${label}]`, err);
        return undefined;
      }
      const title = err.kind === "notImplemented" ? `${label}: not available yet` : `${label} failed`;
      toasts.show("error", title, err.kind === "notImplemented" ? err.message : `${errorKindTitle(err.kind)} — ${err.message}`);
      console.error(`[${label}]`, err);
      return undefined;
    }
  };
}
