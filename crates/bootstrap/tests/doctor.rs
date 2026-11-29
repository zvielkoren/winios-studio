#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! `Doctor` end-to-end tests against `MockCommandRunner` + realistic fixtures.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use winios_bootstrap::checks::ids;
use winios_bootstrap::{Doctor, FEATURES_SCRIPT, VIRTUALIZATION_SCRIPT};
use winios_core::process::mock::MockCommandRunner;
use winios_core::{AppEvent, CheckStatus, CommandOutput, DoctorCheck, EventBus};

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn fixture(name: &str) -> String {
    std::fs::read_to_string(fixture_path(name)).unwrap()
}

/// Read a UTF-16LE fixture the way `TokioCommandRunner` would: lossy UTF-8.
fn fixture_utf16_as_lossy(name: &str) -> String {
    String::from_utf8_lossy(&std::fs::read(fixture_path(name)).unwrap()).into_owned()
}

fn ps(script: &str) -> [&str; 4] {
    ["-NoProfile", "-NonInteractive", "-Command", script]
}

/// A fully healthy Windows 11 machine.
fn healthy() -> MockCommandRunner {
    let m = MockCommandRunner::new();
    m.on("cmd", &["/c", "ver"], CommandOutput::ok(fixture("ver.txt")));
    m.on(
        "powershell",
        &ps(VIRTUALIZATION_SCRIPT),
        CommandOutput::ok("VirtualizationFirmwareEnabled=True\r\nHypervisorPresent=True\r\n"),
    );
    m.on(
        "powershell",
        &ps(FEATURES_SCRIPT),
        CommandOutput::ok(
            "VirtualMachinePlatform=Enabled\r\nMicrosoft-Windows-Subsystem-Linux=Enabled\r\n",
        ),
    );
    m.on(
        "wsl",
        &["--status"],
        CommandOutput::ok(fixture_utf16_as_lossy("wsl_status.utf16le.bin")),
    );
    m.on(
        "wsl",
        &["-l", "-v"],
        CommandOutput::ok(fixture_utf16_as_lossy("wsl_list_v.utf16le.bin")),
    );
    m.on(
        "wsl",
        &["-d", "Ubuntu", "--", "test", "-e", "/dev/kvm"],
        CommandOutput::ok(""),
    );
    m.on(
        "docker",
        &["version"],
        CommandOutput::ok(fixture("docker_version_running.json")),
    );
    m.on(
        "usbipd",
        &["--version"],
        CommandOutput::ok("4.3.0+44.Branch.master.Sha.2bcd2f4a\r\n"),
    );
    for tool in [
        "idevice_id",
        "ideviceinfo",
        "ideviceinstaller",
        "idevicesyslog",
    ] {
        m.on(
            tool,
            &["--version"],
            CommandOutput::ok(format!("{tool} 1.3.0-190-g0cfb0d4\n")),
        );
    }
    m.on("zsign", &["-v"], CommandOutput::ok("version: 1.1.3\n"));
    m.on("winget", &["--version"], CommandOutput::ok("v1.12.350\r\n"));
    m
}

fn find<'a>(checks: &'a [DoctorCheck], id: &str) -> &'a DoctorCheck {
    checks
        .iter()
        .find(|c| c.id == id)
        .unwrap_or_else(|| panic!("missing check {id}"))
}

fn doctor(m: MockCommandRunner) -> Doctor {
    Doctor::new(Arc::new(m), PathBuf::from("C:\\nonexistent\\bin"), None)
}

