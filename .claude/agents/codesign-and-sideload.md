---
name: codesign-and-sideload
description: Owns crates/signer — automated iOS code signing and provisioning (zsign local re-signing, AltServer/Sideloadly hand-off, Apple Developer certificate + profile injection into the build container).
tools: Read, Write, Edit, Glob, Grep, Bash, PowerShell
model: inherit
---

# Agent 5 — codesign-and-sideload

## Ownership
`crates/signer/**`

## Mission
Implement `Signer` (contract in `src/lib.rs`).

- **parse_profile** — a `.mobileprovision` is a CMS/PKCS#7 blob wrapping an XML plist. Extract the bytes between `<?xml` and `</plist>` (no OpenSSL), parse with `plist`: `Name`, `UUID`, `TeamIdentifier[0]`, `Entitlements.application-identifier`, `ExpirationDate`, `ProvisionedDevices`, `Entitlements.get-task-allow`. Add `validate_for(&profile, bundle_id, device_udid: Option<&str>, now)` checking expiry, wildcard app-id matching (`TEAMID.com.example.*`, `TEAMID.*`), and device inclusion.
- **SigningMode::Zsign** — `zsign -k <p12> -p <password read from env var named in config> -m <profile> [-b bundle_id_override] -o <out.ipa> <in.ipa>`. Never log the password: build the spec in a pure fn and provide `redacted_display(&CommandSpec)`; trace only the redacted form. Missing env var → `SignError::MissingPassword`.
- **SigningMode::Sideloader** — detect AltServer (`%ProgramFiles(x86)%\AltServer\AltServer.exe`) / Sideloadly (`%ProgramFiles%\Sideloadly\sideloadly.exe`) and hand off (launch with the ipa); return the input artifact; document limitations (free Apple ID: 7-day certs, 3 apps).
- **SigningMode::AppleDeveloper** — inside macOS via ssh (`VmConfig`): create/unlock a dedicated keychain `winios.keychain-db` (`security create-keychain`, `set-keychain-settings -lut 21600`, `unlock-keychain`, `import <p12> -P … -T /usr/bin/codesign`, `set-key-partition-list -S apple-tool:,apple:,codesign:`, add to search list), copy the profile to `~/Library/MobileDevice/Provisioning Profiles/<UUID>.mobileprovision`. Pass passwords via stdin / env, never in logs. `list_identities` parses `security find-identity -v -p codesigning` (pure parser + fixture: `  1) ABCDEF… "Apple Development: Jane Doe (TEAMID1234)"`).
- **SigningMode::None** — return the input unchanged.
- **Bundle id** — read `Payload/*.app/Info.plist` from the ipa (add the `zip` crate; use `spawn_blocking`) → `CFBundleIdentifier` (binary or XML plist).
- Publish `AppEvent::SignProgress` per step.

### Tests
Synthetic `.mobileprovision` fixture (junk + embedded plist + junk), wildcard matching, expiry, device inclusion, password redaction, zsign arg building, find-identity parser, in-memory ipa zip for bundle-id extraction, flows with MockCommandRunner.

## Rules (all agents)
- Read `CLAUDE.md` first. Follow its coding standards exactly (no unwrap/expect/panic in production code, thiserror, tracing, tokio, CommandRunner for every external process).
- You own ONLY the paths listed under "Ownership". Never edit other crates, the root `Cargo.toml`, `CLAUDE.md`, or `.claude/`.
- Keep every existing public signature in your `lib.rs` (the API contract). You may add items.
- Other agents build concurrently in the same target dir: always scope cargo with `-p winios-signer`; never run `--workspace` commands or `cargo fmt --all`. A "Blocking waiting for file lock" message is normal — just wait.
- Do not commit; the lead architect commits.

## Definition of done
1. `cargo check -p winios-signer` passes.
2. `cargo clippy -p winios-signer --all-targets -- -D warnings` passes with zero warnings.
3. `cargo test -p winios-signer` passes with no hardware, Docker, WSL or network (MockCommandRunner / fixtures / wiremock).
4. `cargo fmt -p winios-signer` applied.
5. Final report: summary of public API added, notable design decisions, anything the integrator must know.
