#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! End-to-end streamer tests driven by `MockCommandRunner` (no device needed).

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::broadcast::{error::TryRecvError, Receiver};
use winios_core::process::mock::MockCommandRunner;
use winios_core::{
    AppEvent, AudioTelemetryFrame, EventBus, LogLevel, Notification, NotificationLevel,
    SyslogEntry, TelemetryConfig,
};
use winios_telemetry::{LogFilter, ReconnectPolicy, SyslogStreamer, TelemetryError};

const SAMPLE: &str = include_str!("fixtures/syslog_sample.log");

fn sample_lines() -> Vec<String> {
    SAMPLE.lines().map(str::to_string).collect()
}

fn drain(rx: &mut Receiver<AppEvent>) -> Vec<AppEvent> {
    let mut out = Vec::new();
    loop {
        match rx.try_recv() {
            Ok(e) => out.push(e),
            Err(TryRecvError::Empty | TryRecvError::Closed) => return out,
            Err(TryRecvError::Lagged(n)) => panic!("lagged by {n}"),
        }
    }
}

async fn wait_for<F>(rx: &mut Receiver<AppEvent>, mut pred: F) -> Vec<AppEvent>
where
    F: FnMut(&AppEvent) -> bool,
{
    let mut seen = Vec::new();
    let res = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let ev = rx.recv().await.unwrap();
            let done = pred(&ev);
            seen.push(ev);
            if done {
                return;
            }
        }
    })
    .await;
    assert!(res.is_ok(), "timed out; saw {seen:#?}");
    seen
}

type Split = (
    Vec<SyslogEntry>,
    Vec<AudioTelemetryFrame>,
    Vec<Notification>,
);

fn split(events: &[AppEvent]) -> Split {
    let mut s = Vec::new();
    let mut a = Vec::new();
    let mut n = Vec::new();
    for e in events {
        match e {
            AppEvent::Syslog(x) => s.push(x.clone()),
            AppEvent::AudioTelemetry(x) => a.push(x.clone()),
            AppEvent::Notification(x) => n.push(x.clone()),
            other => panic!("unexpected event {other:?}"),
        }
    }
    (s, a, n)
}

fn slow_reconnect() -> ReconnectPolicy {
    ReconnectPolicy::new(Duration::from_secs(30), Duration::from_secs(30))
}

