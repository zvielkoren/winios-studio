#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Exact JSON shape of every `AppEvent` variant (the contract with `ui/src/types.ts`).

use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use winios_core::*;

fn ts() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-11-28T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

/// Serialize, compare to the expected JSON, and deserialize back.
fn check(event: AppEvent, expected: Value) {
    let v = serde_json::to_value(&event).unwrap();
    assert_eq!(v, expected, "serialized shape of {}", event.kind());
    assert_eq!(v["type"], event.kind());
    let back: AppEvent = serde_json::from_value(v).unwrap();
    assert_eq!(back, event);
    // And through a string, as the Tauri bridge does.
    let s = serde_json::to_string(&event).unwrap();
    assert_eq!(serde_json::from_str::<AppEvent>(&s).unwrap(), event);
}

#[test]
fn doctor_check() {
    check(
        DoctorCheck::fail("wsl2", "WSL 2", "not installed")
            .with_fix_hint("wsl --install")
            .with_auto_fixable(true)
            .into(),
        json!({"type": "doctorCheck", "payload": {
            "id": "wsl2", "name": "WSL 2", "status": "fail", "detail": "not installed",
            "fixHint": "wsl --install", "autoFixable": true
        }}),
    );
}

#[test]
fn install_progress() {
    check(
        InstallProgress::new("usbipd", "downloading")
            .with_percent(50.0)
            .into(),
        json!({"type": "installProgress", "payload": {
            "component": "usbipd", "message": "downloading", "percent": 50.0, "done": false
        }}),
    );
}

#[test]
fn vm_state() {
    check(
        VmState::new(VmPhase::NotInstalled)
            .with_message("pull image")
            .into(),
        json!({"type": "vmState", "payload": {"phase": "notInstalled", "message": "pull image"}}),
    );
}

#[test]
fn vm_telemetry() {
    check(
        AppEvent::VmTelemetry(VmTelemetry {
            timestamp: ts(),
            cpu_percent: 12.5,
            mem_used_bytes: 1024,
            mem_limit_bytes: 4096,
            net_rx_bytes: 1,
            net_tx_bytes: 2,
            pids: 99,
        }),
        json!({"type": "vmTelemetry", "payload": {
            "timestamp": "2026-11-28T10:00:00Z", "cpuPercent": 12.5, "memUsedBytes": 1024,
            "memLimitBytes": 4096, "netRxBytes": 1, "netTxBytes": 2, "pids": 99
        }}),
    );
}

#[test]
fn device_status() {
    let info = DeviceInfo {
        udid: "00008110-001".into(),
        name: "iPhone".into(),
        product_type: "iPhone15,2".into(),
        product_version: "17.5.1".into(),
        build_version: "21F90".into(),
        device_class: "iPhone".into(),
        serial_number: None,
    };
    check(
        DeviceStatus::new(DeviceConnectionState::AttachedToWsl)
            .with_info(info)
            .into(),
        json!({"type": "deviceStatus", "payload": {
            "udid": "00008110-001", "state": "attachedToWsl", "message": null,
            "info": {
                "udid": "00008110-001", "name": "iPhone", "productType": "iPhone15,2",
                "productVersion": "17.5.1", "buildVersion": "21F90", "deviceClass": "iPhone",
                "serialNumber": null
            }
        }}),
    );
}

#[test]
fn usb_link() {
    check(
        AppEvent::UsbLink(UsbLinkStatus {
            busid: "2-4".into(),
            vid_pid: "05ac:12a8".into(),
            description: "Apple Mobile Device USB Composite Device".into(),
            state: UsbLinkState::NotShared,
        }),
        json!({"type": "usbLink", "payload": {
            "busid": "2-4", "vidPid": "05ac:12a8",
            "description": "Apple Mobile Device USB Composite Device", "state": "notShared"
        }}),
    );
}

#[test]
fn build_progress() {
    check(
        BuildProgress::new("b1", BuildStage::ResolvingDependencies, "pod install")
            .at(ts())
            .into(),
        json!({"type": "buildProgress", "payload": {
            "buildId": "b1", "stage": "resolvingDependencies", "percent": null,
            "message": "pod install", "timestamp": "2026-11-28T10:00:00Z"
        }}),
    );
}

