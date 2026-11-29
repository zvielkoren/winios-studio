# WinIOS Studio — Engineering Guide (CLAUDE.md)

WinIOS Studio (`winios-studio`) is an open-source Windows 11 desktop app (Tauri v2) and
CLI (`winios`) written in 100% Rust that lets developers build, sign, deploy, mirror
and debug iOS / Flutter apps without owning a Mac. It orchestrates:

- **Docker-OSX on WSL2/KVM** for a headless macOS build host,
- **usbipd-win** to forward the iPhone's USB connection into WSL2,
- **libimobiledevice** for device info, `.ipa` install and `idevicesyslog`,
- **zsign / AltServer / Sideloadly / Apple Developer certs** for code signing,
- **UxPlay / QuickTime USB capture + WebDriverAgent** for screen mirroring and touch input.

> macOS licensing: Apple's macOS EULA only permits running macOS on Apple-branded
> hardware. WinIOS Studio never bundles macOS; it only fetches images from Apple's
> official recovery servers on explicit user request. Users are responsible for license
> compliance. Keep this disclaimer in the README and `winios setup` output.

## Workspace layout & ownership

| Path | Crate | Kind | Depends on (internal) |
|---|---|---|---|
| `crates/core` | `winios-core` | lib | — |
| `crates/bootstrap` | `winios-bootstrap` | lib | core |
| `crates/vm-engine` | `winios-vm-engine` | lib | core |
| `crates/build-pipeline` | `winios-build-pipeline` | lib | core |
| `crates/signer` | `winios-signer` | lib | core |
| `crates/usb-bridge` | `winios-usb-bridge` | lib | core |
| `crates/telemetry` | `winios-telemetry` | lib | core |
| `crates/mirror-engine` | `winios-mirror-engine` | lib | core |
| `crates/updater` | `winios-updater` | lib | core |
| `crates/cli` | `winios-cli` (bin `winios`) | bin | all libs |
| `src-tauri` | `winios-studio` | bin + lib | all libs |
| `ui/` | Vite + TypeScript + Tailwind frontend | — | Tauri IPC |

**Strict boundaries**

1. Library crates depend only on `winios-core` — never on each other. If two
   libraries need the same type, it lives in `winios-core`.
2. Only `crates/cli` and `src-tauri` compose libraries together.
3. Each crate owns its directory exclusively. Do not edit files outside the crate
   you own (including the root `Cargo.toml`). Add new third-party dependencies to
   **your crate's** `Cargo.toml` (prefer `{ workspace = true }` entries that already
   exist; otherwise add an explicit version in your crate).
4. Fixtures for tests live inside the owning crate (`crates/<name>/tests/fixtures/`).

## Public API contracts

Every library's `src/lib.rs` ships with the public facade (types + method signatures)
already defined. These signatures are **the contract** consumed by `cli` and
`src-tauri`:

- You may **add** new public items, modules, error variants and struct fields
  (when the struct has a constructor or `Default`).
- You must **not** rename, remove, or change the signature of an existing public item.
- Move implementations into modules (`src/doctor.rs`, `src/usbipd.rs`, …) and
  re-export from `lib.rs` as needed.

| Crate | Facade |
|---|---|
| core | `AppEvent` + all event payloads, `EventBus`, `CommandRunner`/`TokioCommandRunner`/`process::mock::MockCommandRunner`, `CommandSpec`, `CommandOutput`, `LineStream`, `StreamLine`, `AppConfig` + sections, `ConfigManager`, `paths::*`, `CoreError` |
| bootstrap | `Doctor::{new, run_all}`, `Installer::{new, install_missing}`, `InstallOutcome`, `BootstrapError` |
| vm-engine | `VmEngine::{new, config, status, setup, start, stop, telemetry, spawn_telemetry_poller, ssh_spec, exec}`, `SetupOptions`, `VmError` |
| build-pipeline | `BuildPipeline::{new, build, hot_reload, hot_restart}`, `BuildRequest`, `BuildKind`, `BuildConfiguration`, `BuildArtifact`, `BuildError` |
| signer | `Signer::{new, sign, parse_profile, list_identities}`, `SignedArtifact`, `ProvisioningProfile`, `SigningIdentity`, `SignError` |
| usb-bridge | `UsbBridge::{new, list_usb_devices, attach_iphones, detach, list_ios_devices, device_info, install_ipa, uninstall_app, list_apps, launch_app, spawn_watcher}`, `UsbipdDevice`, `InstalledApp`, `UsbError` |
| telemetry | `SyslogStreamer::{new, start}`, `SyslogHandle::{stop, join}`, `LogFilter::compile`, `CompiledFilter::matches`, `parse_syslog_line`, `AudioParser::{new, parse}`, `TelemetryError` |
| mirror-engine | `MirrorEngine::{new, start, stop, status, subscribe_frames, wda}`, `WdaClient::{new, base_url, is_ready, gesture, press, window_size, screenshot}`, `VideoFrame`, `FrameFormat`, `MirrorError` |
| updater | `UpdateChecker::{new, with_http_client, check, download_installer}`, `UpdateStatus`, `ReleaseInfo`, `ReleaseAsset`, `AssetKind`, `UpdateState`, `should_auto_check`, `default_download_dir`, `UpdateError` |