#[tokio::test]
async fn healthy_machine_passes_everything_and_publishes_events() {
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let d = Doctor::new(
        Arc::new(healthy()),
        PathBuf::from("C:\\nonexistent\\bin"),
        Some(bus),
    );
    let checks = d.run_all().await;
    let got: Vec<&str> = checks.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(got, ids::ALL.to_vec());
    for c in &checks {
        assert_eq!(c.status, CheckStatus::Pass, "{c:?}");
        assert!(!c.auto_fixable);
    }
    assert!(find(&checks, ids::WINDOWS_VERSION).detail.contains("26200"));
    assert!(find(&checks, ids::WSL2).detail.contains("Ubuntu (default)"));
    assert!(find(&checks, ids::DOCKER).detail.contains("28.5.1"));
    assert!(find(&checks, ids::USBIPD).detail.contains("4.3.0"));

    let mut published = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        match ev {
            AppEvent::DoctorCheck(c) => published.push(c.id),
            other => panic!("unexpected event {other:?}"),
        }
    }
    published.sort();
    let mut expected: Vec<String> = ids::ALL.iter().map(|s| s.to_string()).collect();
    expected.sort();
    assert_eq!(published, expected);
}

#[tokio::test]
async fn bare_machine_never_panics_and_flags_fixable_items() {
    let checks = doctor(MockCommandRunner::new()).run_all().await;
    assert_eq!(checks.len(), ids::ALL.len());
    let status = |id| find(&checks, id).status;
    assert_eq!(status(ids::WINDOWS_VERSION), CheckStatus::Fail);
    assert_eq!(status(ids::VIRTUALIZATION), CheckStatus::Warn);
    assert_eq!(status(ids::WINDOWS_FEATURES), CheckStatus::Warn);
    assert_eq!(status(ids::WSL2), CheckStatus::Fail);
    assert_eq!(status(ids::WSL_KVM), CheckStatus::Skipped);
    assert_eq!(status(ids::DOCKER), CheckStatus::Fail);
    assert_eq!(status(ids::USBIPD), CheckStatus::Fail);
    assert_eq!(status(ids::LIBIMOBILEDEVICE), CheckStatus::Fail);
    assert_eq!(status(ids::ZSIGN), CheckStatus::Warn);
    assert_eq!(status(ids::WINGET), CheckStatus::Fail);

    let fixable: Vec<&str> = checks
        .iter()
        .filter(|c| c.auto_fixable)
        .map(|c| c.id.as_str())
        .collect();
    assert_eq!(
        fixable,
        vec![
            ids::WSL2,
            ids::DOCKER,
            ids::USBIPD,
            ids::LIBIMOBILEDEVICE,
            ids::ZSIGN
        ]
    );
    let imd = find(&checks, ids::LIBIMOBILEDEVICE);
    assert!(imd.detail.contains("idevicesyslog"));
    assert!(imd.fix_hint.as_deref().unwrap().contains("winios setup"));
}

#[tokio::test]
async fn docker_daemon_down_is_fail_with_start_hint() {
    let m = MockCommandRunner::new();
    m.on(
        "docker",
        &["version"],
        CommandOutput {
            code: Some(1),
            stdout: fixture("docker_version_daemon_down.json"),
            stderr: fixture("docker_daemon_down.stderr.txt"),
        },
    );
    let c = doctor(m).run_check(ids::DOCKER).await.unwrap();
    assert_eq!(c.status, CheckStatus::Fail);
    assert!(!c.auto_fixable);
    assert!(c.detail.contains("start Docker Desktop"), "{}", c.detail);
    assert!(c.detail.contains("dockerDesktopLinuxEngine"));
    assert!(c.fix_hint.unwrap().contains("Docker Desktop"));
}

#[tokio::test]
async fn docker_missing_is_auto_fixable() {
    let m = MockCommandRunner::new();
    m.not_found("docker");
    let c = doctor(m).run_check(ids::DOCKER).await.unwrap();
    assert_eq!(c.status, CheckStatus::Fail);
    assert!(c.auto_fixable);
}

