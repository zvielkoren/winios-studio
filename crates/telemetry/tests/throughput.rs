#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Throughput benchmarks. Run explicitly:
//! `cargo test -p winios-telemetry --release --test throughput -- --ignored --nocapture`

use std::sync::Arc;
use std::time::{Duration, Instant};

use winios_core::process::mock::MockCommandRunner;
use winios_core::{AppEvent, EventBus, TelemetryConfig};
use winios_telemetry::{
    parse_syslog_line, AudioParser, LogFilter, ReconnectPolicy, SyslogStreamer,
};

const SAMPLE: &str = include_str!("fixtures/syslog_sample.log");
const TARGET_LINES_PER_SEC: f64 = 10_000.0;

#[test]
#[ignore = "benchmark; run explicitly with --ignored (ideally --release)"]
fn parse_throughput_exceeds_target() {
    let lines: Vec<&str> = SAMPLE.lines().collect();
    let total = 200_000usize;
    let filter = LogFilter::for_process("Runner").compile().unwrap();
    let mut audio = AudioParser::new();
    let start = Instant::now();
    let mut parsed = 0usize;
    let mut frames = 0usize;
    for line in lines.iter().cycle().take(total) {
        if let Some(e) = parse_syslog_line(line) {
            parsed += 1;
            if filter.matches(&e) && audio.parse(&e).is_some() {
                frames += 1;
            }
        }
    }
    let elapsed = start.elapsed();
    let rate = total as f64 / elapsed.as_secs_f64();
    eprintln!("parsed {parsed}/{total} lines, {frames} frames in {elapsed:?}: {rate:.0} lines/s");
    assert!(parsed > 0 && frames > 0);
    assert!(rate > TARGET_LINES_PER_SEC, "{rate:.0} lines/s");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "benchmark; run explicitly with --ignored (ideally --release)"]
async fn streamer_throughput_exceeds_target() {
    let total = 100_000usize;
    let lines: Vec<String> = SAMPLE
        .lines()
        .filter(|l| !l.starts_with('['))
        .cycle()
        .take(total)
        .map(str::to_string)
        .collect();
    let mock = Arc::new(MockCommandRunner::new());
    mock.on_stream("idevicesyslog", &[], lines);
    let bus = EventBus::new(1 << 20);
    let mut rx = bus.subscribe();
    let config = TelemetryConfig {
        process_filter: None,
        ..TelemetryConfig::default()
    };
    let streamer = SyslogStreamer::new(mock, config, bus).with_reconnect_policy(
        ReconnectPolicy::new(Duration::from_secs(60), Duration::from_secs(60)),
    );
    let start = Instant::now();
    let handle = streamer.start(None, LogFilter::default()).unwrap();
    let mut entries = 0usize;
    while let Ok(ev) = rx.recv().await {
        match ev {
            AppEvent::Syslog(_) => entries += 1,
            AppEvent::Notification(_) => break,
            _ => {}
        }
    }
    let elapsed = start.elapsed();
    handle.stop();
    handle.join().await;
    let rate = total as f64 / elapsed.as_secs_f64();
    eprintln!("streamed {entries} entries from {total} lines in {elapsed:?}: {rate:.0} lines/s");
    assert!(entries > 0);
    assert!(rate > TARGET_LINES_PER_SEC, "{rate:.0} lines/s");
}
