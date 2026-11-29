//! `EventBus` → webview forwarding.
//!
//! * Low-rate events are emitted individually as the Tauri event **`app-event`**.
//! * High-rate `syslog` / `audioTelemetry` events are batched and flushed every
//!   [`FLUSH_INTERVAL`] (~one display frame) as **`app-event-batch`**
//!   (`Vec<AppEvent>`), or immediately when the batch reaches [`MAX_BATCH`].
//! * Ordering is preserved: a pending batch is flushed before any immediate event.
//! * When the broadcast receiver lags, the skipped count is emitted as
//!   **`app-event-lagged`** (`{ "skipped": n }`) and forwarding continues.

use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Runtime};
use tokio::sync::broadcast::{self, error::RecvError};
use tokio_util::sync::CancellationToken;
use winios_core::AppEvent;

use crate::state::LogBuffer;

/// Tauri event name for single events.
pub const EVENT_APP: &str = "app-event";
/// Tauri event name for batched high-rate events.
pub const EVENT_APP_BATCH: &str = "app-event-batch";
/// Tauri event name reporting dropped events.
pub const EVENT_APP_LAGGED: &str = "app-event-lagged";
/// Batch flush period (≈ 60 Hz).
pub const FLUSH_INTERVAL: Duration = Duration::from_millis(16);
/// Flush early once this many events are pending.
pub const MAX_BATCH: usize = 2048;

/// Payload of [`EVENT_APP_LAGGED`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LaggedPayload {
    /// Number of events skipped by the broadcast receiver.
    pub skipped: u64,
}

/// Whether an event is high-rate and should be batched.
pub fn is_batched(event: &AppEvent) -> bool {
    matches!(event, AppEvent::Syslog(_) | AppEvent::AudioTelemetry(_))
}

/// Destination of forwarded events (the Tauri app in production, a recorder in tests).
pub trait EventSink: Send + Sync + 'static {
    /// Emit one event.
    fn emit_event(&self, event: &AppEvent);
    /// Emit a batch of high-rate events.
    fn emit_batch(&self, events: &[AppEvent]);
    /// Report that `skipped` events were dropped.
    fn emit_lagged(&self, skipped: u64);
}

impl<R: Runtime> EventSink for AppHandle<R> {
    fn emit_event(&self, event: &AppEvent) {
        if let Err(err) = self.emit(EVENT_APP, event) {
            tracing::warn!(%err, "failed to emit app-event");
        }
    }

    fn emit_batch(&self, events: &[AppEvent]) {
        if let Err(err) = self.emit(EVENT_APP_BATCH, events) {
            tracing::warn!(%err, count = events.len(), "failed to emit app-event-batch");
        }
    }

    fn emit_lagged(&self, skipped: u64) {
        if let Err(err) = self.emit(EVENT_APP_LAGGED, LaggedPayload { skipped }) {
            tracing::warn!(%err, "failed to emit app-event-lagged");
        }
    }
}

/// Accumulates high-rate events between flushes.
#[derive(Debug)]
pub struct EventBatcher {
    pending: Vec<AppEvent>,
    max: usize,
}

/// What the forwarder should do after [`EventBatcher::push`].
#[derive(Debug, PartialEq)]
pub enum Routed {
    /// Event was queued; nothing to emit yet.
    Queued,
    /// Event was queued and the batch is full: flush now.
    Full,
    /// Event is low-rate: flush the pending batch, then emit it directly.
    Immediate(Box<AppEvent>),
}

impl EventBatcher {
    /// New batcher flushing at `max` events.
    pub fn new(max: usize) -> Self {
        Self {
            pending: Vec::new(),
            max: max.max(1),
        }
    }

    /// Route one event.
    pub fn push(&mut self, event: AppEvent) -> Routed {
        if !is_batched(&event) {
            return Routed::Immediate(Box::new(event));
        }
        self.pending.push(event);
        if self.pending.len() >= self.max {
            Routed::Full
        } else {
            Routed::Queued
        }
    }

    /// Take the pending batch (empty if nothing is queued).
    pub fn take(&mut self) -> Vec<AppEvent> {
        std::mem::take(&mut self.pending)
    }

