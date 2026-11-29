#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! End-to-end flows of `UsbBridge` against `MockCommandRunner` (no hardware).

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use winios_core::process::mock::MockCommandRunner;
use winios_core::{
    AppEvent, CommandOutput, CoreError, DeviceConnectionState, EventBus, GeneralConfig,
    SharedRunner, UsbConfig, UsbLinkState,
};
use winios_usb_bridge::{PairStatus, ToolLocation, UsbBridge, UsbError};

const STATE_JSON: &str = include_str!("fixtures/usbipd_state.json");
const LIST_V4: &str = include_str!("fixtures/usbipd_list_v4.txt");
const INFO: &str = include_str!("fixtures/ideviceinfo_iphone.txt");
const NOT_PAIRED: &str = include_str!("fixtures/ideviceinfo_not_paired.txt");
const INSTALL: &str = include_str!("fixtures/ideviceinstaller_install.txt");
const INSTALL_ERR: &str = include_str!("fixtures/ideviceinstaller_install_error.txt");
const APPS: &str = include_str!("fixtures/ideviceinstaller_list.txt");

const UDID: &str = "00008110-001A2B3C0E12801E";
const WSL_PREFIX: [&str; 3] = ["-d", "Ubuntu", "--exec"];

fn wsl_args<'a>(rest: &[&'a str]) -> Vec<&'a str> {
    WSL_PREFIX
        .iter()
        .copied()
        .chain(rest.iter().copied())
        .collect()
}

fn setup(location: Option<ToolLocation>) -> (Arc<MockCommandRunner>, UsbBridge, EventBus) {
    let mock = MockCommandRunner::new().shared();
    let bus = EventBus::default();
    let runner: SharedRunner = mock.clone();
    let mut bridge = UsbBridge::new(
        runner,
        UsbConfig::default(),
        GeneralConfig::default(),
        bus.clone(),
    );
    if let Some(loc) = location {
        bridge = bridge.with_location(loc);
    }
    (mock, bridge, bus)
}

fn wsl() -> Option<ToolLocation> {
    Some(ToolLocation::wsl("Ubuntu"))
}

fn state_doc(busid: &str, attached: bool, shared: bool) -> String {
    serde_json::json!({
        "Devices": [{
            "BusId": busid,
            "ClientIPAddress": if attached { serde_json::Value::from("172.29.112.5") } else { serde_json::Value::Null },
            "Description": "Apple Mobile Device USB Composite Device",
            "InstanceId": "USB\\VID_05AC&PID_12A8\\00008110001A2B3C0E12801E",
            "IsForced": false,
            "PersistedGuid": if shared || attached { serde_json::Value::from("c3b2f1e0-5a1d-4f6b-9a77-1b2c3d4e5f60") } else { serde_json::Value::Null },
            "StubInstanceId": null
        }]
    })
    .to_string()
}

fn drain(rx: &mut broadcast::Receiver<AppEvent>) -> Vec<AppEvent> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        out.push(ev);
    }
    out
}

fn count_calls(mock: &MockCommandRunner, program: &str, first_arg: &str) -> usize {
    mock.calls()
        .iter()
        .filter(|c| c.program == program && c.args.first().map(String::as_str) == Some(first_arg))
        .count()
}

// ---------------------------------------------------------------------------
// usbipd
// ---------------------------------------------------------------------------

#[tokio::test]
async fn list_usb_devices_prefers_state_json() {
    let (mock, bridge, _) = setup(None);
    mock.on("usbipd", &["state"], CommandOutput::ok(STATE_JSON));
    let devs = bridge.list_usb_devices().await.unwrap();
    assert_eq!(devs.len(), 3);
    assert!(!mock.was_called("usbipd", &["list"]));
}

#[tokio::test]
async fn list_usb_devices_falls_back_to_list() {
    let (mock, bridge, _) = setup(None);
    mock.on(
        "usbipd",
        &["state"],
        CommandOutput::failed(1, "usbipd: error: Unknown command 'state'."),
    );
    mock.on("usbipd", &["list"], CommandOutput::ok(LIST_V4));
    let devs = bridge.list_usb_devices().await.unwrap();
    assert_eq!(devs.len(), 5);
    assert!(devs.iter().any(|d| d.busid == "2-4" && d.is_apple()));
}

