#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Remote Mac mode (e.g. a macOS VM on Proxmox): SSH only, never Docker.

use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use winios_core::process::mock::MockCommandRunner;
use winios_core::{CommandOutput, EventBus, VmConfig, VmMode, VmPhase};
use winios_vm_engine::{BootPolicy, SetupOptions, SshKeyPair, VmEngine, VmError};

fn remote(host: &str) -> VmConfig {
    VmConfig {
        mode: Some(VmMode::Remote),
        ssh_host: host.into(),
        ssh_port: 22022,
        ..VmConfig::default()
    }
}

fn engine(mock: Arc<MockCommandRunner>, cfg: VmConfig) -> VmEngine {
    VmEngine::new(mock, cfg, EventBus::default())
        .with_boot_policy(BootPolicy::immediate(Duration::from_millis(50)))
}

fn docker_used(mock: &MockCommandRunner) -> bool {
    mock.calls().iter().any(|c| c.program == "docker")
}

#[tokio::test]
async fn status_reflects_ssh_reachability_without_docker() {
    let mock = MockCommandRunner::new().shared();
    mock.on("ssh", &[], CommandOutput::ok(""));
    let state = engine(mock.clone(), remote("mac.example.net"))
        .status()
        .await
        .unwrap();
    assert_eq!(state.phase, VmPhase::Running);

    let down = MockCommandRunner::new().shared();
    down.on_fail(
        "ssh",
        &[],
        255,
        "connect to host mac.example.net port 22022: Connection timed out",
    );
    let state = engine(down.clone(), remote("mac.example.net"))
        .status()
        .await
        .unwrap();
    assert_eq!(state.phase, VmPhase::Stopped);
    assert!(state.message.unwrap().contains("mac.example.net:22022"));

    assert!(!docker_used(&mock) && !docker_used(&down));
}

#[tokio::test]
async fn missing_address_asks_for_it() {
    let mock = MockCommandRunner::new().shared();
    let e = engine(mock.clone(), remote("127.0.0.1"));
    let state = e.status().await.unwrap();
    assert_eq!(state.phase, VmPhase::NotInstalled);
    assert!(state.message.unwrap().contains("Settings"));
    assert!(matches!(e.start().await, Err(VmError::RemoteMac(_))));
    assert!(
        mock.calls().is_empty(),
        "nothing is probed without an address"
    );
}

#[tokio::test]
async fn setup_start_stop_never_touch_docker() {
    let mock = MockCommandRunner::new().shared();
    mock.on("ssh", &[], CommandOutput::ok(""));
    let e = engine(mock.clone(), remote("10.0.0.20"));
    e.setup(SetupOptions::default()).await.unwrap();
    e.start().await.unwrap();
    let err = e.stop().await.unwrap_err();
    assert!(matches!(err, VmError::RemoteMac(_)));
    assert!(err.to_string().contains("Proxmox"), "{err}");
    assert!(matches!(e.telemetry().await, Err(VmError::RemoteMac(_))));
    assert!(matches!(
        e.recreate_container(CancellationToken::new()).await,
        Err(VmError::RemoteMac(_))
    ));
    assert_eq!(e.console_published().await.unwrap(), None);
    assert!(!docker_used(&mock));
}

#[tokio::test]
async fn changed_host_key_is_not_trusted_automatically() {
    let mock = MockCommandRunner::new().shared();
    mock.on(
        "ssh",
        &[],
        CommandOutput::failed(255, "WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!"),
    );
    mock.on("ssh-keygen", &["-R"], CommandOutput::ok(""));
    let err = engine(mock.clone(), remote("mac.example.net"))
        .guest_ssh_status()
        .await
        .unwrap_err();
    assert!(err.to_string().contains("intercepting"), "{err}");
    assert!(!mock.calls().iter().any(|c| c.program == "ssh-keygen"));
}

#[tokio::test]
async fn authorizing_a_remote_mac_turns_off_password_login() {
    let dir = tempfile::tempdir().unwrap();
    let key = SshKeyPair {
        private_key: dir.path().join("winios_ed25519"),
        public_key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGq2y0d winios-studio".into(),
    };
    let mock = MockCommandRunner::new().shared();
    mock.on("ssh", &[], CommandOutput::ok(""));
    engine(mock.clone(), remote("mac.example.net"))
        .authorize_guest("secret", &key, false)
        .await
        .unwrap();
    let ssh: Vec<_> = mock
        .calls()
        .into_iter()
        .filter(|c| c.program == "ssh")
        .collect();
    let last = ssh.last().unwrap();
    let command = last.args.last().unwrap();
    assert!(command.contains("PasswordAuthentication no"), "{command}");
    assert!(command.contains("/etc/ssh/sshd_config.d/000-winios.conf"));
    assert!(
        last.args.iter().all(|a| !a.contains("secret")),
        "password never in argv"
    );

    // The local VM keeps password login (it is only reachable from this PC).
    let local = MockCommandRunner::new().shared();
    local.on("ssh", &[], CommandOutput::ok(""));
    let cfg = VmConfig {
        mode: Some(VmMode::Local),
        ..VmConfig::default()
    };
    engine(local.clone(), cfg)
        .authorize_guest("secret", &key, false)
        .await
        .unwrap();
    assert!(!local.calls().iter().any(|c| c
        .args
        .iter()
        .any(|a| a.contains("PasswordAuthentication no"))));
}

#[tokio::test]
async fn cloudflare_tunnel_is_used_for_every_ssh_call() {
    let mock = MockCommandRunner::new().shared();
    mock.on("ssh", &[], CommandOutput::ok(""));
    let cfg = VmConfig {
        ssh_port: 22,
        ssh_transport: winios_core::SshTransport::CloudflareTunnel,
        ..remote("mac-ssh.example.com")
    };
    let e = engine(mock.clone(), cfg);
    assert_eq!(e.status().await.unwrap().phase, VmPhase::Running);
    e.exec("true").await.unwrap();
    let calls: Vec<_> = mock
        .calls()
        .into_iter()
        .filter(|c| c.program == "ssh")
        .collect();
    assert!(calls.len() >= 2);
    for c in calls {
        assert!(
            c.args
                .windows(2)
                .any(|w| w == ["-o", "ProxyCommand=cloudflared access ssh --hostname %h"]),
            "{:?}",
            c.args
        );
        assert!(c.args.contains(&"user@mac-ssh.example.com".to_string()));
    }
}
