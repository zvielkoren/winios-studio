//! In-process broadcast event bus.

use tokio::sync::broadcast;

use crate::events::AppEvent;

/// Default number of buffered events per subscriber before lagging.
pub const DEFAULT_BUS_CAPACITY: usize = 8192;

/// Cloneable, multi-producer multi-consumer event bus built on
/// [`tokio::sync::broadcast`]. Publishing never blocks and never fails: events
/// published while nobody is subscribed are dropped.
#[derive(Debug, Clone)]
pub struct EventBus {
    tx: broadcast::Sender<AppEvent>,
}

impl EventBus {
    /// Create a bus with the given per-subscriber capacity.
    pub fn new(capacity: usize) -> Self {
        let (tx, _rx) = broadcast::channel(capacity.max(1));
        Self { tx }
    }

    /// Publish an event to all current subscribers.
    pub fn publish(&self, event: AppEvent) {
        // An error only means there are no receivers, which is fine.
        let _ = self.tx.send(event);
    }

    /// Publish any payload convertible into an [`AppEvent`]
    /// (e.g. `bus.emit(DoctorCheck::pass(..))`). Returns the number of
    /// subscribers that received it (0 if nobody is listening).
    pub fn emit(&self, event: impl Into<AppEvent>) -> usize {
        self.tx.send(event.into()).unwrap_or(0)
    }

    /// Subscribe to all events published from now on.
    ///
    /// A slow subscriber that falls more than the bus capacity behind receives
    /// `RecvError::Lagged(n)` and then continues with the newest events.
    pub fn subscribe(&self) -> broadcast::Receiver<AppEvent> {
        self.tx.subscribe()
    }

    /// Number of active subscribers.
    pub fn receiver_count(&self) -> usize {
        self.tx.receiver_count()
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new(DEFAULT_BUS_CAPACITY)
    }
}