    /// Number of queued events.
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    /// Whether nothing is queued.
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

fn flush<S: EventSink>(batcher: &mut EventBatcher, sink: &S) {
    if !batcher.is_empty() {
        let batch = batcher.take();
        sink.emit_batch(&batch);
    }
}

/// Forward events from `rx` to `sink` until `cancel` fires or the bus closes.
/// Syslog entries are also recorded in `log` for `export_logs`.
pub async fn forward_events<S: EventSink>(
    mut rx: broadcast::Receiver<AppEvent>,
    sink: S,
    log: &LogBuffer,
    cancel: CancellationToken,
    flush_every: Duration,
) {
    let mut batcher = EventBatcher::new(MAX_BATCH);
    let mut tick = tokio::time::interval(flush_every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            received = rx.recv() => match received {
                Ok(event) => {
                    if let AppEvent::Syslog(entry) = &event {
                        log.push(entry.clone());
                    }
                    match batcher.push(event) {
                        Routed::Queued => {}
                        Routed::Full => flush(&mut batcher, &sink),
                        Routed::Immediate(event) => {
                            flush(&mut batcher, &sink);
                            sink.emit_event(&event);
                        }
                    }
                }
                Err(RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "event forwarder lagged; events dropped");
                    flush(&mut batcher, &sink);
                    sink.emit_lagged(skipped);
                }
                Err(RecvError::Closed) => break,
            },
            _ = tick.tick() => flush(&mut batcher, &sink),
        }
    }
    flush(&mut batcher, &sink);
    tracing::debug!("event forwarder stopped");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use winios_core::{
        EventBus, LogLevel, Notification, NotificationLevel, SyslogEntry, VmPhase, VmState,
    };

    #[derive(Debug, Clone, PartialEq)]
    enum Emitted {
        One(String),
        Batch(Vec<String>),
        Lagged(u64),
    }

    #[derive(Clone, Default)]
    struct Recorder(Arc<Mutex<Vec<Emitted>>>);

    fn tag(e: &AppEvent) -> String {
        serde_json::to_value(e).unwrap()["type"]
            .as_str()
            .unwrap()
            .to_string()
    }

    impl EventSink for Recorder {
        fn emit_event(&self, event: &AppEvent) {
            self.0.lock().unwrap().push(Emitted::One(tag(event)));
        }
        fn emit_batch(&self, events: &[AppEvent]) {
            self.0
                .lock()
                .unwrap()
                .push(Emitted::Batch(events.iter().map(tag).collect()));
        }
        fn emit_lagged(&self, skipped: u64) {
            self.0.lock().unwrap().push(Emitted::Lagged(skipped));
        }
    }

    fn syslog(seq: u64) -> AppEvent {
        AppEvent::Syslog(SyslogEntry {
            seq,
            timestamp: chrono::Utc::now(),
            device_name: "iPhone".into(),
            process: "Runner".into(),
            subsystem: None,
            pid: None,
            level: LogLevel::Notice,
            message: "Peak (dB): -12.4".into(),
        })
    }

    fn vm() -> AppEvent {
        AppEvent::VmState(VmState {
            phase: VmPhase::Running,
            message: None,
        })
    }

    #[test]
    fn batcher_routes_by_rate() {
        let mut b = EventBatcher::new(2);
        assert_eq!(b.push(syslog(1)), Routed::Queued);
        assert!(matches!(b.push(vm()), Routed::Immediate(e) if matches!(*e, AppEvent::VmState(_))));
        assert_eq!(b.push(syslog(2)), Routed::Full);
        assert_eq!(b.take().len(), 2);
        assert!(b.is_empty());
    }

    #[test]
    fn serialized_event_matches_ipc_schema() {
        let json = serde_json::to_value(syslog(7)).unwrap();
        assert_eq!(json["type"], "syslog");
        assert_eq!(json["payload"]["seq"], 7);
        assert_eq!(json["payload"]["deviceName"], "iPhone");
        let lag = serde_json::to_value(LaggedPayload { skipped: 3 }).unwrap();
        assert_eq!(lag, serde_json::json!({ "skipped": 3 }));
    }

    #[tokio::test]
    async fn forwards_batches_and_preserves_order() {
        let bus = EventBus::new(64);
        let rec = Recorder::default();
        let log = Arc::new(LogBuffer::new(100));
        let cancel = CancellationToken::new();
        let rx = bus.subscribe();
        let task = {
            let (rec, log, cancel) = (rec.clone(), log.clone(), cancel.clone());
            tokio::spawn(async move {
                forward_events(rx, rec, &log, cancel, Duration::from_secs(3600)).await;
            })
        };
        bus.publish(syslog(1));
        bus.publish(syslog(2));
        bus.publish(vm());
        bus.publish(syslog(3));
        bus.publish(AppEvent::Notification(Notification {
            level: NotificationLevel::Info,
            title: "t".into(),
            message: "m".into(),
        }));
        // Let the forwarder drain the queue, then stop it (final flush).
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel.cancel();
        task.await.unwrap();
        let got = rec.0.lock().unwrap().clone();
        assert_eq!(
            got,
            vec![
                Emitted::Batch(vec!["syslog".into(), "syslog".into()]),
                Emitted::One("vmState".into()),
                Emitted::Batch(vec!["syslog".into()]),
                Emitted::One("notification".into()),
            ]
        );
        assert_eq!(log.len(), 3);
    }

    #[tokio::test]
    async fn flushes_on_interval() {
        let bus = EventBus::new(64);
        let rec = Recorder::default();
        let log = Arc::new(LogBuffer::new(100));
        let cancel = CancellationToken::new();
        let rx = bus.subscribe();
        let task = {
            let (rec, log, cancel) = (rec.clone(), log.clone(), cancel.clone());
            tokio::spawn(async move {
                forward_events(rx, rec, &log, cancel, Duration::from_millis(5)).await;
            })
        };
        bus.publish(syslog(1));
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(
            rec.0.lock().unwrap().first(),
            Some(&Emitted::Batch(vec!["syslog".into()]))
        );
        cancel.cancel();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn reports_lag_and_keeps_going() {
        let bus = EventBus::new(4);
        let rx = bus.subscribe();
        // Overflow the receiver before the forwarder starts.
        for i in 0..10 {
            bus.publish(syslog(i));
        }
        let rec = Recorder::default();
        let log = Arc::new(LogBuffer::new(100));
        let cancel = CancellationToken::new();
        let task = {
            let (rec, log, cancel) = (rec.clone(), log.clone(), cancel.clone());
            tokio::spawn(async move {
                forward_events(rx, rec, &log, cancel, Duration::from_secs(3600)).await;
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel.cancel();
        task.await.unwrap();
        let got = rec.0.lock().unwrap().clone();
        assert_eq!(got.first(), Some(&Emitted::Lagged(6)));
        assert_eq!(got.last(), Some(&Emitted::Batch(vec!["syslog".into(); 4])));
    }

    #[tokio::test]
    async fn stops_when_bus_closes() {
        let bus = EventBus::new(4);
        let rx = bus.subscribe();
        drop(bus);
        let log = LogBuffer::new(10);
        forward_events(
            rx,
            Recorder::default(),
            &log,
            CancellationToken::new(),
            FLUSH_INTERVAL,
        )
        .await;
    }
}
