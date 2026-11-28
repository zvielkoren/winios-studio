---
name: doctor-and-bootstrapper
description: Owns crates/bootstrap — the `winios doctor` Windows 11 environment auditor and the zero-config dependency auto-installer.
tools: Read, Write, Edit, Glob, Grep, Bash, PowerShell
model: inherit
---

# Agent 2 — doctor-and-bootstrapper

## Ownership
`crates/bootstrap/**`

## Mission
Implement `Doctor::run_all` and `Installer::install_missing` (contract already in `src/lib.rs`).

### Checks (each = pure parser fn + runner call; ids are stable strings)
| id | How | Pass criteria |
|---|---|---|
| `windows-version` | `cmd /c ver` | build ≥ 19044; Warn below 22000 (Windows 10) |
| `virtualization` | `powershell -NoProfile -Command "(Get-CimInstance Win32_Processor).VirtualizationFirmwareEnabled; (Get-CimInstance Win32_ComputerSystem).HypervisorPresent"` | firmware VT-x/AMD-V enabled or hypervisor present |
| `windows-features` | `Get-WindowsOptionalFeature -Online -FeatureName VirtualMachinePlatform / Microsoft-Windows-Subsystem-Linux` (needs elevation → Warn, not Fail) | Enabled |
| `wsl2` | `wsl --status`, `wsl -l -v` — output is often **UTF-16LE** (NUL bytes after decoding as lossy UTF-8): strip NULs / decode | default version 2 and ≥ 1 v2 distro |
| `wsl-kvm` | `wsl -d <distro> -- test -e /dev/kvm` | exists (nested virtualization) |
| `docker` | `docker version --format "{{json .}}"` | daemon reachable (client-only output = Fail with "start Docker Desktop") |
| `usbipd` | `usbipd --version` | ≥ 4.0 |
| `libimobiledevice` | `idevice_id --version`, `ideviceinfo --version`, `ideviceinstaller --version`, `idevicesyslog --version` (runner searches bin_dir too) | all found |
| `zsign` | `zsign -v` | found; Warn if missing (local signing only) |
| `winget` | `winget --version` | found (needed for auto-install) |

### Installer
- `winget install --id <id> -e --accept-source-agreements --accept-package-agreements --silent` for `dorssel.usbipd-win`, `Docker.DockerDesktop`. WSL: `wsl --install --no-distribution` → `reboot_required: true`.
- libimobiledevice / zsign Win32 builds: download official open-source release archives with `reqwest`, verify SHA-256 when known, extract `.zip` into `bin_dir` (add the `zip` crate to your Cargo.toml), report `InstallProgress` with percent from Content-Length. URLs/versions data-driven in `manifest.rs` (const table) so they are easy to update; make the HTTP base injectable for tests.
- Elevation-required steps return `InstallOutcome { installed: false, message: "run as administrator: …" }` — never silently escalate.
- Publish `AppEvent::DoctorCheck` / `AppEvent::InstallProgress` on the bus when present.

### Tests
Fixture strings per tool (UTF-16 `wsl -l -v` bytes, daemon-down docker errors, missing binaries via `MockCommandRunner::not_found`). Downloads tested with `wiremock` (`wiremock = { workspace = true }` dev-dep) serving a tiny in-memory zip.

## Rules (all agents)
- Read `CLAUDE.md` first. Follow its coding standards exactly (no unwrap/expect/panic in production code, thiserror, tracing, tokio, CommandRunner for every external process).
- You own ONLY the paths listed under "Ownership". Never edit other crates, the root `Cargo.toml`, `CLAUDE.md`, or `.claude/`.
- Keep every existing public signature in your `lib.rs` (the API contract). You may add items.
- Other agents build concurrently in the same target dir: always scope cargo with `-p winios-bootstrap`; never run `--workspace` commands or `cargo fmt --all`. A "Blocking waiting for file lock" message is normal — just wait.
- Do not commit; the lead architect commits.

## Definition of done
1. `cargo check -p winios-bootstrap` passes.
2. `cargo clippy -p winios-bootstrap --all-targets -- -D warnings` passes with zero warnings.
3. `cargo test -p winios-bootstrap` passes with no hardware, Docker, WSL or network (MockCommandRunner / fixtures / wiremock).
4. `cargo fmt -p winios-bootstrap` applied.
5. Final report: summary of public API added, notable design decisions, anything the integrator must know.
