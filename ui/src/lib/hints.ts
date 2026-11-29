/**
 * Turn common backend errors into actionable, human-readable hints
 * ("UxPlay is not installed — switch backend or install it") instead of raw
 * error strings.
 */

import type { AppConfig, CommandError } from "../types";

/** Where a hint's action button should take the user. */
export type HintTarget = "settings" | "doctor" | "setup";

export interface ErrorHint {
  title: string;
  message: string;
  action?: { label: string; target: HintTarget };
}

/** Binary name from "required binary `uxplay` was not found …". */
export function missingBinary(message: string): string | null {
  return /binary\s+`([^`]+)`/i.exec(message)?.[1] ?? null;
}

function isConnectionFailure(message: string): boolean {
  return /error sending request|connection refused|actively refused|timed out|connect error|tcp connect/i.test(message);
}

/** Hint for a failed action, or `null` when the raw error is the best message. */
export function hintFor(err: CommandError, config: AppConfig | null): ErrorHint | null {
  if (err.kind === "binaryNotFound") {
    const bin = missingBinary(err.message);
    if (bin && /^uxplay(\.exe)?$/i.test(bin)) {
      return {
        title: "UxPlay is not installed",
        message:
          "The UxPlay (AirPlay) mirror backend needs `uxplay` on PATH or in %LOCALAPPDATA%\\WinIOS-Studio\\bin. " +
          "Install UxPlay, or open Settings and switch Mirror backend to “WDA screenshots” or “QuickTime USB”.",
        action: { label: "Open Settings", target: "settings" },
      };
    }
    return {
      title: bin ? `${bin} is not installed` : "A required tool is missing",
      message: "Run Doctor & Setup to install missing tools, or add the binary to PATH.",
      action: { label: "Open Doctor", target: "doctor" },
    };
  }
  if (/cannot reach macOS over SSH|macOS did not become reachable over SSH/i.test(err.message)) {
    return {
      title: "macOS isn't ready yet",
      message: "The VM is up but macOS isn't answering SSH — it still needs to be installed and connected. Guided setup walks you through it.",
      action: { label: "Open guided setup", target: "setup" },
    };
  }
  if (err.kind === "wda" && isConnectionFailure(err.message)) {
    const url = config?.mirror.wdaUrl ?? "http://127.0.0.1:8100";
    return {
      title: "WebDriverAgent isn't running",
      message:
        `Nothing answered at ${url}. Touch input and hardware buttons need WebDriverAgent running on the iPhone ` +
        "with its port forwarded (e.g. `iproxy 8100 8100`). Start it, or change the URL in Settings.",
      action: { label: "Open Settings", target: "settings" },
    };
  }
  return null;
}