#[tokio::test]
async fn missing_usbipd_is_binary_not_found() {
    let (_mock, bridge, _) = setup(None);
    assert!(matches!(
        bridge.list_usb_devices().await,
        Err(UsbError::Core(CoreError::BinaryNotFound(_)))
    ));
}

#[tokio::test]
async fn attach_iphones_binds_and_attaches_only_apple_devices() {
    let (mock, bridge, bus) = setup(None);
    let mut rx = bus.subscribe();
    let list = "Connected:\nBUSID  VID:PID    DEVICE                                    STATE\n\
                1-3    046d:c52b  Logitech USB Input Device                 Not shared\n\
                2-4    05ac:12a8  Apple Mobile Device USB Composite Device  Not shared\n\
                2-6    05ac:12a8  Apple Mobile Device USB Composite Device  Shared\n\
                4-2    05ac:12a8  Apple Mobile Device USB Composite Device  Attached\n";
    mock.on("usbipd", &["state"], CommandOutput::failed(1, "unknown"));
    mock.on("usbipd", &["list"], CommandOutput::ok(list));
    mock.on("usbipd", &["bind"], CommandOutput::ok(""));
    mock.on(
        "usbipd",
        &["attach"],
        CommandOutput::ok("usbipd: info: Using WSL distribution 'Ubuntu' to attach."),
    );

    let attached = bridge.attach_iphones().await.unwrap();
    let busids: Vec<_> = attached.iter().map(|d| d.busid.as_str()).collect();
    assert_eq!(busids, ["2-4", "2-6", "4-2"]);
    assert!(attached.iter().all(|d| d.state == UsbLinkState::Attached));

    assert!(mock.was_called("usbipd", &["bind", "--busid", "2-4"]));
    assert!(
        !mock.was_called("usbipd", &["bind", "--busid", "2-6"]),
        "already shared"
    );
    assert!(
        !mock.was_called("usbipd", &["bind", "--busid", "1-3"]),
        "not Apple"
    );
    assert!(mock.was_called("usbipd", &["attach", "--wsl", "--busid", "2-4"]));
    assert!(mock.was_called("usbipd", &["attach", "--wsl", "--busid", "2-6"]));
    assert!(
        !mock.was_called("usbipd", &["attach", "--wsl", "--busid", "4-2"]),
        "already attached"
    );

    let events = drain(&mut rx);
    let links: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AppEvent::UsbLink(l) => Some((l.busid.as_str(), l.state)),
            _ => None,
        })
        .collect();
    assert_eq!(
        links,
        [
            ("2-4", UsbLinkState::Shared),
            ("2-4", UsbLinkState::Attached),
            ("2-6", UsbLinkState::Attached)
        ]
    );
    assert!(events.iter().any(|e| matches!(e, AppEvent::DeviceStatus(s) if s.state == DeviceConnectionState::AttachedToWsl)));
}

