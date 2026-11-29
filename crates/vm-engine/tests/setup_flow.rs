#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! End-to-end `VmEngine::setup` with a mocked docker CLI and a wiremock recovery server.

use std::time::Duration;

use winios_core::process::mock::MockCommandRunner;
use winios_core::{AppEvent, CommandOutput, EventBus, VmConfig, VmPhase};
use winios_vm_engine::recovery::{build_chunklist, find_release, RecoveryClient};
use winios_vm_engine::{components, BootPolicy, KvmCheck, SetupOptions, VmEngine, VmError};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const PULL: &str = include_str!("fixtures/docker_pull.txt");
const MISSING: &str = include_str!("fixtures/inspect_missing.stderr");

async fn recovery_server(data: &[u8]) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(ResponseTemplate::new(200).insert_header("Set-Cookie", "session=S1; Path=/"))
        .mount(&server)
        .await;
    let body = format!(
        "AP: 1\nAU: {b}/img/BaseSystem.dmg\nAT: t1\nCU: {b}/img/BaseSystem.chunklist\nCT: t2\n",
        b = server.uri()
    );
    Mock::given(method("POST"))
        .and(path("/InstallationPayload/RecoveryImage"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/img/BaseSystem.dmg"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(data.to_vec()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/img/BaseSystem.chunklist"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(build_chunklist(data, 4096)))
        .mount(&server)
        .await;
    server
}

fn base_mock() -> std::sync::Arc<MockCommandRunner> {
    let mock = MockCommandRunner::new().shared();
    mock.on("docker", &["version"], CommandOutput::ok("27.3.1\n"));
    mock.on(
        "docker",
        &["run", "--rm", "--device", "/dev/kvm"],
        CommandOutput::ok(""),
    );
    mock.on(
        "docker",
        &["run", "--rm", "--user", "root"],
        CommandOutput::ok(""),
    );
    mock.on_stream("docker", &["pull"], PULL.lines().collect());
    mock.on("docker", &["inspect"], CommandOutput::failed(1, MISSING));
    mock.on("docker", &["create"], CommandOutput::ok("3f2a9b1c0d4e\n"));
    mock
}

#[tokio::test]
async fn setup_pulls_fetches_and_creates() {
    let data: Vec<u8> = (0..12_345u32).map(|i| (i % 199) as u8).collect();
    let server = recovery_server(&data).await;
    let mock = base_mock();
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let engine = VmEngine::new(
        mock.clone(),
        VmConfig {
            mode: Some(winios_core::VmMode::Local),
            ..VmConfig::default()
        },
        bus,
    )
    .with_boot_policy(BootPolicy::immediate(Duration::from_millis(10)))
    .with_recovery_client(RecoveryClient::with_base_url(server.uri()).unwrap());
    let cache = tempfile::tempdir().unwrap();

    engine
        .setup(SetupOptions {
            force_redownload: false,
            cache_dir: Some(cache.path().to_path_buf()),
        })
        .await
        .unwrap();

    let release = find_release("sonoma").unwrap();
    let dmg = cache.path().join(release.shortname).join("BaseSystem.dmg");
    assert_eq!(std::fs::read(dmg).unwrap(), data);

    assert!(mock.was_called("docker", &["pull", "sickcodes/docker-osx:latest"]));
    let create = mock
        .calls()
        .into_iter()
        .find(|c| c.args.first().map(String::as_str) == Some("create"))
        .unwrap();
    assert!(create
        .args
        .iter()
        .any(|a| a.ends_with(":/winios/recovery:ro")));
    assert!(create.args.contains(&"--device".to_string()));
    assert!(create.args.contains(&"SHORTNAME=sonoma".to_string()));
    assert!(create
        .args
        .contains(&"winios-macos-disk:/winios/disk".to_string()));

    // The disk volume is prepared (sized disk + converted recovery) before create.
    let calls = mock.calls();
    let prepare_idx = calls
        .iter()
        .position(|c| {
            c.args
                .starts_with(&["run".into(), "--rm".into(), "--user".into()])
        })
        .expect("disk volume prepared");
    let create_idx = calls
        .iter()
        .position(|c| c.args.first().map(String::as_str) == Some("create"))
        .unwrap();
    assert!(prepare_idx < create_idx);
    let prepare = &calls[prepare_idx].args;
    assert!(prepare.iter().any(|a| a.ends_with(":/winios/recovery:ro")));
    assert!(prepare
        .last()
        .unwrap()
        .contains("qemu-img create -f qcow2 mac_hdd_ng.img 128G"));

    let mut phases = Vec::new();
    let mut image_percents = Vec::new();
    let mut done_components = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        match ev {
            AppEvent::VmState(s) => phases.push(s.phase),
            AppEvent::InstallProgress(p) => {
                if p.component == components::IMAGE {
                    image_percents.extend(p.percent);
                }
                if p.done {
                    done_components.push(p.component);
                }
            }
            _ => {}
        }
    }
    assert_eq!(phases.first(), Some(&VmPhase::Downloading));
    assert_eq!(phases.last(), Some(&VmPhase::Stopped));
    assert!(!phases.contains(&VmPhase::Error));
    assert_eq!(image_percents.last(), Some(&100.0));
    assert_eq!(
        done_components,
        [
            components::IMAGE,
            components::RECOVERY,
            components::CONTAINER
        ]
    );
}

#[tokio::test]
async fn setup_fails_without_kvm() {
    let mock = MockCommandRunner::new().shared();
    mock.on("docker", &["version"], CommandOutput::ok("27.3.1\n"));
    mock.on(
        "docker",
        &["run"],
        CommandOutput::failed(125, "error gathering device information while adding custom device \"/dev/kvm\": no such file or directory"),
    );
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let engine = VmEngine::new(
        mock.clone(),
        VmConfig {
            mode: Some(winios_core::VmMode::Local),
            ..VmConfig::default()
        },
        bus,
    );
    let err = engine.setup(SetupOptions::default()).await.unwrap_err();
    assert!(
        matches!(err, VmError::KvmUnavailable(ref m) if m.contains("/dev/kvm")),
        "{err:?}"
    );
    assert!(!mock.was_called("docker", &["pull"]));
    let mut last = None;
    while let Ok(ev) = rx.try_recv() {
        if let AppEvent::VmState(s) = ev {
            last = Some(s.phase);
        }
    }
    assert_eq!(last, Some(VmPhase::Error));
}

#[tokio::test]
async fn setup_wsl_kvm_check_and_docker_down() {
    let mock = MockCommandRunner::new().shared();
    mock.on(
        "docker",
        &["version"],
        CommandOutput::failed(1, "error during connect: docker daemon is not running"),
    );
    let engine = VmEngine::new(
        mock,
        VmConfig {
            mode: Some(winios_core::VmMode::Local),
            ..VmConfig::default()
        },
        EventBus::default(),
    )
    .with_kvm_check(KvmCheck::WslDevice);
    assert!(matches!(
        engine.setup(SetupOptions::default()).await,
        Err(VmError::DockerUnavailable(_))
    ));

    let mock = MockCommandRunner::new().shared();
    mock.on(
        "wsl",
        &["--", "test", "-e", "/dev/kvm"],
        CommandOutput::failed(1, ""),
    );
    let engine = VmEngine::new(
        mock,
        VmConfig {
            mode: Some(winios_core::VmMode::Local),
            ..VmConfig::default()
        },
        EventBus::default(),
    )
    .with_kvm_check(KvmCheck::WslDevice);
    assert!(matches!(
        engine.check_kvm().await,
        Err(VmError::KvmUnavailable(_))
    ));
}
