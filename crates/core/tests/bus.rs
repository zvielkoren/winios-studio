#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! EventBus fan-out semantics.

use tokio::sync::broadcast::error::RecvError;
use winios_core::{AppEvent, DoctorCheck, EventBus, NotificationLevel, VmPhase, VmState};

#[tokio::test]
async fn fan_out_to_all_subscribers_in_order() {
    let bus = EventBus::default();
    let mut a = bus.subscribe();
    let mut b = bus.clone().subscribe();
    assert_eq!(bus.receiver_count(), 2);

    bus.publish(AppEvent::VmState(VmState::new(VmPhase::Starting)));
    assert_eq!(bus.emit(DoctorCheck::pass("docker", "Docker", "ok")), 2);

    for rx in [&mut a, &mut b] {
        assert_eq!(rx.recv().await.unwrap().kind(), "vmState");
        assert_eq!(rx.recv().await.unwrap().kind(), "doctorCheck");
    }
}

#[tokio::test]
async fn publishing_without_subscribers_is_fine() {
    let bus = EventBus::new(4);
    bus.publish(AppEvent::notify(NotificationLevel::Info, "t", "m"));
    assert_eq!(bus.emit(DoctorCheck::pass("a", "b", "c")), 0);
    // Late subscribers only see new events.
    let mut rx = bus.subscribe();
    bus.emit(DoctorCheck::fail("x", "y", "z"));
    assert_eq!(rx.recv().await.unwrap().kind(), "doctorCheck");
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn slow_subscriber_lags_but_recovers() {
    let bus = EventBus::new(2);
    let mut rx = bus.subscribe();
    for _ in 0..5 {
        bus.emit(DoctorCheck::pass("a", "b", "c"));
    }
    assert!(matches!(rx.recv().await, Err(RecvError::Lagged(3))));
    assert!(rx.recv().await.is_ok());
    assert!(rx.recv().await.is_ok());
}

#[tokio::test]
async fn zero_capacity_is_clamped() {
    let bus = EventBus::new(0);
    let mut rx = bus.subscribe();
    bus.emit(DoctorCheck::pass("a", "b", "c"));
    assert!(rx.recv().await.is_ok());
}
