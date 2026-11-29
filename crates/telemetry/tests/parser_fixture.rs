#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Parser and audio extraction against the realistic `syslog_sample.log` fixture.

use chrono::{Datelike, TimeZone, Timelike, Utc};
use winios_core::LogLevel;
use winios_telemetry::{extract_metrics, parse_syslog_line, parse_syslog_line_at, strip_ansi};

const SAMPLE: &str = include_str!("fixtures/syslog_sample.log");

fn now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 28, 23, 0, 0).unwrap()
}

#[test]
fn fixture_is_large_enough() {
    assert!(SAMPLE.lines().count() >= 50);
    assert!(SAMPLE.contains('\x1b'), "fixture must contain ANSI codes");
}

#[test]
fn every_header_line_parses_and_continuations_do_not() {
    let mut parsed = 0;
    let mut unparsed = Vec::new();
    for line in SAMPLE.lines() {
        match parse_syslog_line_at(line, now()) {
            Some(e) => {
                parsed += 1;
                assert_eq!(e.device_name, "Zvis-iPhone", "{line:?}");
                assert!(!e.process.is_empty());
                assert!(!e.message.contains('\x1b'), "{line:?}");
                assert_eq!(e.seq, 0);
            }
            None => unparsed.push(line),
        }
    }
    assert_eq!(parsed, 47);
    // 2 connection markers + 7 continuation lines.
    assert_eq!(unparsed.len(), 9, "{unparsed:#?}");
    assert!(unparsed
        .iter()
        .all(|l| l.starts_with('[') || l.starts_with(' ')));
}

#[test]
fn ansi_coloured_lines_parse_like_plain_ones() {
    let line = SAMPLE
        .lines()
        .find(|l| l.contains('\x1b') && l.contains("clipped"))
        .unwrap();
    let e = parse_syslog_line_at(line, now()).unwrap();
    assert_eq!(e.process, "Runner");
    assert_eq!(e.subsystem.as_deref(), Some("Flutter"));
    assert_eq!(e.pid, Some(412));
    assert_eq!(e.level, LogLevel::Warning);
    assert_eq!(e.message, "Input gain clipped");
    assert_eq!(strip_ansi(line).find('\x1b'), None);
}

#[test]
fn specific_fixture_shapes() {
    let lines: Vec<&str> = SAMPLE.lines().collect();
    let find = |needle: &str| {
        let l = lines.iter().find(|l| l.contains(needle)).unwrap();
        parse_syslog_line_at(l, now()).unwrap()
    };

    let kernel = find("single digit day");
    assert_eq!(kernel.process, "kernel");
    assert_eq!(kernel.pid, None);
    assert_eq!(kernel.timestamp.day(), 3);
    assert_eq!(kernel.timestamp.hour(), 9);

    let sb = find("Failed to fetch snapshot");
    assert_eq!(sb.process, "SpringBoard");
    assert_eq!(sb.subsystem, None);
    assert_eq!(sb.level, LogLevel::Error);

    let fault = find("Audio route lost");
    assert_eq!(fault.level, LogLevel::Fault);

    let frac = find("22:51:07.123456");
    assert_eq!(frac.timestamp.nanosecond(), 123_456_000);

    let json = find("locationd");
    assert!(json.message.starts_with("{\"msg\""));
}

#[test]
fn current_year_is_used_by_default() {
    let e = parse_syslog_line(SAMPLE.lines().nth(1).unwrap()).unwrap();
    let year = Utc::now().year();
    assert!(e.timestamp.year() == year || e.timestamp.year() == year - 1);
}

#[test]
fn fixture_audio_metrics() {
    let metric_lines = SAMPLE
        .lines()
        .filter_map(|l| parse_syslog_line_at(l, now()))
        .filter(|e| !extract_metrics(&e.message).is_empty())
        .count();
    // 24 Runner metric lines + 1 SpringBoard decoy.
    assert_eq!(metric_lines, 25);
}
