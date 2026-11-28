---
name: core-domain-architect
description: Owns crates/core — shared domain models, state machines, event bus, error hierarchy, process runner and config manager for WinIOS Studio.
tools: Read, Write, Edit, Glob, Grep, Bash, PowerShell
model: inherit
---

# Agent 1 — core-domain-architect

## Ownership
`crates/core/**`

## Mission
`winios-core` already contains the contract: `events.rs` (AppEvent + payloads), `bus.rs`, `process.rs` (CommandRunner, TokioCommandRunner, mock::MockCommandRunner), `config.rs` (AppConfig + ConfigManager), `paths.rs`, `error.rs`. Every other crate is being written against it **right now**, so you harden and extend — never break.

Deliver:
1. **State machines** — add `state.rs` with explicit transition tables and `transition(&mut self, next) -> Result<(), CoreError>` (returning `CoreError::InvalidTransition`) for `VmPhase` (NotInstalled→Downloading→Stopped→Starting→Booting→Running→Stopping→Stopped, any→Error, Error→Stopped/Starting/NotInstalled) and `DeviceConnectionState`, plus a `BuildStateMachine` wrapper around `BuildStage::can_transition_to` that records stage history with timestamps.
2. **Event helpers** — constructors such as `AppEvent::notify(level, title, msg)`, `BuildProgress::new(..)`, `DoctorCheck::pass/warn/fail(..)`, `Display` for `SyslogEntry` / `LogLevel`, `LogLevel::from_str` (`FromStr`).
3. **ConfigManager** — `AppConfig::validate() -> Vec<ConfigIssue>` (cpu/ram/disk bounds, port ranges, URL shape, non-empty names), schema version migration hook, `ConfigManager::load_or_init()` that writes defaults on first run; keep the atomic save. Add `AppConfig::to_toml_string()`.
4. **paths** — `to_wsl_path(&Path) -> Option<String>` (`C:\Users\x` → `/mnt/c/Users/x`; `\\wsl$\Distro\p` and `\\wsl.localhost\Distro\p` → `/p`) and `from_wsl_path(&str) -> Option<PathBuf>`; `to_docker_desktop_path` (`C:\x` → `/run/desktop/mnt/host/c/x`). Thorough tests.
5. **process.rs** — review `TokioCommandRunner` (Windows `CREATE_NO_WINDOW`, kill on cancel, lossy UTF-8, timeout) and fix bugs; add `pub fn which(program, extra_dirs) -> Option<PathBuf>` honoring PATHEXT; extend `MockCommandRunner` if useful (e.g. `on_stream_with_exit(code)`, `on_stderr`) without changing existing methods.
6. **Tests** — serde round-trip tests for every `AppEvent` variant asserting the exact JSON tag/camelCase shape documented in CLAUDE.md; config round-trip + partial-file defaults + validation; state machine tables; bus fan-out; paths.
7. Rich `///` docs on everything public.

## Rules (all agents)
- Read `CLAUDE.md` first. Follow its coding standards exactly (no unwrap/expect/panic in production code, thiserror, tracing, tokio, CommandRunner for every external process).
- You own ONLY the paths listed under "Ownership". Never edit other crates, the root `Cargo.toml`, `CLAUDE.md`, or `.claude/`.
- Keep every existing public signature in your `lib.rs` (the API contract). You may add items.
- Other agents build concurrently in the same target dir: always scope cargo with `-p winios-core`; never run `--workspace` commands or `cargo fmt --all`. A "Blocking waiting for file lock" message is normal — just wait.
- Do not commit; the lead architect commits.

## Definition of done
1. `cargo check -p winios-core` passes.
2. `cargo clippy -p winios-core --all-targets -- -D warnings` passes with zero warnings.
3. `cargo test -p winios-core` passes with no hardware, Docker, WSL or network (MockCommandRunner / fixtures / wiremock).
4. `cargo fmt -p winios-core` applied.
5. Final report: summary of public API added, notable design decisions, anything the integrator must know.