#[tokio::test]
async fn attach_bind_access_denied_has_admin_hint() {
    let (mock, bridge, _) = setup(None);
    mock.on(
        "usbipd",
        &["state"],
        CommandOutput::ok(state_doc("2-4", false, false)),
    );
    mock.on(
        "usbipd",
        &["bind"],
        CommandOutput::failed(
            1,
            "usbipd: error: Access denied; this operation requires administrator privileges.",
        ),
    );
    match bridge.attach_iphones().await {
        Err(UsbError::Usbipd(msg)) => {
            assert_eq!(msg, "run once as administrator: usbipd bind --busid 2-4")
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(!mock.was_called("usbipd", &["attach"]));
}

#[tokio::test]
async fn attach_failure_reports_usbipd_message() {
    let (mock, bridge, _) = setup(None);
    mock.on(
        "usbipd",
        &["state"],
        CommandOutput::ok(state_doc("2-4", false, true)),
    );
    mock.on(
        "usbipd",
        &["attach"],
        CommandOutput::failed(1, "usbipd: error: There is no WSL 2 distribution running."),
    );
    match bridge.attach_iphones().await {
        Err(UsbError::Usbipd(msg)) => assert!(msg.contains("no WSL 2 distribution"), "{msg}"),
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn attach_without_apple_devices_is_empty() {
    let (mock, bridge, _) = setup(None);
    mock.on("usbipd", &["state"], CommandOutput::ok(r#"{"Devices":[]}"#));
    assert!(bridge.attach_iphones().await.unwrap().is_empty());
}

#[tokio::test]
async fn detach_publishes_refreshed_state() {
    let (mock, bridge, bus) = setup(None);
    let mut rx = bus.subscribe();
    mock.on(
        "usbipd",
        &["detach", "--busid", "2-4"],
        CommandOutput::ok(""),
    );
    mock.on(
        "usbipd",
        &["state"],
        CommandOutput::ok(state_doc("2-4", false, true)),
    );
    bridge.detach("2-4").await.unwrap();
    let events = drain(&mut rx);
    assert!(events.iter().any(
        |e| matches!(e, AppEvent::UsbLink(l) if l.busid == "2-4" && l.state == UsbLinkState::Shared)
    ));

    mock.on(
        "usbipd",
        &["detach", "--busid", "9-9"],
        CommandOutput::failed(1, "usbipd: error: There is no device with busid '9-9'."),
    );
    assert!(matches!(
        bridge.detach("9-9").await,
        Err(UsbError::Usbipd(_))
    ));
}

// ---------------------------------------------------------------------------
// Tool location
// ---------------------------------------------------------------------------

#[tokio::test]
async fn detects_native_tools_first() {
    let (mock, bridge, _) = setup(None);
    mock.on("idevice_id", &["-l"], CommandOutput::ok(""));
    assert_eq!(bridge.tool_location().await.unwrap(), ToolLocation::Native);
    assert!(!mock.was_called("wsl", &[]));
}

#[tokio::test]
async fn falls_back_to_wsl_and_caches() {
    let (mock, bridge, _) = setup(None);
    mock.on(
        "wsl",
        &["-d", "Ubuntu", "--exec", "sh", "-c"],
        CommandOutput::ok("/usr/bin/idevice_id\n"),
    );
    mock.on(
        "wsl",
        &wsl_args(&["idevice_id", "-l"]),
        CommandOutput::ok(format!("{UDID}\n")),
    );
    assert_eq!(
        bridge.tool_location().await.unwrap(),
        ToolLocation::wsl("Ubuntu")
    );
    assert_eq!(bridge.list_udids().await.unwrap(), vec![UDID.to_string()]);
    let probes = mock
        .calls()
        .iter()
        .filter(|c| c.args.contains(&"sh".to_string()))
        .count();
    assert_eq!(probes, 1, "detection is cached");
}

#[tokio::test]
async fn no_tools_anywhere() {
    let (mock, bridge, _) = setup(None);
    mock.on("wsl", &[], CommandOutput::failed(1, ""));
    assert!(matches!(
        bridge.tool_location().await,
        Err(UsbError::ToolsNotFound { distro }) if distro == "Ubuntu"
    ));
}

#[tokio::test]
async fn native_bin_dir_is_used() {
    let mock = MockCommandRunner::new().shared();
    let general = GeneralConfig {
        bin_dir: Some(std::path::PathBuf::from(r"C:\winios\bin")),
        ..GeneralConfig::default()
    };
    let runner: SharedRunner = mock.clone();
    let bridge = UsbBridge::new(runner, UsbConfig::default(), general, EventBus::default());
    mock.on(
        "idevice_id",
        &["-l"],
        CommandOutput::ok(format!("{UDID}\n")),
    );
    assert_eq!(bridge.list_udids().await.unwrap(), vec![UDID.to_string()]);
    let calls = mock.calls();
    assert!(
        calls
            .iter()
            .all(|c| c.program.starts_with(r"C:\winios\bin")),
        "{calls:?}"
    );
}

// ---------------------------------------------------------------------------
// Device info / pairing
// ---------------------------------------------------------------------------

#[tokio::test]
async fn list_ios_devices_in_wsl() {
    let (mock, bridge, _) = setup(wsl());
    mock.on(
        "wsl",
        &wsl_args(&["idevice_id", "-l"]),
        CommandOutput::ok(format!("{UDID}\n")),
    );
    mock.on(
        "wsl",
        &wsl_args(&["ideviceinfo", "-u", UDID]),
        CommandOutput::ok(INFO),
    );
    let devices = bridge.list_ios_devices().await.unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].name, "Zvi's iPhone");
    assert_eq!(devices[0].product_version, "17.5.1");
}

#[tokio::test]
async fn empty_device_list_error_means_no_devices() {
    let (mock, bridge, _) = setup(Some(ToolLocation::Native));
    mock.on(
        "idevice_id",
        &["-l"],
        CommandOutput::failed(255, "ERROR: Unable to retrieve device list!"),
    );
    assert!(bridge.list_ios_devices().await.unwrap().is_empty());
    assert!(matches!(
        bridge
            .install_ipa(None, std::path::Path::new("Cargo.toml"))
            .await,
        Err(UsbError::NoDevice)
    ));
}

#[tokio::test]
async fn device_info_not_paired() {
    let (mock, bridge, _) = setup(Some(ToolLocation::Native));
    mock.on(
        "ideviceinfo",
        &["-u", UDID],
        CommandOutput::failed(255, NOT_PAIRED),
    );
    assert!(matches!(bridge.device_info(UDID).await, Err(UsbError::NotPaired(u)) if u == UDID));

    mock.on(
        "ideviceinfo",
        &["-u", "gone"],
        CommandOutput::failed(255, "ERROR: Device gone not found!"),
    );
    assert!(matches!(
        bridge.device_info("gone").await,
        Err(UsbError::NoDevice)
    ));
}

#[tokio::test]
async fn unpaired_devices_listed_with_partial_info() {
    let (mock, bridge, _) = setup(Some(ToolLocation::Native));
    mock.on(
        "idevice_id",
        &["-l"],
        CommandOutput::ok(format!("{UDID}\n")),
    );
    mock.on(
        "ideviceinfo",
        &["-u", UDID, "-s"],
        CommandOutput::ok("DeviceName: Locked Phone\nProductType: iPhone15,2\n"),
    );
    mock.on(
        "ideviceinfo",
        &["-u", UDID],
        CommandOutput::failed(255, NOT_PAIRED),
    );
    let devices = bridge.list_ios_devices().await.unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].name, "Locked Phone");
    assert_eq!(devices[0].udid, UDID);
}

#[tokio::test]
async fn pair_status_variants() {
    let (mock, bridge, _) = setup(Some(ToolLocation::Native));
    mock.on_once(
        "idevicepair",
        &["-u", UDID, "validate"],
        CommandOutput::ok(format!("SUCCESS: Validated pairing with device {UDID}")),
    );
    mock.on_once(
        "idevicepair",
        &["-u", UDID, "validate"],
        CommandOutput::failed(255, format!("ERROR: Please accept the trust dialog on the screen of device {UDID}, then attempt to pair again.")),
    );
    mock.on_once(
        "idevicepair",
        &["-u", UDID, "validate"],
        CommandOutput::failed(255, "No device found."),
    );
    assert_eq!(bridge.pair_status(UDID).await.unwrap(), PairStatus::Paired);
    assert_eq!(
        bridge.pair_status(UDID).await.unwrap(),
        PairStatus::TrustPending
    );
    assert!(matches!(
        bridge.pair_status(UDID).await,
        Err(UsbError::NoDevice)
    ));
}

// ---------------------------------------------------------------------------
// App lifecycle
// ---------------------------------------------------------------------------

#[tokio::test]
async fn install_ipa_in_wsl_streams_progress() {
    let dir = tempfile::tempdir().unwrap();
    let ipa = dir.path().join("Runner.ipa");
    tokio::fs::write(&ipa, b"PK\x03\x04").await.unwrap();

    let (mock, bridge, bus) = setup(wsl());
    let mut rx = bus.subscribe();
    mock.on(
        "wsl",
        &wsl_args(&["idevice_id", "-l"]),
        CommandOutput::ok(format!("{UDID}\n")),
    );
    mock.on_stream(
        "wsl",
        &wsl_args(&["ideviceinstaller"]),
        INSTALL.lines().collect(),
    );

    bridge.install_ipa(None, &ipa).await.unwrap();

    let call = mock
        .calls()
        .into_iter()
        .find(|c| c.args.contains(&"ideviceinstaller".to_string()))
        .unwrap();
    assert_eq!(&call.args[3..7], ["ideviceinstaller", "-u", UDID, "-i"]);
    let path = &call.args[7];
    assert!(
        path.starts_with("/mnt/") && path.ends_with("/Runner.ipa"),
        "{path}"
    );
    assert!(!path.contains('\\'), "{path}");

    let progress: Vec<_> = drain(&mut rx)
        .into_iter()
        .filter_map(|e| match e {
            AppEvent::DeployProgress(p) => Some(p),
            _ => None,
        })
        .collect();
    assert!(progress.iter().all(|p| p.udid == UDID));
    assert_eq!(progress.first().unwrap().percent, Some(0.0));
    assert!(progress
        .iter()
        .any(|p| p.message == "Creating staging directory" && p.percent == Some(5.0)));
    assert!(progress
        .iter()
        .any(|p| p.message == "Generating application map" && p.percent == Some(90.0)));
    let last = progress.last().unwrap();
    assert_eq!(last.percent, Some(100.0));
    assert!(last.message.contains("Runner.ipa"));
}

#[tokio::test]
async fn install_ipa_failure() {
    let dir = tempfile::tempdir().unwrap();
    let ipa = dir.path().join("Runner.ipa");
    tokio::fs::write(&ipa, b"x").await.unwrap();

    let (mock, bridge, _) = setup(Some(ToolLocation::Native));
    mock.on_stream(
        "ideviceinstaller",
        &["-u", UDID, "-i"],
        INSTALL_ERR.lines().collect(),
    );
    match bridge.install_ipa(Some(UDID), &ipa).await {
        Err(UsbError::InstallFailed(msg)) => {
            assert!(msg.contains("ApplicationVerificationFailed"), "{msg}")
        }
        other => panic!("unexpected {other:?}"),
    }
    // Native mode keeps the Windows path.
    let call = mock
        .calls()
        .into_iter()
        .find(|c| c.program == "ideviceinstaller")
        .unwrap();
    assert!(call.args[3].ends_with("Runner.ipa") && !call.args[3].starts_with("/mnt"));
}

#[tokio::test]
async fn install_ipa_not_paired_and_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let ipa = dir.path().join("Runner.ipa");
    tokio::fs::write(&ipa, b"x").await.unwrap();
    let (mock, bridge, _) = setup(Some(ToolLocation::Native));
    mock.on_stream(
        "ideviceinstaller",
        &[],
        vec!["Could not connect to lockdownd. Exiting."],
    );
    assert!(matches!(
        bridge.install_ipa(Some(UDID), &ipa).await,
        Err(UsbError::NotPaired(_))
    ));

    let missing = dir.path().join("nope.ipa");
    assert!(matches!(
        bridge.install_ipa(Some(UDID), &missing).await,
        Err(UsbError::InstallFailed(_))
    ));
}

#[tokio::test]
async fn list_and_uninstall_apps() {
    let (mock, bridge, _) = setup(Some(ToolLocation::Native));
    mock.on(
        "ideviceinstaller",
        &["-u", UDID, "-l"],
        CommandOutput::ok(APPS),
    );
    mock.on_once("ideviceinstaller", &["-u", UDID, "-U"], CommandOutput::ok("Uninstalling 'com.example.runner'\nUninstall: RemovingApplication (50%)\nUninstall: Complete\n"));
    mock.on(
        "ideviceinstaller",
        &["-u", UDID, "-U"],
        CommandOutput::failed(
            1,
            "ERROR: Uninstall failed. Got error \"ApplicationNotFound\"",
        ),
    );

    let apps = bridge.list_apps(Some(UDID)).await.unwrap();
    assert_eq!(apps.len(), 4);
    assert_eq!(apps[0].bundle_id, "com.example.runner");

    bridge
        .uninstall_app(Some(UDID), "com.example.runner")
        .await
        .unwrap();
    assert!(mock.was_called(
        "ideviceinstaller",
        &["-u", UDID, "-U", "com.example.runner"]
    ));
    assert!(matches!(
        bridge.uninstall_app(Some(UDID), "com.example.runner").await,
        Err(UsbError::UninstallFailed(m)) if m.contains("ApplicationNotFound")
    ));
}

#[tokio::test]
async fn list_apps_not_paired() {
    let (mock, bridge, _) = setup(Some(ToolLocation::Native));
    mock.on(
        "ideviceinstaller",
        &[],
        CommandOutput::failed(1, "Could not connect to lockdownd. Exiting."),
    );
    assert!(matches!(
        bridge.list_apps(Some(UDID)).await,
        Err(UsbError::NotPaired(_))
    ));
}

#[tokio::test]
async fn launch_app_success_and_ios17_failure() {
    let (mock, bridge, _) = setup(Some(ToolLocation::Native));
    mock.on_stream(
        "idevicedebug",
        &["-u", UDID, "run", "com.ok"],
        vec!["hello from app"],
    );
    mock.on_stream(
        "idevicedebug",
        &["-u", UDID, "run", "com.ddi"],
        vec!["Could not start com.apple.debugserver!"],
    );
    bridge.launch_app(Some(UDID), "com.ok").await.unwrap();
    match bridge.launch_app(Some(UDID), "com.ddi").await {
        Err(UsbError::LaunchFailed(msg)) => assert!(msg.contains("iOS 17+"), "{msg}"),
        other => panic!("unexpected {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Watcher
// ---------------------------------------------------------------------------

async fn recv_until<F>(rx: &mut broadcast::Receiver<AppEvent>, mut pred: F) -> Vec<AppEvent>
where
    F: FnMut(&AppEvent) -> bool,
{
    let mut seen = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let ev = rx.recv().await.unwrap();
            let done = pred(&ev);
            seen.push(ev);
            if done {
                break;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out; events so far: {seen:#?}"));
    seen
}

#[tokio::test]
async fn watcher_auto_attaches_and_reports_ready_device_once() {
    let (mock, bridge, bus) = setup(wsl());
    let mut rx = bus.subscribe();
    mock.on_once(
        "usbipd",
        &["state"],
        CommandOutput::ok(state_doc("2-4", false, false)),
    );
    mock.on(
        "usbipd",
        &["state"],
        CommandOutput::ok(state_doc("2-4", true, true)),
    );
    mock.on("usbipd", &["bind"], CommandOutput::ok(""));
    mock.on("usbipd", &["attach"], CommandOutput::ok(""));
    mock.on(
        "wsl",
        &wsl_args(&["idevice_id", "-l"]),
        CommandOutput::ok(format!("{UDID}\n")),
    );
    mock.on(
        "wsl",
        &wsl_args(&["ideviceinfo", "-u", UDID]),
        CommandOutput::ok(INFO),
    );

    let cancel = CancellationToken::new();
    let handle = bridge.spawn_watcher(Duration::from_millis(20), cancel.clone());

    let events = recv_until(
        &mut rx,
        |e| matches!(e, AppEvent::DeviceStatus(s) if s.state == DeviceConnectionState::Ready),
    )
    .await;
    let kinds: Vec<String> = events
        .iter()
        .map(|e| match e {
            AppEvent::UsbLink(l) => format!("usb:{:?}", l.state),
            AppEvent::DeviceStatus(s) => format!("dev:{:?}", s.state),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "usb:NotShared",
            "dev:UsbDetected",
            "usb:Shared",
            "usb:Attached",
            "dev:AttachedToWsl",
            "dev:Ready"
        ]
    );
    let AppEvent::DeviceStatus(ready) = events.last().unwrap() else {
        unreachable!()
    };
    assert_eq!(ready.udid.as_deref(), Some(UDID));
    assert_eq!(ready.info.as_ref().unwrap().name, "Zvi's iPhone");

    // Further polls of an unchanged system are silent and do not re-query info.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(drain(&mut rx).is_empty());
    assert_eq!(count_calls(&mock, "usbipd", "bind"), 1);
    assert_eq!(count_calls(&mock, "usbipd", "attach"), 1);
    let info_calls = mock
        .calls()
        .iter()
        .filter(|c| c.args.contains(&"ideviceinfo".to_string()))
        .count();
    assert_eq!(info_calls, 1);

    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(1), handle)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn watcher_reports_unplug_and_survives_missing_tools() {
    let (mock, bridge, bus) = setup(wsl());
    let mut rx = bus.subscribe();
    mock.on_once(
        "usbipd",
        &["state"],
        CommandOutput::ok(state_doc("2-4", true, true)),
    );
    mock.on("usbipd", &["state"], CommandOutput::ok(r#"{"Devices":[]}"#));
    // libimobiledevice missing in WSL: listing errors are tolerated.
    let cancel = CancellationToken::new();
    let handle = bridge.spawn_watcher(Duration::from_millis(20), cancel.clone());
    let events = recv_until(&mut rx, |e| {
        matches!(e, AppEvent::DeviceStatus(s) if s.state == DeviceConnectionState::Disconnected)
    })
    .await;
    assert!(matches!(&events[0], AppEvent::UsbLink(l) if l.state == UsbLinkState::Attached));
    assert!(events
        .iter()
        .any(|e| matches!(e, AppEvent::UsbLink(l) if l.state == UsbLinkState::Detached)));
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(1), handle)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn watcher_does_not_auto_attach_with_native_tools() {
    let (mock, bridge, bus) = setup(Some(ToolLocation::Native));
    let mut rx = bus.subscribe();
    mock.on(
        "usbipd",
        &["state"],
        CommandOutput::ok(state_doc("2-4", false, false)),
    );
    mock.on(
        "idevice_id",
        &["-l"],
        CommandOutput::ok(format!("{UDID}\n")),
    );
    mock.on("ideviceinfo", &["-u", UDID], CommandOutput::ok(INFO));
    let cancel = CancellationToken::new();
    let handle = bridge.spawn_watcher(Duration::from_millis(20), cancel.clone());
    recv_until(
        &mut rx,
        |e| matches!(e, AppEvent::DeviceStatus(s) if s.state == DeviceConnectionState::Ready),
    )
    .await;
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(1), handle)
        .await
        .unwrap()
        .unwrap();
    assert!(!mock.was_called("usbipd", &["bind"]));
    assert!(!mock.was_called("usbipd", &["attach"]));
}

#[tokio::test]
async fn watcher_exits_promptly_on_cancel() {
    let (_mock, bridge, _) = setup(None);
    let cancel = CancellationToken::new();
    let handle = bridge.spawn_watcher(Duration::from_secs(3600), cancel.clone());
    tokio::time::sleep(Duration::from_millis(20)).await;
    cancel.cancel();
    tokio::time::timeout(Duration::from_millis(500), handle)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn share_elevated_asks_uac_once_per_unshared_iphone() {
    let (mock, bridge, _) = setup(None);
    let list = "Connected:\nBUSID  VID:PID    DEVICE                                    STATE\n\
                1-3    046d:c52b  Logitech USB Input Device                 Not shared\n\
                1-9    05ac:12a8  Apple Mobile Device USB Composite Device  Not shared\n";
    mock.on("usbipd", &["state"], CommandOutput::failed(1, "unknown"));
    mock.on("usbipd", &["list"], CommandOutput::ok(list));
    mock.on("powershell", &[], CommandOutput::ok(""));
    mock.on("usbipd", &["bind"], CommandOutput::ok(""));
    mock.on("usbipd", &["attach"], CommandOutput::ok(""));
    let attached = bridge.share_iphones_elevated().await.unwrap();
    assert_eq!(attached.len(), 1);
    assert_eq!(mock.call_count("powershell", &[]), 1);
    let ps = mock
        .calls()
        .into_iter()
        .find(|c| c.program == "powershell")
        .unwrap();
    assert!(ps
        .args
        .last()
        .unwrap()
        .contains("'bind','--busid','1-9' -Verb RunAs"));
}

#[tokio::test]
async fn share_elevated_reports_declined_prompt() {
    let (mock, bridge, _) = setup(None);
    let list = "Connected:\nBUSID  VID:PID    DEVICE                                    STATE\n\
                1-9    05ac:12a8  Apple Mobile Device USB Composite Device  Not shared\n";
    mock.on("usbipd", &["state"], CommandOutput::failed(1, "unknown"));
    mock.on("usbipd", &["list"], CommandOutput::ok(list));
    mock.on_fail(
        "powershell",
        &[],
        1,
        "Start-Process : This command cannot be run due to the error: The operation was canceled by the user.",
    );
    let err = bridge.share_iphones_elevated().await.unwrap_err();
    assert!(err.to_string().contains("declined"), "{err}");
}