## Shared event / IPC schema

All runtime state flows through `winios_core::EventBus` as `AppEvent`
(`crates/core/src/events.rs`). Serialization is adjacently tagged with camelCase:

```json
{ "type": "syslog", "payload": { "seq": 1, "timestamp": "2026-11-28T10:00:00Z", "deviceName": "iPhone", "process": "Runner", "subsystem": null, "pid": 412, "level": "notice", "message": "Peak (dB): -12.4" } }
```

Variants: `doctorCheck`, `installProgress`, `vmState`, `vmTelemetry`, `deviceStatus`,
`usbLink`, `buildProgress`, `buildLog`, `signProgress`, `deployProgress`, `syslog`,
`audioTelemetry`, `mirrorStatus`, `notification`. The UI mirrors these in
`ui/src/types.ts` — keep them in sync whenever `events.rs` changes.

**Tauri transport**
- All `AppEvent`s are forwarded to the webview as the Tauri event **`app-event`**.
- High-rate data uses `tauri::ipc::Channel`: mirror video frames (`start_mirror`
  takes a `Channel<MirrorFramePayload>`), and the UI batches syslog rendering with
  `requestAnimationFrame`.
- Commands are `#[tauri::command] async fn …(...) -> Result<T, CommandError>` where
  `CommandError` serializes to `{ "kind": string, "message": string }`.

## Rust coding standards

- **No `unwrap()` / `expect()` / `panic!` / `todo!` / `unimplemented!` in production code.**
  The workspace lints warn on them and CI runs clippy with `-D warnings`.
  Tests may use them: unit test modules are covered by
  `#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]`
  at the top of each `lib.rs`; integration test files (`tests/*.rs`) must start with
  `#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]`.
- Errors: `thiserror` enums in libraries (wrap `CoreError` via `#[from]`); `anyhow`
  only in binaries (`cli`, `src-tauri` glue).
- Async: `tokio` everywhere. Never block the runtime — no `std::thread::sleep`, no
  blocking IO in async fns (use `tokio::fs` or `spawn_blocking`). Stream process
  output line-by-line via `CommandRunner::stream`; never buffer unbounded output.
- **All external processes go through `winios_core::CommandRunner`.** Never call
  `std::process::Command` / `tokio::process::Command` directly outside
  `crates/core/src/process.rs`. This is what makes everything testable without
  hardware.
- HTTP goes through `reqwest` (rustls). Tests use `wiremock` or pure parsing functions.
- Instrument public async fns with `#[tracing::instrument(skip(self, ...))]`; log
  with `tracing::{debug, info, warn, error}` — never `println!` in libraries.
- Cancellation via `tokio_util::sync::CancellationToken`; long-running tasks return
  `JoinHandle<()>` and exit promptly when cancelled.
- Parsing of tool output lives in pure functions (`fn parse_usbipd_list(&str) -> …`)
  with unit tests on realistic fixtures.
- Never store secrets in config or logs. Passwords come from environment variables
  referenced by name.
- `#![deny(unsafe_code)]` is workspace-wide.
- Windows paths: use `PathBuf`, never string concatenation. Convert to WSL paths
  (`C:\x` → `/mnt/c/x`) with a dedicated, tested helper.
- Public items get `///` doc comments.

## Verification (per crate, before declaring done)

Multiple agents may build concurrently — always scope cargo to your package:

```powershell
cargo check -p <crate>
cargo clippy -p <crate> --all-targets -- -D warnings
cargo test -p <crate>
cargo fmt -p <crate>
```

Whole-workspace gate (lead / CI only):

```powershell
cargo check --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

All tests must pass on a machine with **no** iPhone, Docker, WSL or network: use
`MockCommandRunner`, fixture files and `wiremock`. Tests that need real hardware are
`#[ignore]`d with a reason.

## Releases & updates

- Installers: `npm --prefix ui run tauri -- build` → `target/release/bundle/{nsis,msi}`. The
  version comes from the root `Cargo.toml` (`tauri.conf.json` has no `version`).
- Pushing a `v<version>` tag runs `.github/workflows/release.yml`, which publishes the
  installers, the CLI zip and `SHA256SUMS.txt` as a GitHub Release.
- `winios-updater` reads those releases. It must never launch an installer whose SHA-256 it
  could not verify.

## Frontend

- `ui/` — Vite + TypeScript (strict) + Tailwind CSS, no heavy framework required.
- `npm --prefix ui run build` emits `ui/dist`, which `src-tauri/tauri.conf.json`
  serves (`frontendDist: ../ui/dist`).
- Dark Windows 11 look (Mica-like surfaces, Segoe UI Variable, accent `#4f8cff`).
