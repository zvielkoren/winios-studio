#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Lifecycle flows driven entirely by `MockCommandRunner` (no Docker / WSL / SSH).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::broadcast::Receiver;
use tokio_util::sync::CancellationToken;
use winios_core::process::mock::MockCommandRunner;
use winios_core::{AppEvent, CommandOutput, EventBus, VmConfig, VmPhase};
use winios_vm_engine::{BootPolicy, VmEngine, VmError};

const RUNNING: &str = include_str!("fixtures/inspect_running.json");
const EXITED: &str = include_str!("fixtures/inspect_exited.json");
const MISSING: &str = include_str!("fixtures/inspect_missing.stderr");
const STATS: &str = include_str!("fixtures/stats.json");

fn engine_with(mock: Arc<MockCommandRunner>, cfg: VmConfig) -> (VmEngine, EventBus) {
    let bus = EventBus::default();
    let engine = VmEngine::new(mock, cfg, bus.clone())
        .with_boot_policy(BootPolicy::immediate(Duration::from_millis(200)));
    (engine, bus)
}

fn engine(mock: Arc<MockCommandRunner>) -> (VmEngine, EventBus) {
    engine_with(
        mock,
        VmConfig {
            mode: Some(winios_core::VmMode::Local),
            ..VmConfig::default()
        },
    )
}

fn phases(rx: &mut Receiver<AppEvent>) -> Vec<VmPhase> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let AppEvent::VmState(s) = ev {
            out.push(s.phase);
        }
    }
    out
}

#[tokio::test]
async fn status_maps_container_states() {
    let mock = MockCommandRunner::new().shared();
    mock.on("docker", &["inspect"], CommandOutput::failed(1, MISSING));
    let (e, _) = engine(mock);
    assert_eq!(e.status().await.unwrap().phase, VmPhase::NotInstalled);

    let mock = MockCommandRunner::new().shared();
    mock.on("docker", &["inspect"], CommandOutput::ok(EXITED));
    let (e, _) = engine(mock.clone());
    assert_eq!(e.status().await.unwrap().phase, VmPhase::Stopped);
    assert!(
        !mock.was_called("ssh", &[]),
        "no SSH probe for a stopped container"
    );

    let mock = MockCommandRunner::new().shared();
    mock.on("docker", &["inspect"], CommandOutput::ok(RUNNING));
    mock.on("ssh", &[], CommandOutput::ok(""));
    let (e, _) = engine(mock.clone());
    assert_eq!(e.status().await.unwrap().phase, VmPhase::Running);
    assert!(mock.was_called(
        "docker",
        &[
            "inspect",
            "--type",
            "container",
            "--format",
            "{{json .State}}",
            "winios-macos"
        ]
    ));
    assert!(mock.was_called("ssh", &["-o", "BatchMode=yes", "-o", "ConnectTimeout=1"]));

    let mock = MockCommandRunner::new().shared();
    mock.on("docker", &["inspect"], CommandOutput::ok(RUNNING));
    mock.on("ssh", &[], CommandOutput::failed(255, "Connection refused"));
    let (e, _) = engine(mock);
    assert_eq!(e.status().await.unwrap().phase, VmPhase::Booting);
}

#[tokio::test]
async fn status_reports_daemon_down() {
    let mock = MockCommandRunner::new().shared();
    mock.on(
        "docker",
        &["inspect"],
        CommandOutput::failed(
            1,
            "error during connect: this error may indicate that the docker daemon is not running",
        ),
    );
    let (e, _) = engine(mock);
    assert!(matches!(
        e.status().await,
        Err(VmError::DockerUnavailable(_))
    ));
}

#[tokio::test]
async fn start_waits_for_ssh_with_backoff() {
    let mock = MockCommandRunner::new().shared();
    mock.on_once("docker", &["inspect"], CommandOutput::ok(EXITED));
    mock.on("docker", &["inspect"], CommandOutput::ok(RUNNING));
    mock.on(
        "docker",
        &["start", "winios-macos"],
        CommandOutput::ok("winios-macos"),
    );
    mock.on_once("ssh", &[], CommandOutput::failed(255, "Connection refused"));
    mock.on_once("ssh", &[], CommandOutput::failed(255, "Connection reset"));
    mock.on("ssh", &[], CommandOutput::ok(""));
    let (e, bus) = engine(mock.clone());
    let mut rx = bus.subscribe();

    e.start().await.unwrap();

    assert_eq!(
        phases(&mut rx),
        [VmPhase::Starting, VmPhase::Booting, VmPhase::Running]
    );
    let ssh_calls = mock.calls().iter().filter(|c| c.program == "ssh").count();
    assert_eq!(ssh_calls, 3);
    assert!(mock.was_called("docker", &["start", "winios-macos"]));
}