#[tokio::test]
async fn streams_fixture_and_publishes_syslog_and_audio_events() {
    let mock = Arc::new(MockCommandRunner::new());
    mock.on_stream("idevicesyslog", &["--no-colors"], sample_lines());
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let streamer = SyslogStreamer::new(mock.clone(), TelemetryConfig::default(), bus)
        .with_reconnect_policy(slow_reconnect());

    let handle = streamer.start(None, LogFilter::default()).unwrap();
    let mut events = wait_for(&mut rx, |e| matches!(e, AppEvent::Notification(_))).await;
    handle.stop();
    tokio::time::timeout(Duration::from_secs(2), handle.join())
        .await
        .expect("task stops promptly while waiting to reconnect");
    events.extend(drain(&mut rx));

    assert!(mock.was_called("idevicesyslog", &["--no-colors"]));
    assert_eq!(mock.calls().len(), 1, "no reconnect within the test window");

    let (syslog, audio, notes) = split(&events);

    // Default TelemetryConfig::process_filter = "Runner".
    assert!(syslog.iter().all(|e| e.process == "Runner"), "{syslog:#?}");
    assert_eq!(syslog.len(), 35);
    assert!(syslog.windows(2).all(|w| w[1].seq > w[0].seq));

    // Continuation lines were merged into the preceding entry.
    let exc = syslog
        .iter()
        .find(|e| e.message.contains("Unhandled exception"))
        .unwrap();
    assert_eq!(exc.level, LogLevel::Error);
    assert_eq!(exc.message.lines().count(), 4);
    assert!(exc.message.ends_with("(dart:async/zone.dart:1406:47)"));
    let cfg = syslog
        .iter()
        .find(|e| e.message.contains("Detected config"))
        .unwrap();
    assert!(cfg.message.contains("\"channels\": 1"));
    assert!(syslog.iter().all(|e| !e.message.contains('\x1b')));

    // Audio frames: every Runner metric line, SpringBoard decoy excluded.
    assert_eq!(audio.len(), 24);
    assert!(audio.iter().all(|f| f.source == "Runner"));
    assert!(audio.windows(2).all(|w| w[1].seq == w[0].seq + 1));
    assert_eq!(audio[0].seq, 1);
    assert!(audio.iter().all(|f| f.peak_db != Some(-99.0)));

    assert!(
        audio.iter().all(|f| f.threshold_db.is_some()),
        "threshold is sticky from the configured default"
    );
    let first_peak = audio.iter().find(|f| f.peak_db == Some(-12.4)).unwrap();
    assert_eq!(first_peak.threshold_db, Some(-30.0));
    let after = audio.iter().find(|f| f.peak_db == Some(-10.2)).unwrap();
    assert_eq!(after.threshold_db, Some(-28.5));
    assert_eq!(audio.last().unwrap().threshold_db, Some(-32.0));

    let combined = audio
        .iter()
        .find(|f| f.noise_floor_db == Some(-61.5))
        .unwrap();
    assert_eq!(combined.peak_db, Some(-11.8));
    assert_eq!(combined.rms_db, Some(-29.4));

    let transients: Vec<_> = audio.iter().filter_map(|f| f.transient.clone()).collect();
    assert_eq!(transients.len(), 4);
    assert_eq!(transients[0].label, "CLICK");
    assert_eq!(transients[0].magnitude_db, Some(-8.2));
    assert_eq!(transients[1].label, "SNAP");
    assert_eq!(transients[2].magnitude_db, None);

    let counters: Vec<(String, i64)> = audio
        .iter()
        .filter_map(|f| f.counter.clone().map(|c| (c.name, c.value)))
        .collect();
    assert_eq!(
        counters,
        vec![
            ("clicks".to_string(), 42),
            ("clickCount".to_string(), 43),
            ("onsets".to_string(), 17),
            ("clicks".to_string(), 44),
            ("clicks".to_string(), 45),
        ]
    );

    // `[disconnected]` marker -> exactly one warning; the following exit is deduplicated.
    assert_eq!(notes.len(), 1, "{notes:#?}");
    assert_eq!(notes[0].level, NotificationLevel::Warning);
    assert!(notes[0].title.contains("disconnected"));

    // The retention buffer holds what was published.
    let buffer = streamer.buffer();
    assert_eq!(buffer.len(), syslog.len());
    let errors = buffer.search(
        &LogFilter {
            min_level: Some(LogLevel::Error),
            ..LogFilter::default()
        }
        .compile()
        .unwrap(),
    );
    assert_eq!(errors.len(), 2);
    let text = buffer.export_text();
    assert!(text.contains("Runner(Flutter)[412] <Notice>: Peak (dB): -12.4"));
    let json: Vec<SyslogEntry> = serde_json::from_str(&buffer.export_json().unwrap()).unwrap();
    assert_eq!(json, syslog);
}

#[tokio::test]
async fn explicit_filter_overrides_config_process_and_applies_pattern_and_level() {
    let mock = Arc::new(MockCommandRunner::new());
    mock.on_stream("idevicesyslog", &[], sample_lines());
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let streamer = SyslogStreamer::new(mock.clone(), TelemetryConfig::default(), bus)
        .with_reconnect_policy(slow_reconnect());
    let filter = LogFilter {
        process: Some("springboard".into()),
        pattern: Some("snapshot|peak".into()),
        min_level: Some(LogLevel::Notice),
    };
    let handle = streamer
        .start(Some("00008110-001A2B3C4D5E801E".into()), filter)
        .unwrap();
    let mut events = wait_for(&mut rx, |e| matches!(e, AppEvent::Notification(_))).await;
    handle.stop();
    handle.join().await;
    events.extend(drain(&mut rx));

    assert!(mock.was_called(
        "idevicesyslog",
        &["--no-colors", "-u", "00008110-001A2B3C4D5E801E"]
    ));
    let (syslog, audio, _) = split(&events);
    assert_eq!(syslog.len(), 2, "{syslog:#?}");
    assert!(syslog.iter().all(|e| e.process == "SpringBoard"));
    // Audio follows the process scope: the SpringBoard decoy metric is reported.
    assert_eq!(audio.len(), 1);
    assert_eq!(audio[0].peak_db, Some(-99.0));
    assert_eq!(audio[0].source, "SpringBoard");
}