#[tokio::test]
async fn old_usbipd_fails_and_is_fixable() {
    let m = MockCommandRunner::new();
    m.on(
        "usbipd",
        &["--version"],
        CommandOutput::ok("usbipd-win 2.4.1\n"),
    );
    let c = doctor(m).run_check(ids::USBIPD).await.unwrap();
    assert_eq!(c.status, CheckStatus::Fail);
    assert!(c.auto_fixable);
    assert!(c.detail.contains("2.4.1"));
}

#[tokio::test]
async fn windows_build_thresholds() {
    for (ver, expected) in [
        (
            "Microsoft Windows [Version 10.0.19045.3803]",
            CheckStatus::Warn,
        ),
        (
            "Microsoft Windows [Version 10.0.18363.1556]",
            CheckStatus::Fail,
        ),
        (
            "Microsoft Windows [Version 10.0.22000.2538]",
            CheckStatus::Pass,
        ),
    ] {
        let m = MockCommandRunner::new();
        m.on("cmd", &["/c", "ver"], CommandOutput::ok(ver));
        let c = doctor(m).run_check(ids::WINDOWS_VERSION).await.unwrap();
        assert_eq!(c.status, expected, "{ver}");
    }
}

#[tokio::test]
async fn virtualization_disabled_fails() {
    let m = MockCommandRunner::new();
    m.on(
        "powershell",
        &ps(VIRTUALIZATION_SCRIPT),
        CommandOutput::ok("VirtualizationFirmwareEnabled=False\r\nHypervisorPresent=False\r\n"),
    );
    let c = doctor(m).run_check(ids::VIRTUALIZATION).await.unwrap();
    assert_eq!(c.status, CheckStatus::Fail);
    assert!(c.fix_hint.unwrap().contains("BIOS"));
}

#[tokio::test]
async fn wsl_not_installed_is_fixable() {
    let m = MockCommandRunner::new();
    let text = fixture_utf16_as_lossy("wsl_not_installed.utf16le.bin");
    m.on(
        "wsl",
        &[],
        CommandOutput {
            code: Some(-1),
            stdout: text,
            stderr: String::new(),
        },
    );
    let checks = doctor(m).run_all().await;
    let wsl = find(&checks, ids::WSL2);
    assert_eq!(wsl.status, CheckStatus::Fail);
    assert!(wsl.auto_fixable);
    assert!(wsl
        .fix_hint
        .as_deref()
        .unwrap()
        .contains("wsl --install --no-distribution"));
    assert_eq!(find(&checks, ids::WSL_KVM).status, CheckStatus::Skipped);
}

#[tokio::test]
async fn wsl_without_v2_distro_fails() {
    let m = MockCommandRunner::new();
    m.on(
        "wsl",
        &["--status"],
        CommandOutput::ok("Default Version: 1\r\n"),
    );
    m.on(
        "wsl",
        &["-l", "-v"],
        CommandOutput::ok(
            "  NAME      STATE           VERSION\r\n* Legacy    Stopped         1\r\n",
        ),
    );
    let c = doctor(m).run_check(ids::WSL2).await.unwrap();
    assert_eq!(c.status, CheckStatus::Fail);
    assert!(c.fix_hint.unwrap().contains("--set-version Legacy 2"));
}

#[tokio::test]
async fn kvm_missing_in_preferred_distro_fails() {
    let m = healthy();
    m.on(
        "wsl",
        &["-d", "docker-desktop", "--", "test", "-e", "/dev/kvm"],
        CommandOutput::failed(1, ""),
    );
    let runner = Arc::new(m);
    let d =
        Doctor::new(runner.clone(), PathBuf::from("C:\\x"), None).with_wsl_distro("docker-desktop");
    let c = d.run_check(ids::WSL_KVM).await.unwrap();
    assert_eq!(c.status, CheckStatus::Fail);
    assert!(c.detail.contains("docker-desktop"));
    assert!(c.fix_hint.unwrap().contains("nestedVirtualization=true"));
    assert!(runner.was_called("wsl", &["-d", "docker-desktop"]));
    assert!(!runner.was_called("wsl", &["-d", "Ubuntu"]));
    // WSL is always invoked with UTF-8 output requested.
    assert!(runner
        .calls()
        .iter()
        .filter(|c| c.program == "wsl")
        .all(|c| c.env.contains(&("WSL_UTF8".into(), "1".into()))));
}

