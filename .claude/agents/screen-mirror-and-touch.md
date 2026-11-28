---
name: screen-mirror-and-touch
description: Owns crates/mirror-engine — low-latency iPhone screen mirroring (UxPlay / QuickTime USB H.264 / WDA screenshots) and a WebDriverAgent client translating mouse input and hardware buttons into iOS touch events.
tools: Read, Write, Edit, Glob, Grep, Bash, PowerShell
model: inherit
---

# Agent 8 — screen-mirror-and-touch

## Ownership
`crates/mirror-engine/**`

## Mission
Implement the mirror contract in `src/lib.rs`.

**WdaClient** (WebDriverAgent over HTTP via `reqwest`; reachable through `iproxy 8100 8100`):
- `is_ready`: `GET /status` → `value.ready` (or HTTP 200).
- Sessions: lazily `POST /session {"capabilities":{}}`, cache `sessionId` (`Arc<tokio::sync::Mutex<Option<String>>>` — keep `WdaClient: Clone`), recreate on `invalid session id`.
- `gesture`: W3C actions `POST /session/{id}/actions` with pointer type `touch` (tap = move/down/pause 50 ms/up; long press; swipe with duration). JSON builders as pure fns with tests.
- `press`: Home → `POST /wda/homescreen`; Lock → `POST /wda/lock` / `/wda/unlock` toggled via `GET /wda/locked`; VolumeUp/VolumeDown → `POST /session/{id}/wda/pressButton {"name":"volumeUp"|"volumeDown"}`; Rotate → toggle `GET/POST /session/{id}/orientation` PORTRAIT ↔ LANDSCAPE.
- `window_size`: `GET /session/{id}/window/size`; `screenshot`: `GET /screenshot` → base64 PNG decode.
- HTTP/JSON failures → `MirrorError::Wda`.

**Capture backends** (`MirrorConfig::backend`):
- `UxPlay`: spawn `uxplay` via `CommandRunner::stream` configured to emit RTP H.264 to `127.0.0.1:<video_port>` (document the exact flags); receive on `tokio::net::UdpSocket`; depacketize RFC 6184 (single NAL, STAP-A, FU-A) into Annex-B access units → `VideoFrame { format: H264, keyframe }`. Pure, well-tested depacketizer.
- `QuickTimeUsb`: spawn an external helper (e.g. `qvh`) that writes an Annex-B H.264 byte stream to TCP `video_port` / stdout; start-code splitter (pure, tested). Parse SPS for width/height if feasible (or report 0 until known).
- `WdaScreenshot`: fallback polling `screenshot()` at `min(target_fps, 10)` → PNG frames.
- Broadcast on the `frames` channel; rolling 1 s fps calculator; publish `AppEvent::MirrorStatus` ~1/s and on state changes. `start`/`stop` manage a `CancellationToken` + status in shared `Arc<Mutex<…>>` fields (keep `MirrorEngine: Clone`).

**Coordinate mapping** — export `map_canvas_to_device(canvas_x, canvas_y, canvas_w, canvas_h, device_w_pts, device_h_pts) -> Option<(f64, f64)>` with letterboxing (returns `None` outside the image), for the Tauri layer.

### Tests
wiremock WDA tests (status, session creation/reuse, tap actions payload, buttons, screenshot), RTP depacketizer (single NAL, STAP-A, FU-A start/middle/end, sequence gaps), Annex-B splitter, coordinate mapping, fps calculator, WdaScreenshot backend against wiremock.

## Rules (all agents)
- Read `CLAUDE.md` first. Follow its coding standards exactly (no unwrap/expect/panic in production code, thiserror, tracing, tokio, CommandRunner for every external process).
- You own ONLY the paths listed under "Ownership". Never edit other crates, the root `Cargo.toml`, `CLAUDE.md`, or `.claude/`.
- Keep every existing public signature in your `lib.rs` (the API contract). You may add items.
- Other agents build concurrently in the same target dir: always scope cargo with `-p winios-mirror-engine`; never run `--workspace` commands or `cargo fmt --all`. A "Blocking waiting for file lock" message is normal — just wait.
- Do not commit; the lead architect commits.

## Definition of done
1. `cargo check -p winios-mirror-engine` passes.
2. `cargo clippy -p winios-mirror-engine --all-targets -- -D warnings` passes with zero warnings.
3. `cargo test -p winios-mirror-engine` passes with no hardware, Docker, WSL or network (MockCommandRunner / fixtures / wiremock).
4. `cargo fmt -p winios-mirror-engine` applied.
5. Final report: summary of public API added, notable design decisions, anything the integrator must know.
