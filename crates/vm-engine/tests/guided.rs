#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Guided setup flows driven by `MockCommandRunner`.

use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use winios_core::process::mock::MockCommandRunner;
use winios_core::{CommandOutput, EventBus, VmConfig};
use winios_vm_engine::{BootPolicy, GuestSshStatus, StepOutcome, VmEngine, VmError};

fn engine(mock: Arc<MockCommandRunner>) -> VmEngine {
    VmEngine::new(
        mock,
        VmConfig {
            mode: Some(winios_core::VmMode::Local),
            ..VmConfig::default()
        },
        EventBus::default(),
    )
    .with_boot_policy(BootPolicy::immediate(Duration::from_millis(200)))
}

#[tokio::test]
async fn ssh_status_distinguishes_installer_from_missing_key() {
    let mock = MockCommandRunner::new().shared();
    mock.on_fail("ssh", &[], 255, "Connection closed by 127.0.0.1 port 50922");
    assert_eq!(
        engine(mock).guest_ssh_status().await.unwrap(),
        GuestSshStatus::Unreachable
    );

    let mock = MockCommandRunner::new().shared();
    mock.on_fail(
        "ssh",
        &[],
        255,
        "user@127.0.0.1: Permission denied (publickey,password).",
    );
    assert_eq!(
        engine(mock).guest_ssh_status().await.unwrap(),
        GuestSshStatus::NeedsKey
    );
}

#[tokio::test]
async fn stale_host_key_is_removed_and_probe_retried() {
    let mock = MockCommandRunner::new().shared();
    mock.on_once(
        "ssh",
        &[],
        CommandOutput::failed(255, "WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!"),
    );
    mock.on("ssh", &[], CommandOutput::ok(""));
    mock.on("ssh-keygen", &["-R"], CommandOutput::ok(""));
    assert_eq!(
        engine(mock.clone()).guest_ssh_status().await.unwrap(),
        GuestSshStatus::Ready
    );
    assert!(mock.was_called("ssh-keygen", &["-R", "[127.0.0.1]:50922"]));
}

#[tokio::test]
async fn provision_installs_missing_tools_and_stops_at_xcode() {
    let mock = MockCommandRunner::new().shared();
    // clt, homebrew, cocoapods: present.
    for _ in 0..3 {
        mock.on_once("ssh", &[], CommandOutput::ok(""));
    }
    // flutter: missing → install (streams) → re-check ok.
    mock.on_once("ssh", &[], CommandOutput::failed(1, ""));
    mock.on_once(
        "ssh",
        &[],
        CommandOutput::ok("Flutter 3.27.1 • channel stable"),
    );
    mock.on_once("ssh", &[], CommandOutput::ok(""));
    // xcode: missing (manual) → later steps blocked without SSH calls.
    mock.on_once("ssh", &[], CommandOutput::failed(1, ""));

    let report = engine(mock.clone())
        .provision_guest(CancellationToken::new())
        .await
        .unwrap();
    let outcome = |id: &str| {
        report
            .steps
            .iter()
            .find(|s| s.id == id)
            .unwrap()
            .outcome
            .clone()
    };
    assert_eq!(outcome("clt"), StepOutcome::AlreadyDone);
    assert_eq!(outcome("flutter"), StepOutcome::Installed);
    assert!(matches!(outcome("xcode"), StepOutcome::NeedsUser(_)));
    assert!(matches!(outcome("xcode-config"), StepOutcome::Blocked(_)));
    assert!(matches!(outcome("flutter-ios"), StepOutcome::Blocked(_)));
    assert!(!report.complete());
    assert_eq!(mock.call_count("ssh", &[]), 7);
    // Scripts go through stdin, not the command line.
    let call = mock
        .calls()
        .into_iter()
        .find(|c| c.program == "ssh")
        .unwrap();
    assert_eq!(call.args.last().unwrap(), "/bin/bash -s");
    assert!(call.stdin.unwrap().contains("xcode-select -p"));
}

#[tokio::test]
async fn provision_aborts_when_ssh_fails() {
    let mock = MockCommandRunner::new().shared();
    mock.on_fail("ssh", &[], 255, "Connection closed");
    let err = engine(mock)
        .provision_guest(CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(err, VmError::Ssh(_)), "{err}");
}

#[tokio::test]
async fn authorize_reports_wrong_password() {
    let dir = tempfile::tempdir().unwrap();
    let key = winios_vm_engine::SshKeyPair {
        private_key: dir.path().join("winios_ed25519"),
        public_key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGq2y0d winios-studio".into(),
    };
    let mock = MockCommandRunner::new().shared();
    mock.on_fail(
        "ssh",
        &[],
        255,
        "user@127.0.0.1: Permission denied (password).",
    );
    let err = engine(mock.clone())
        .authorize_guest("wrong", &key, true)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("rejected the password"), "{err}");
    let call = &mock.calls()[0];
    assert!(call.args.iter().all(|a| !a.contains("wrong")));
}

#[tokio::test]
async fn ensure_key_generates_once() {
    let dir = tempfile::tempdir().unwrap();
    let pub_line = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGq2y0d winios-studio";
    std::fs::write(
        dir.path().join("winios_ed25519.pub"),
        format!("{pub_line}\n"),
    )
    .unwrap();
    // Private key missing → ssh-keygen runs (mocked; .pub already written above).
    let mock = MockCommandRunner::new().shared();
    mock.on("ssh-keygen", &["-t", "ed25519"], CommandOutput::ok(""));
    let key = engine(mock.clone())
        .ensure_ssh_key(dir.path())
        .await
        .unwrap();
    assert_eq!(key.public_key, pub_line);
    assert!(mock.was_called("ssh-keygen", &["-t", "ed25519"]));
    assert!(dir.path().join("askpass.cmd").exists());

    std::fs::write(dir.path().join("winios_ed25519"), "PRIVATE").unwrap();
    let mock = MockCommandRunner::new().shared();
    engine(mock.clone())
        .ensure_ssh_key(dir.path())
        .await
        .unwrap();
    assert!(!mock.was_called("ssh-keygen", &[]));
}