#[tokio::test]
async fn features_needing_elevation_warn_unless_wsl_works() {
    let elevation = "VirtualMachinePlatform=ERROR:The requested operation requires elevation.\r\n\
Microsoft-Windows-Subsystem-Linux=ERROR:The requested operation requires elevation.\r\n";

    // WSL2 working → the features must be enabled.
    let with_wsl = MockCommandRunner::new();
    with_wsl.on(
        "powershell",
        &ps(FEATURES_SCRIPT),
        CommandOutput::ok(elevation),
    );
    with_wsl.on(
        "wsl",
        &["--status"],
        CommandOutput::ok(fixture_utf16_as_lossy("wsl_status.utf16le.bin")),
    );
    with_wsl.on(
        "wsl",
        &["-l", "-v"],
        CommandOutput::ok(fixture_utf16_as_lossy("wsl_list_v.utf16le.bin")),
    );
    let c = doctor(with_wsl)
        .run_check(ids::WINDOWS_FEATURES)
        .await
        .unwrap();
    assert_eq!(c.status, CheckStatus::Pass, "{c:?}");

    // No WSL → honest warning asking for elevation.
    let no_wsl = MockCommandRunner::new();
    no_wsl.on(
        "powershell",
        &ps(FEATURES_SCRIPT),
        CommandOutput::ok(elevation),
    );
    let c = doctor(no_wsl)
        .run_check(ids::WINDOWS_FEATURES)
        .await
        .unwrap();
    assert_eq!(c.status, CheckStatus::Warn);
    assert!(!c.auto_fixable);
    assert!(c.detail.contains("administrator"));
}

#[tokio::test]
async fn disabled_features_fail_and_are_fixable() {
    let m = MockCommandRunner::new();
    m.on(
        "powershell",
        &ps(FEATURES_SCRIPT),
        CommandOutput::ok(
            "VirtualMachinePlatform=Disabled\r\nMicrosoft-Windows-Subsystem-Linux=Enabled\r\n",
        ),
    );
    let c = doctor(m).run_check(ids::WINDOWS_FEATURES).await.unwrap();
    assert_eq!(c.status, CheckStatus::Fail);
    assert!(c.auto_fixable);
    assert!(c.detail.contains("VirtualMachinePlatform"));
}

#[tokio::test]
async fn libimobiledevice_prefers_bin_dir_copies() {
    let dir = tempfile::tempdir().unwrap();
    for tool in [
        "idevice_id",
        "ideviceinfo",
        "ideviceinstaller",
        "idevicesyslog",
    ] {
        std::fs::write(dir.path().join(format!("{tool}.exe")), b"MZ").unwrap();
        // not on PATH, but present in bin_dir
    }
    let m = MockCommandRunner::new();
    for tool in [
        "idevice_id",
        "ideviceinfo",
        "ideviceinstaller",
        "idevicesyslog",
    ] {
        m.on(
            tool,
            &["--version"],
            CommandOutput::ok(format!("{tool} 1.3.0")),
        );
    }
    let runner = Arc::new(m);
    let d = Doctor::new(runner.clone(), dir.path().to_path_buf(), None);
    let c = d.run_check(ids::LIBIMOBILEDEVICE).await.unwrap();
    assert_eq!(c.status, CheckStatus::Pass);
    assert!(c.detail.contains("idevicesyslog 1.3.0"));
    let calls = runner.calls();
    assert_eq!(calls.len(), 4);
    for call in calls {
        assert!(
            Path::new(&call.program).starts_with(dir.path()),
            "expected absolute bin_dir path, got {}",
            call.program
        );
    }
}