#[tokio::test]
async fn start_on_running_container_skips_docker_start() {
    let mock = MockCommandRunner::new().shared();
    mock.on("docker", &["inspect"], CommandOutput::ok(RUNNING));
    mock.on("ssh", &[], CommandOutput::ok(""));
    let (e, bus) = engine(mock.clone());
    let mut rx = bus.subscribe();
    e.start().await.unwrap();
    assert_eq!(phases(&mut rx), [VmPhase::Running]);
    assert!(!mock.was_called("docker", &["start"]));
}

#[tokio::test]
async fn start_times_out() {
    let mock = MockCommandRunner::new().shared();
    mock.on("docker", &["inspect"], CommandOutput::ok(RUNNING));
    mock.on("ssh", &[], CommandOutput::failed(255, "Connection refused"));
    let bus = EventBus::default();
    let e = VmEngine::new(
        mock,
        VmConfig {
            mode: Some(winios_core::VmMode::Local),
            ..VmConfig::default()
        },
        bus.clone(),
    )
    .with_boot_policy(BootPolicy::immediate(Duration::from_millis(30)));
    let mut rx = bus.subscribe();
    let err = e.start().await.unwrap_err();
    assert!(matches!(err, VmError::BootTimeout { .. }), "{err:?}");
    assert_eq!(phases(&mut rx).last(), Some(&VmPhase::Error));
}

#[tokio::test]
async fn start_detects_container_exit_during_boot() {
    let mock = MockCommandRunner::new().shared();
    mock.on("docker", &["inspect"], CommandOutput::ok(EXITED));
    mock.on("docker", &["start"], CommandOutput::ok(""));
    mock.on("ssh", &[], CommandOutput::failed(255, "Connection refused"));
    let (e, _) = engine(mock);
    assert!(matches!(e.start().await, Err(VmError::ContainerExited(_))));
}

#[tokio::test]
async fn start_can_be_cancelled() {
    let mock = MockCommandRunner::new().shared();
    mock.on("docker", &["inspect"], CommandOutput::ok(RUNNING));
    mock.on("ssh", &[], CommandOutput::failed(255, "Connection refused"));
    let e = VmEngine::new(
        mock,
        VmConfig {
            mode: Some(winios_core::VmMode::Local),
            ..VmConfig::default()
        },
        EventBus::default(),
    )
    .with_boot_policy(BootPolicy {
        timeout: Duration::from_secs(600),
        initial_interval: Duration::from_secs(60),
        ..BootPolicy::default()
    });
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let e = e.clone();
        let cancel = cancel.clone();
        async move { e.start_with_cancel(cancel).await }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    cancel.cancel();
    let res = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("start did not observe cancellation")
        .unwrap();
    assert!(matches!(
        res,
        Err(VmError::Core(winios_core::CoreError::Cancelled))
    ));
}

#[tokio::test]
async fn start_requires_container() {
    let mock = MockCommandRunner::new().shared();
    mock.on("docker", &["inspect"], CommandOutput::failed(1, MISSING));
    let (e, bus) = engine(mock);
    let mut rx = bus.subscribe();
    assert!(matches!(e.start().await, Err(VmError::NotInstalled)));
    assert_eq!(phases(&mut rx), [VmPhase::NotInstalled]);
}

#[tokio::test]
async fn stop_running_container() {
    let mock = MockCommandRunner::new().shared();
    mock.on("docker", &["inspect"], CommandOutput::ok(RUNNING));
    mock.on("docker", &["stop"], CommandOutput::ok("winios-macos"));
    let (e, bus) = engine(mock.clone());
    let mut rx = bus.subscribe();
    e.stop().await.unwrap();
    assert!(mock.was_called("docker", &["stop", "-t", "60", "winios-macos"]));
    assert_eq!(phases(&mut rx), [VmPhase::Stopping, VmPhase::Stopped]);
}

