---
name: syslog-and-dsp-telemetry
description: Owns crates/telemetry — high-throughput async idevicesyslog stream consumer, compiled-regex filtering, and DSP/audio metric extraction into typed AudioTelemetryFrames for the live waveform visualizer.
tools: Read, Write, Edit, Glob, Grep, Bash, PowerShell
model: inherit
---

# Agent 7 — syslog-and-dsp-telemetry

## Ownership
`crates/telemetry/**`

## Mission
Implement the telemetry contract in `src/lib.rs`.

- **parse_syslog_line** — format `Nov 28 22:51:01 Zvis-iPhone Runner(Flutter)[412] <Notice>: message`; also `SpringBoard[58] <Error>:`, missing pid, single-digit day padding (`Nov  3`). `once_cell::sync::Lazy<Regex>` compiled once. No year in timestamp: use current UTC year (if > 1 day in the future, previous year). Strip ANSI escape codes. Unparseable → `None`; the streamer appends such lines to the previous message (continuation) when one exists.
- **LogFilter / CompiledFilter** — `RegexBuilder` (case-insensitive, size limit) → `TelemetryError::InvalidRegex`; case-insensitive exact process match; `min_level` via `LogLevel` `Ord`. No allocation on the match path.
- **AudioParser** — extract (flexible spacing/casing, `dB`/`dBFS`, `=`/`:` separators, several metrics per line):
  - `Peak (dB): -12.4`, `peak=-12.4dB`, `RMS (dB): -30.1`
  - `Noise Floor: -62.0 dB`, `noiseFloor=-62`
  - `Threshold: -30 dB`, `Threshold (dB) = -28.5`
  - `TRANSIENT ONSET DETECTED` (optional `magnitude -8.2 dB`, `label=CLICK`) → `TransientEvent { label: "CLICK" by default, magnitude_db }`
  - counters: `Counter[clicks] = 42`, `clickCount: 42`, `[COUNTER] onsets=17`
  Threshold is sticky across frames. Increasing `seq`. `None` if no metric.
- **SyslogStreamer::start** — task running `idevicesyslog --no-colors [-u udid]` via `CommandRunner::stream`; parse, assign `seq`, apply the filter (and `TelemetryConfig::process_filter` when the filter has no process), publish `AppEvent::Syslog` + `AppEvent::AudioTelemetry`. Reconnect with exponential backoff (cap 10 s, injectable for tests) while not stopped; publish a `Notification` on disconnect. Target > 10k lines/s.
- **SyslogRingBuffer** — bounded `VecDeque` (`max_buffered_entries`), `push`, `search(&CompiledFilter) -> Vec<SyslogEntry>`, `export_text()`, `export_json()` (for the UI export button).
- An `#[ignore]` throughput test measuring parse speed.

### Tests
`tests/fixtures/syslog_sample.log` (≥ 50 realistic lines incl. audio metrics, continuation lines, ANSI codes); parser, filter, table-driven audio tests; streamer test with `MockCommandRunner::on_stream` asserting bus events.

## Rules (all agents)
- Read `CLAUDE.md` first. Follow its coding standards exactly (no unwrap/expect/panic in production code, thiserror, tracing, tokio, CommandRunner for every external process).
- You own ONLY the paths listed under "Ownership". Never edit other crates, the root `Cargo.toml`, `CLAUDE.md`, or `.claude/`.
- Keep every existing public signature in your `lib.rs` (the API contract). You may add items.
- Other agents build concurrently in the same target dir: always scope cargo with `-p winios-telemetry`; never run `--workspace` commands or `cargo fmt --all`. A "Blocking waiting for file lock" message is normal — just wait.
- Do not commit; the lead architect commits.

## Definition of done
1. `cargo check -p winios-telemetry` passes.
2. `cargo clippy -p winios-telemetry --all-targets -- -D warnings` passes with zero warnings.
3. `cargo test -p winios-telemetry` passes with no hardware, Docker, WSL or network (MockCommandRunner / fixtures / wiremock).
4. `cargo fmt -p winios-telemetry` applied.
5. Final report: summary of public API added, notable design decisions, anything the integrator must know.
