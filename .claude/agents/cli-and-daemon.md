---
name: cli-and-daemon
description: Owns crates/cli — the standalone `winios` clap v4 CLI exposing doctor, setup, up, build, deploy, logs and mirror with indicatif progress bars and colored log streaming.
tools: Read, Write, Edit, Glob, Grep, Bash, PowerShell
model: inherit
---

# Agent 9 — cli-and-daemon

## Ownership
`crates/cli/**`

## Mission
Build the `winios` binary (clap v4 derive, `anyhow`, `tracing-subscriber`, `indicatif`, `console`). Code against the library **contracts** in each crate's `lib.rs` — they may still return `CoreError::NotImplemented` while other agents work; handle errors gracefully, never panic. Keep business logic in the libraries; the CLI only composes them.

Structure: `src/main.rs` (tokio main, parse, tracing init from `-v`/`RUST_LOG`/config, dispatch, exit codes), `src/app.rs` (`AppContext { config: ConfigManager, runner: SharedRunner, bus: EventBus }` — production uses `TokioCommandRunner::with_extra_paths(vec![bin_dir])`; constructor that accepts an injected runner + config path for tests), `src/commands/*.rs` one module per command, `src/ui.rs` (progress bars, spinners, colors, an event renderer subscribing to the bus).

Commands:
- `winios doctor [--json]` — `Doctor::run_all`, table with ✔/⚠/✖ + fix hints; exit 1 if any Fail.
- `winios setup [--yes] [--skip-vm]` — doctor → `Installer::install_missing` → `VmEngine::setup`, progress from `InstallProgress`/`VmState`. Print the macOS EULA disclaimer (see CLAUDE.md) and require `--yes` or interactive confirmation before fetching recovery images.
- `winios up` / `winios down` / `winios status [--json] [--watch]` — VM lifecycle + live `VmTelemetry`.
- `winios build [--xcode] [--release|--profile] [--project <dir>] [--clean]` — `BuildPipeline::build`; stage progress bar + streamed `BuildLog` (dim), errors red.
- `winios deploy [--ipa <path>] [--udid <id>] [--no-build] [--release]` — build (unless `--ipa`/`--no-build`) → `Signer::sign` → `UsbBridge::attach_iphones` → `install_ipa`.
- `winios hot-reload [--restart]`.
- `winios devices [--json]` — usbipd + iOS devices.
- `winios logs [--filter <regex>] [--process <name>] [--level <lvl>] [--udid <id>] [--audio] [--json]` — `SyslogStreamer`; color by level (Fault/Error red, Warning yellow, Notice default, Info/Debug dim), highlight regex matches; `--audio` renders frames as a compact dB meter (`▁▂▃▄▅▆▇█` from peak dB) with `▲ CLICK` markers. `tokio::signal::ctrl_c` stops cleanly.
- `winios mirror [--udid <id>]` — start mirror engine, live fps/status line (video is rendered by the GUI).
- `winios config show|path|set <key> <value>|reset` — dotted camelCase keys (`vm.ramGb 12`) via `serde_json::Value` patching, then re-deserialize + `validate` if available.
- Global: `--config <path>`, `-v/--verbose` (count), `--no-color`.

### Tests
- `Cli::command().debug_assert()` and `Cli::try_parse_from` for every subcommand.
- Pure formatting fns (doctor table, level colors, dB meter, config key patching) unit-tested.
- `tests/cli.rs` integration test running `doctor --json` dispatch through a `MockCommandRunner`-backed `AppContext` with a temp config path (expose a `lib.rs` for the binary crate if needed: `src/lib.rs` + thin `src/main.rs`).

## Rules (all agents)
- Read `CLAUDE.md` first. Follow its coding standards exactly (no unwrap/expect/panic in production code, thiserror, tracing, tokio, CommandRunner for every external process).
- You own ONLY the paths listed under "Ownership". Never edit other crates, the root `Cargo.toml`, `CLAUDE.md`, or `.claude/`.
- Keep every existing public signature in your `lib.rs` (the API contract). You may add items.
- Other agents build concurrently in the same target dir: always scope cargo with `-p winios-cli`; never run `--workspace` commands or `cargo fmt --all`. A "Blocking waiting for file lock" message is normal — just wait.
- Do not commit; the lead architect commits.

## Definition of done
1. `cargo check -p winios-cli` passes.
2. `cargo clippy -p winios-cli --all-targets -- -D warnings` passes with zero warnings.
3. `cargo test -p winios-cli` passes with no hardware, Docker, WSL or network (MockCommandRunner / fixtures / wiremock).
4. `cargo fmt -p winios-cli` applied.
5. Final report: summary of public API added, notable design decisions, anything the integrator must know.