#[tokio::test]
async fn no_process_filter_in_config_streams_everything() {
    let mock = Arc::new(MockCommandRunner::new());
    mock.on_stream("idevicesyslog", &[], sample_lines());
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let config = TelemetryConfig {
        process_filter: None,
        ..TelemetryConfig::default()
    };
    let streamer = SyslogStreamer::new(mock, config, bus).with_reconnect_policy(slow_reconnect());
    let handle = streamer.start(None, LogFilter::default()).unwrap();
    let mut events = wait_for(&mut rx, |e| matches!(e, AppEvent::Notification(_))).await;
    handle.stop();
    handle.join().await;
    events.extend(drain(&mut rx));
    let (syslog, audio, _) = split(&events);
    assert_eq!(syslog.len(), 47);
    assert_eq!(audio.len(), 25);
}

#[tokio::test]
async fn missing_binary_notifies_once_and_keeps_retrying_with_backoff() {
    let mock = Arc::new(MockCommandRunner::new());
    mock.not_found("idevicesyslog");
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let streamer =
        SyslogStreamer::new(mock.clone(), TelemetryConfig::default(), bus).with_reconnect_policy(
            ReconnectPolicy::new(Duration::from_millis(1), Duration::from_millis(4)),
        );
    let handle = streamer.start(None, LogFilter::default()).unwrap();

    let first = wait_for(&mut rx, |e| matches!(e, AppEvent::Notification(_))).await;
    let Some(AppEvent::Notification(n)) = first.last() else {
        panic!("expected a notification");
    };
    assert_eq!(n.level, NotificationLevel::Error);
    assert!(n.message.contains("idevicesyslog"), "{n:?}");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while mock.calls().len() < 4 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "no retries happened"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    handle.stop();
    tokio::time::timeout(Duration::from_secs(2), handle.join())
        .await
        .unwrap();
    assert!(
        drain(&mut rx).is_empty(),
        "repeated failures are not re-notified"
    );
}

#[tokio::test]
async fn reconnects_after_exit_and_reports_recovery() {
    let mock = Arc::new(MockCommandRunner::new());
    mock.on_stream(
        "idevicesyslog",
        &[],
        vec!["Nov 28 22:51:01 Zvis-iPhone Runner(Flutter)[412] <Notice>: Peak (dB): -12.4"],
    );
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let streamer =
        SyslogStreamer::new(mock.clone(), TelemetryConfig::default(), bus).with_reconnect_policy(
            ReconnectPolicy::new(Duration::from_millis(1), Duration::from_millis(10)),
        );
    let handle = streamer.start(None, LogFilter::default()).unwrap();
    // The recovery notice is published when the first line of the new session
    // arrives; that entry itself is published once it is complete.
    let (mut recovered, mut entries) = (false, 0);
    let events = wait_for(&mut rx, |e| {
        match e {
            AppEvent::Notification(n) if n.level == NotificationLevel::Success => recovered = true,
            AppEvent::Syslog(_) => entries += 1,
            _ => {}
        }
        recovered && entries >= 2
    })
    .await;
    handle.stop();
    handle.join().await;

    let (syslog, audio, notes) = split(&events);
    assert!(mock.calls().len() >= 2);
    assert!(syslog.len() >= 2);
    // seq keeps increasing across sessions.
    assert!(syslog.windows(2).all(|w| w[1].seq > w[0].seq));
    assert!(!audio.is_empty());
    assert_eq!(notes[0].level, NotificationLevel::Warning);
    assert!(notes[0].title.contains("disconnected"));
    assert!(notes.last().unwrap().title.contains("reconnected"));
}

#[tokio::test]
async fn invalid_filter_is_rejected_before_spawning() {
    let mock = Arc::new(MockCommandRunner::new());
    let streamer = SyslogStreamer::new(
        mock.clone(),
        TelemetryConfig::default(),
        EventBus::default(),
    );
    let err = streamer
        .start(
            None,
            LogFilter {
                pattern: Some("([".into()),
                ..LogFilter::default()
            },
        )
        .unwrap_err();
    assert!(matches!(err, TelemetryError::InvalidRegex(_)));
    tokio::task::yield_now().await;
    assert!(mock.calls().is_empty());
}

#[tokio::test]
async fn custom_program_is_used() {
    let mock = Arc::new(MockCommandRunner::new());
    mock.on_stream("wsl-idevicesyslog", &["--no-colors"], vec!["[connected:x]"]);
    let streamer = SyslogStreamer::new(
        mock.clone(),
        TelemetryConfig::default(),
        EventBus::default(),
    )
    .with_program("wsl-idevicesyslog")
    .with_reconnect_policy(slow_reconnect());
    let handle = streamer.start(None, LogFilter::default()).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while mock.calls().is_empty() {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    handle.stop();
    handle.join().await;
    assert!(mock.was_called("wsl-idevicesyslog", &["--no-colors"]));
}
