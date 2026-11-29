# Contributing to WinIOS Studio

Thanks for helping make iOS development possible on Windows! This guide covers how
the repository is organised and what a mergeable pull request looks like.

## Prerequisites

- Windows 11 (or Windows 10 21H2+) x64
- Rust stable (MSRV in `Cargo.toml`, `rustup component add clippy rustfmt`)
- Node.js 20+ and npm (for the `ui/` frontend)
- Optional, for end-to-end testing with real hardware: WSL2, Docker Desktop,
  `usbipd-win`, libimobiledevice, an iPhone. **None of these are needed to build or
  run the test suite.**

## Repository layout

The workspace is split into crates with strict boundaries; read
[`CLAUDE.md`](CLAUDE.md) for the authoritative rules. In short:

- `crates/core` — shared events, config, errors and the `CommandRunner` process abstraction.
- `crates/{bootstrap,vm-engine,build-pipeline,signer,usb-bridge,telemetry,mirror-engine}` —
  feature libraries. They depend only on `winios-core`, never on each other.
- `crates/cli` — the `winios` binary.
- `src-tauri` + `ui/` — the desktop app.

## Development workflow

```powershell
# frontend (needed once before building src-tauri, which embeds ui/dist)
npm --prefix ui install
npm --prefix ui run build

# full gate — the same checks CI runs
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
npm --prefix ui run typecheck
npm --prefix ui test

# run things
cargo run -p winios-cli -- doctor
cargo tauri dev        # requires `cargo install tauri-cli --version "^2"`
npm --prefix ui run dev  # UI only, with synthetic mock data
```

## Coding standards

- No `unwrap()`, `expect()`, `panic!`, `todo!` or `unimplemented!` in production code
  (clippy enforces this). Tests may use them.
- `thiserror` for library errors, `anyhow` only in binaries.
- Async everywhere with `tokio`; never block the runtime.
- **Every external process goes through `winios_core::CommandRunner`.** This keeps all
  logic testable with `MockCommandRunner` — new features without mock-based tests will
  not be merged.
- Parse tool output in pure functions and test them against realistic fixtures.
- Use `tracing` for logs, never `println!` in libraries. Never log secrets.
- Keep `ui/src/types.ts` in sync with `crates/core/src/events.rs`.

## Pull requests

1. Open an issue first for large changes.
2. Keep PRs focused on one crate where possible.
3. Include tests and update docs (`README.md`, crate docs) when behaviour changes.
4. Make sure CI is green.
5. By contributing you agree your work is licensed under the MIT license.

## Legal

WinIOS Studio never distributes macOS or any Apple proprietary software. Do not add
code that bundles, mirrors or redistributes Apple images, keys or binaries. Recovery
images may only be fetched from Apple's own servers at the user's explicit request.
Apple's macOS license restricts virtualization to Apple-branded hardware; users are
responsible for complying with the licenses that apply to them.