#[test]
fn build_log() {
    check(
        BuildLogLine::stderr("b1", "warning: x").into(),
        json!({"type": "buildLog", "payload": {"buildId": "b1", "line": "warning: x", "isStderr": true}}),
    );
}

#[test]
fn sign_progress() {
    check(
        SignProgress::new("resign", "zsign running").into(),
        json!({"type": "signProgress", "payload": {"stage": "resign", "message": "zsign running"}}),
    );
}

#[test]
fn deploy_progress() {
    check(
        DeployProgress::new("udid", "Installing")
            .with_percent(40.0)
            .into(),
        json!({"type": "deployProgress", "payload": {"udid": "udid", "message": "Installing", "percent": 40.0}}),
    );
}

#[test]
fn syslog_matches_claude_md_example() {
    let entry = SyslogEntry {
        seq: 1,
        timestamp: ts(),
        device_name: "iPhone".into(),
        process: "Runner".into(),
        subsystem: None,
        pid: Some(412),
        level: LogLevel::Notice,
        message: "Peak (dB): -12.4".into(),
    };
    // Verbatim example from CLAUDE.md.
    let documented: Value = serde_json::from_str(
        r#"{ "type": "syslog", "payload": { "seq": 1, "timestamp": "2026-11-28T10:00:00Z", "deviceName": "iPhone", "process": "Runner", "subsystem": null, "pid": 412, "level": "notice", "message": "Peak (dB): -12.4" } }"#,
    )
    .unwrap();
    check(entry.into(), documented);
}

#[test]
fn audio_telemetry() {
    let mut f = AudioTelemetryFrame::new(7, "Runner");
    f.timestamp = ts();
    f.peak_db = Some(-12.5);
    f.transient = Some(TransientEvent {
        label: "onset".into(),
        magnitude_db: Some(-3.0),
    });
    f.counter = Some(AudioCounter {
        name: "frames".into(),
        value: 42,
    });
    check(
        f.into(),
        json!({"type": "audioTelemetry", "payload": {
            "seq": 7, "timestamp": "2026-11-28T10:00:00Z", "peakDb": -12.5, "rmsDb": null,
            "noiseFloorDb": null, "thresholdDb": null,
            "transient": {"label": "onset", "magnitudeDb": -3.0},
            "counter": {"name": "frames", "value": 42},
            "source": "Runner"
        }}),
    );
}

#[test]
fn mirror_status() {
    check(
        AppEvent::MirrorStatus(MirrorStatus {
            state: MirrorState::Streaming,
            fps: 60.0,
            width: 1179,
            height: 2556,
            latency_ms: Some(35.5),
            message: None,
        }),
        json!({"type": "mirrorStatus", "payload": {
            "state": "streaming", "fps": 60.0, "width": 1179, "height": 2556,
            "latencyMs": 35.5, "message": null
        }}),
    );
}

#[test]
fn notification() {
    check(
        AppEvent::notify(NotificationLevel::Success, "Build", "done"),
        json!({"type": "notification", "payload": {"level": "success", "title": "Build", "message": "done"}}),
    );
}

#[test]
fn all_kinds_covered() {
    assert_eq!(AppEvent::KINDS.len(), 14);
    let unique: std::collections::HashSet<_> = AppEvent::KINDS.iter().collect();
    assert_eq!(unique.len(), 14);
}

#[test]
fn touch_gesture_and_buttons() {
    let g = TouchGesture::Swipe {
        from_x: 1.0,
        from_y: 2.0,
        to_x: 3.0,
        to_y: 4.0,
        duration_ms: 250,
    };
    assert_eq!(
        serde_json::to_value(g).unwrap(),
        json!({"kind": "swipe", "fromX": 1.0, "fromY": 2.0, "toX": 3.0, "toY": 4.0, "durationMs": 250})
    );
    let lp = TouchGesture::LongPress {
        x: 1.0,
        y: 2.0,
        duration_ms: 800,
    };
    assert_eq!(
        serde_json::to_value(lp).unwrap(),
        json!({"kind": "longPress", "x": 1.0, "y": 2.0, "durationMs": 800})
    );
    assert_eq!(
        serde_json::to_value(HardwareButton::VolumeUp).unwrap(),
        json!("volumeUp")
    );
}

#[test]
fn unknown_type_is_rejected() {
    assert!(serde_json::from_value::<AppEvent>(json!({"type": "bogus", "payload": {}})).is_err());
}