#[tokio::test]
async fn partial_libimobiledevice_lists_missing_tools() {
    let m = MockCommandRunner::new();
    m.on("idevice_id", &[], CommandOutput::ok("idevice_id 1.3.0"));
    m.on("ideviceinfo", &[], CommandOutput::ok("ideviceinfo 1.3.0"));
    let c = doctor(m).run_check(ids::LIBIMOBILEDEVICE).await.unwrap();
    assert_eq!(c.status, CheckStatus::Fail);
    assert_eq!(c.detail, "missing: ideviceinstaller, idevicesyslog");
    assert!(c.auto_fixable);
}

#[tokio::test]
async fn unknown_check_id_returns_none() {
    assert!(doctor(MockCommandRunner::new())
        .run_check("nope")
        .await
        .is_none());
}

#[test]
fn doctor_check_serializes_camel_case() {
    let c = DoctorCheck {
        id: ids::ZSIGN.into(),
        name: winios_bootstrap::check_name(ids::ZSIGN).into(),
        status: CheckStatus::Warn,
        detail: "x".into(),
        fix_hint: None,
        auto_fixable: true,
    };
    let v = serde_json::to_value(AppEvent::DoctorCheck(c)).unwrap();
    assert_eq!(v["type"], "doctorCheck");
    assert_eq!(v["payload"]["autoFixable"], true);
}

#[tokio::test]
async fn remote_mac_skips_docker_and_kvm_without_running_them() {
    let m = Arc::new(MockCommandRunner::new());
    let checks = Doctor::new(m.clone(), PathBuf::from(r"C:\nonexistent\bin"), None)
        .with_local_vm(false)
        .run_all()
        .await;
    for id in [ids::DOCKER, ids::WSL_KVM] {
        let c = find(&checks, id);
        assert_eq!(c.status, CheckStatus::Skipped, "{c:?}");
        assert!(
            !c.auto_fixable,
            "the installer must not install Docker Desktop"
        );
    }
    assert!(!m.calls().iter().any(|c| c.program == "docker"));
    // usbipd is still required for the iPhone.
    assert_eq!(find(&checks, ids::USBIPD).status, CheckStatus::Fail);
    let single = Doctor::new(m, PathBuf::from(r"C:\nonexistent\bin"), None)
        .with_local_vm(false)
        .run_check(ids::DOCKER)
        .await
        .unwrap();
    assert_eq!(single.status, CheckStatus::Skipped);
}

#[tokio::test]
async fn cloudflare_tunnel_adds_the_cloudflared_check() {
    let m = Arc::new(MockCommandRunner::new());
    m.not_found("cloudflared");
    let plain = Doctor::new(m.clone(), PathBuf::from(r"C:\nonexistent\bin"), None)
        .run_all()
        .await;
    assert_eq!(plain.len(), ids::ALL.len());
    assert!(!m.calls().iter().any(|c| c.program == "cloudflared"));

    let checks = Doctor::new(m.clone(), PathBuf::from(r"C:\nonexistent\bin"), None)
        .with_local_vm(false)
        .with_cloudflare_tunnel(true)
        .run_all()
        .await;
    assert_eq!(checks.len(), ids::ALL.len() + 1);
    let c = find(&checks, ids::CLOUDFLARED);
    assert_eq!(c.status, CheckStatus::Fail);
    assert!(c.auto_fixable, "installed with winget");

    let ok = Arc::new(MockCommandRunner::new());
    ok.on(
        "cloudflared",
        &["--version"],
        CommandOutput::ok("cloudflared version 2026.11.0 (built 2026-11-03-1200 UTC)"),
    );
    let c = Doctor::new(ok, PathBuf::from(r"C:\nonexistent\bin"), None)
        .run_check(ids::CLOUDFLARED)
        .await
        .unwrap();
    assert_eq!(c.status, CheckStatus::Pass);
    assert!(c.detail.contains("2026.11"), "{}", c.detail);
}
