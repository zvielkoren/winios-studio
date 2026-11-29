import "./styles.css";

import { mountApp } from "./app";
import { createBackend } from "./ipc";

async function boot(): Promise<void> {
  const root = document.getElementById("app");
  if (!root) return;
  try {
    const backend = await createBackend();
    await mountApp(root, backend);
  } catch (e) {
    console.error("WinIOS Studio failed to start", e);
    const msg = document.createElement("pre");
    msg.className = "m-6 rounded-lg bg-err/10 p-4 font-mono text-[12px] text-err whitespace-pre-wrap";
    msg.textContent = `WinIOS Studio failed to start:\n${e instanceof Error ? (e.stack ?? e.message) : JSON.stringify(e)}`;
    root.replaceChildren(msg);
  }
}

// Disable the default webview context menu outside text fields.
window.addEventListener("contextmenu", (e) => {
  const t = e.target as HTMLElement | null;
  if (!t?.closest("input, textarea, .select-text, .log-row")) e.preventDefault();
});

void boot();
