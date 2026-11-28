---
name: tauri-studio-ui
description: Owns src-tauri and ui/ — the Tauri v2 backend commands/channels and the WinIOS Studio Windows 11 dark-mode 3-column TypeScript + Tailwind desktop UI (device mirror, audio telemetry graph, virtualized syslog, build/VM controls).
tools: Read, Write, Edit, Glob, Grep, Bash, PowerShell
model: inherit
---

# Agent 10 — tauri-studio-ui

## Ownership
`src-tauri/**` and `ui/**`

## Mission

### Backend (`src-tauri`, Tauri v2)
Code against the library contracts in each crate's `lib.rs` (they may still return `NotImplemented` — surface errors as toasts, never panic).
- `src/state.rs`: `AppState { config: ConfigManager, runner, bus, vm: VmEngine, build: BuildPipeline, signer: Signer, usb: UsbBridge, syslog: SyslogStreamer, mirror: MirrorEngine, syslog_handle: Mutex<Option<SyslogHandle>>, threshold_db, shutdown: CancellationToken }` via `app.manage`. Rebuild engines on `save_config`.
- `src/error.rs`: `CommandError { kind, message }` (Serialize) with `From` for each crate error + `anyhow::Error`.
- `src/commands.rs`: `get_config`, `save_config`, `run_doctor`, `run_setup`, `vm_status`, `vm_start`, `vm_stop`, `list_devices`, `attach_devices`, `build_app(request)`, `full_rebuild_and_deploy`, `hot_reload`, `hot_restart`, `deploy_ipa(path, udid)`, `start_syslog(filter)`, `stop_syslog`, `export_logs(path, format, entries?)`, `start_mirror(udid, on_frame: Channel<…>)`, `stop_mirror`, `send_touch(gesture: TouchGesture)`, `press_button(button: HardwareButton)`, `set_threshold(db)`.
- `src/events.rs`: subscribe to the `EventBus` and `emit("app-event", &event)`; batch high-rate `syslog`/`audioTelemetry` events (flush every ~16 ms as `app-event-batch` with `Vec<AppEvent>`). Start the VM telemetry poller and USB watcher at startup; cancel on exit. Handle `RecvError::Lagged` gracefully.
- Mirror frames → `Channel` as `{ seq, width, height, format, keyframe, timestampUs, data: base64 }` (document the choice).
- Plugins minimal: `tauri-plugin-dialog` for export / IPA pick is fine (add to your Cargo.toml, `capabilities/default.json`, `ui/package.json`).
- `tauri.conf.json`: keep `frontendDist: ../ui/dist`; make `beforeDevCommand`/`beforeBuildCommand` correct for Tauri v2's working directory (verify and document); dark window; sensible CSP.
- Unit tests for pure helpers (error mapping, batching logic, frame payload encoding).

### Frontend (`ui/` — Vite + TypeScript strict + Tailwind CSS)
`package.json` scripts: `dev` (port 1420, strictPort), `build` (`tsc --noEmit && vite build`), `typecheck`, `test` (vitest). `@tauri-apps/api` v2. `src/types.ts` mirrors `crates/core/src/events.rs` exactly (adjacently tagged `{type, payload}`, camelCase).

Windows 11 dark studio, 3-column layout:
- **Left — Device Mirror**: phone-frame canvas rendering frames (PNG/JPEG via `createImageBitmap`; H.264 via WebCodecs `VideoDecoder`, Annex-B). Mouse → touch: click = tap, drag = swipe, hold = long-press; canvas → device points (letterbox-aware). Quick buttons: Home, Lock, Vol+, Vol−, Rotate. Device name / iOS version / connection badge.
- **Center top — Audio Telemetry**: 60 fps `<canvas>` dB graph (rolling ~10 s, y −90..0 dB, grid), peak trace, noise-floor band, **draggable dashed `Threshold (dB)` line** (drag updates the value and calls `set_threshold`), transient markers `▲ CLICK`, hover readout. `requestAnimationFrame`, typed-array ring buffers, devicePixelRatio-aware.
- **Center bottom — SYS-LOG terminal**: virtualized list (fixed row height, only visible rows rendered) for 50k+ entries; regex search with highlighting + invalid-regex indicator; level filter chips; severity/keyword colors (Error/Fault red, Warning amber, audio keywords cyan, `TRANSIENT` magenta); pause/autoscroll (auto-pause when scrolled up); clear; export (.log/.json).
- **Right — Actions & metrics**: `⚡ Hot Reload` and `Full Rebuild & Deploy` buttons with a build-stage stepper/progress; Docker-OSX card (phase, Start/Stop, CPU % sparkline, RAM used/limit bar); Audio Metrics card (peak, noise floor, threshold, transient count, counters); Doctor/Setup entry.
- **Status bar**: USB link (busid, state), device state, VM phase, build stage, syslog lines/s, mirror fps.
- Toasts for `notification` events and command errors. Shortcuts: `Ctrl+R` hot reload, `Ctrl+Shift+B` rebuild & deploy, `Ctrl+F` log search, `Space` pause log (when focused).
- **Mock mode**: when `window.__TAURI_INTERNALS__` is absent (plain browser), feed synthetic events (waveform, syslog, transients, VM telemetry) so the UI is demoable without the backend.

Pure TS logic (ring buffer, dB↔y mapping, coordinate mapping, log filter/highlight, event reducer) in separate modules with vitest tests.

### Verification (in addition to the cargo steps below)
In `ui/`: `npm install`, `npm run typecheck`, `npm test`, `npm run build` — must produce `ui/dist/index.html`. Build the UI **before** `cargo check -p winios-studio` (Tauri embeds `ui/dist`).

## Rules (all agents)
- Read `CLAUDE.md` first. Follow its coding standards exactly (no unwrap/expect/panic in production code, thiserror, tracing, tokio, CommandRunner for every external process).
- You own ONLY the paths listed under "Ownership". Never edit other crates, the root `Cargo.toml`, `CLAUDE.md`, or `.claude/`.
- Keep every existing public signature in your `lib.rs` (the API contract). You may add items.
- Other agents build concurrently in the same target dir: always scope cargo with `-p winios-studio`; never run `--workspace` commands or `cargo fmt --all`. A "Blocking waiting for file lock" message is normal — just wait.
- Do not commit; the lead architect commits.

## Definition of done
1. `cargo check -p winios-studio` passes.
2. `cargo clippy -p winios-studio --all-targets -- -D warnings` passes with zero warnings.
3. `cargo test -p winios-studio` passes with no hardware, Docker, WSL or network (MockCommandRunner / fixtures / wiremock).
4. `cargo fmt -p winios-studio` applied.
5. Final report: summary of public API added, notable design decisions, anything the integrator must know.