#[tokio::test]
async fn stop_already_stopped_is_noop() {
    let mock = MockCommandRunner::new().shared();
    mock.on("docker", &["inspect"], CommandOutput::ok(EXITED));
    let (e, _) = engine(mock.clone());
    e.stop().await.unwrap();
    assert!(!mock.was_called("docker", &["stop"]));
}

#[tokio::test]
async fn telemetry_sample() {
    let mock = MockCommandRunner::new().shared();
    mock.on("docker", &["stats"], CommandOutput::ok(STATS));
    let (e, _) = engine(mock.clone());
    let t = e.telemetry().await.unwrap();
    assert_eq!(t.pids, 42);
    assert_eq!(t.mem_limit_bytes, 8 * 1024 * 1024 * 1024);
    assert!(mock.was_called(
        "docker",
        &[
            "stats",
            "--no-stream",
            "--format",
            "{{json .}}",
            "winios-macos"
        ]
    ));
}

#[tokio::test]
async fn telemetry_missing_container() {
    let mock = MockCommandRunner::new().shared();
    mock.on(
        "docker",
        &["stats"],
        CommandOutput::failed(
            1,
            "Error response from daemon: No such container: winios-macos",
        ),
    );
    let (e, _) = engine(mock);
    assert!(matches!(e.telemetry().await, Err(VmError::NotInstalled)));
}

#[tokio::test]
async fn telemetry_poller_publishes_until_cancelled() {
    let mock = MockCommandRunner::new().shared();
    // First sample fails (logged and skipped), the rest succeed.
    mock.on_once("docker", &["stats"], CommandOutput::ok("garbage"));
    mock.on("docker", &["stats"], CommandOutput::ok(STATS));
    let (e, bus) = engine(mock);
    let mut rx = bus.subscribe();
    let cancel = CancellationToken::new();
    let handle = e.spawn_telemetry_poller(Duration::from_millis(5), cancel.clone());

    let mut samples = 0;
    while samples < 3 {
        let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("no telemetry published")
            .unwrap();
        if let AppEvent::VmTelemetry(t) = ev {
            assert_eq!(t.pids, 42);
            samples += 1;
        }
    }
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("poller did not stop")
        .unwrap();
}

#[tokio::test]
async fn exec_runs_over_ssh() {
    let mock = MockCommandRunner::new().shared();
    mock.on("ssh", &[], CommandOutput::ok("14.6.1\n"));
    let (e, _) = engine(mock.clone());
    let out = e.exec("sw_vers -productVersion").await.unwrap();
    assert_eq!(out.stdout.trim(), "14.6.1");
    let call = mock.calls().pop().unwrap();
    assert_eq!(
        call.args,
        [
            "-p",
            "50922",
            "-o",
            "StrictHostKeyChecking=accept-new",
            "-o",
            "BatchMode=yes",
            "user@127.0.0.1",
            "--",
            "sw_vers -productVersion"
        ]
    );
    // Remote non-zero exits are returned, not turned into errors.
    let mock = MockCommandRunner::new().shared();
    mock.on("ssh", &[], CommandOutput::failed(1, "no such file"));
    let (e, _) = engine(mock);
    assert_eq!(e.exec("ls /nope").await.unwrap().code, Some(1));
}

#[tokio::test]
async fn mount_shared_runs_mount_script() {
    let cfg = VmConfig {
        shared_host_dir: Some(PathBuf::from(r"C:\Users\me\proj")),
        mode: Some(winios_core::VmMode::Local),
        ..VmConfig::default()
    };
    let mock = MockCommandRunner::new().shared();
    mock.on("ssh", &[], CommandOutput::ok("winios: mounted"));
    let (e, _) = engine_with(mock.clone(), cfg.clone());
    assert!(e.mount_shared().await.unwrap());
    let remote = mock.calls().pop().unwrap().args.pop().unwrap();
    assert!(remote.starts_with("/bin/sh -c "));
    assert!(remote.contains("mount_9p"));
    assert!(remote.contains("/Users/user/winios-shared"));

    let mock = MockCommandRunner::new().shared();
    mock.on(
        "ssh",
        &[],
        CommandOutput::failed(1, "sudo: a password is required"),
    );
    let (e, _) = engine_with(mock, cfg);
    assert!(matches!(
        e.mount_shared().await,
        Err(VmError::SharedFolder(m)) if m.contains("password")
    ));

    let (e, _) = engine(MockCommandRunner::new().shared());
    assert!(!e.mount_shared().await.unwrap());
}
