#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! `Installer` tests: winget / wsl via `MockCommandRunner`, downloads via `wiremock`.

use std::io::{Cursor, Write};
use std::path::PathBuf;
use std::sync::Arc;

use winios_bootstrap::checks::ids;
use winios_bootstrap::manifest::{self, DownloadAsset};
use winios_bootstrap::{
    winget_codes, InstallAction, Installer, IS_ELEVATED_SCRIPT, WSL_INSTALL_COMMAND,
};
use winios_core::process::mock::MockCommandRunner;
use winios_core::{AppEvent, CheckStatus, CommandOutput, DoctorCheck, EventBus, InstallProgress};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn failing(id: &str, auto_fixable: bool) -> DoctorCheck {
    DoctorCheck {
        id: id.into(),
        name: id.into(),
        status: CheckStatus::Fail,
        detail: "missing".into(),
        fix_hint: None,
        auto_fixable,
    }
}

fn elevated(m: &MockCommandRunner, yes: bool) {
    m.on(
        "powershell",
        &[
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            IS_ELEVATED_SCRIPT,
        ],
        CommandOutput::ok(if yes { "True\r\n" } else { "False\r\n" }),
    );
}

fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut w = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default();
        for (name, data) in entries {
            w.start_file(*name, opts).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap();
    }
    buf.into_inner()
}

fn drain(rx: &mut tokio::sync::broadcast::Receiver<AppEvent>) -> Vec<InstallProgress> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let AppEvent::InstallProgress(p) = ev {
            out.push(p);
        }
    }
    out
}

#[test]
fn plan_orders_dedupes_and_skips_non_fixable() {
    let inst = Installer::new(
        Arc::new(MockCommandRunner::new()),
        PathBuf::from("bin"),
        None,
    );
    let mut passing = failing(ids::DOCKER, true);
    passing.status = CheckStatus::Pass;
    let checks = vec![
        failing(ids::ZSIGN, true),
        failing(ids::USBIPD, true),
        failing(ids::WINDOWS_FEATURES, true),
        failing(ids::WSL2, true),
        failing(ids::WSL_KVM, false),
        passing,
        failing("mystery", true),
    ];
    let plan = inst.plan(&checks);
    assert_eq!(plan.len(), 4, "{plan:?}");
    assert_eq!(
        plan[0],
        InstallAction::EnableWsl {
            check_ids: vec![ids::WINDOWS_FEATURES.into(), ids::WSL2.into()]
        }
    );
    assert!(
        matches!(&plan[1], InstallAction::Winget { package, .. } if package.id == "dorssel.usbipd-win")
    );
    assert!(
        matches!(&plan[2], InstallAction::Download { asset, .. } if asset.component == "zsign")
    );
    assert_eq!(
        plan[3],
        InstallAction::Unsupported {
            check_id: "mystery".into()
        }
    );
    assert_eq!(plan[0].describe(), WSL_INSTALL_COMMAND);
}

#[tokio::test]
async fn nothing_to_do_returns_empty() {
    let m = Arc::new(MockCommandRunner::new());
    let inst = Installer::new(m.clone(), PathBuf::from("bin"), None);
    let out = inst
        .install_missing(&[failing(ids::WSL_KVM, false)])
        .await
        .unwrap();
    assert!(out.is_empty());
    assert!(m.calls().is_empty());
}

#[tokio::test]
async fn winget_installs_with_agreement_flags() {
    let m = MockCommandRunner::new();
    m.on(
        "winget",
        &["install", "--id", "dorssel.usbipd-win"],
        CommandOutput::ok("Successfully installed"),
    );
    m.on(
        "winget",
        &["install", "--id", "Docker.DockerDesktop"],
        CommandOutput::ok("Successfully installed"),
    );
    let m = Arc::new(m);
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let inst = Installer::new(m.clone(), PathBuf::from("bin"), Some(bus));
    let out = inst
        .install_missing(&[failing(ids::USBIPD, true), failing(ids::DOCKER, true)])
        .await
        .unwrap();
    assert_eq!(out.len(), 2);
    assert!(out.iter().all(|o| o.installed));
    let usb = out.iter().find(|o| o.check_id == ids::USBIPD).unwrap();
    assert!(!usb.reboot_required);
    let docker = out.iter().find(|o| o.check_id == ids::DOCKER).unwrap();
    assert!(docker.reboot_required);

    let call = m
        .calls()
        .into_iter()
        .find(|c| c.program == "winget")
        .unwrap();
    assert_eq!(
        call.args,
        vec![
            "install",
            "--id",
            "dorssel.usbipd-win",
            "-e",
            "--accept-source-agreements",
            "--accept-package-agreements",
            "--silent"
        ]
    );
    let events = drain(&mut rx);
    assert!(events.iter().any(|e| e.component == "usbipd-win" && e.done));
    assert!(events
        .iter()
        .any(|e| e.component == "Docker Desktop" && !e.done));
}

#[tokio::test]
async fn winget_already_installed_falls_back_to_upgrade() {
    let m = MockCommandRunner::new();
    m.on(
        "winget",
        &["install"],
        CommandOutput {
            code: Some(winget_codes::PACKAGE_ALREADY_INSTALLED),
            stdout: "Found an existing package already installed.".into(),
            stderr: String::new(),
        },
    );
    m.on(
        "winget",
        &["upgrade"],
        CommandOutput::ok("Successfully installed"),
    );
    let m = Arc::new(m);
    let inst = Installer::new(m.clone(), PathBuf::from("bin"), None);
    let out = inst
        .install_missing(&[failing(ids::USBIPD, true)])
        .await
        .unwrap();
    assert!(out[0].installed, "{out:?}");
    assert!(m.was_called("winget", &["upgrade", "--id", "dorssel.usbipd-win", "-e"]));
}

#[tokio::test]
async fn winget_failures_and_missing_winget() {
    let m = MockCommandRunner::new();
    m.on(
        "winget",
        &["install"],
        CommandOutput {
            code: Some(0x8A15_0014_u32 as i32),
            stdout: "No package found matching input criteria.\r\n".into(),
            stderr: String::new(),
        },
    );
    let inst = Installer::new(Arc::new(m), PathBuf::from("bin"), None);
    let out = inst
        .install_missing(&[failing(ids::USBIPD, true)])
        .await
        .unwrap();
    assert!(!out[0].installed);
    assert!(out[0].message.contains("0x8A150014"), "{}", out[0].message);
    assert!(out[0].message.contains("No package found"));

    let inst = Installer::new(
        Arc::new(MockCommandRunner::new()),
        PathBuf::from("bin"),
        None,
    );
    let out = inst
        .install_missing(&[failing(ids::DOCKER, true)])
        .await
        .unwrap();
    assert!(!out[0].installed);
    assert!(out[0].message.contains("App Installer"));
}

#[tokio::test]
async fn winget_reboot_code_is_success_with_reboot() {
    let m = MockCommandRunner::new();
    m.on(
        "winget",
        &["install"],
        CommandOutput::failed(winget_codes::REBOOT_REQUIRED_TO_FINISH, ""),
    );
    let inst = Installer::new(Arc::new(m), PathBuf::from("bin"), None);
    let out = inst
        .install_missing(&[failing(ids::USBIPD, true)])
        .await
        .unwrap();
    assert!(out[0].installed);
    assert!(out[0].reboot_required);
}

#[tokio::test]
async fn wsl_install_requires_elevation_and_never_escalates() {
    let m = MockCommandRunner::new();
    elevated(&m, false);
    m.on("wsl", &["--install"], CommandOutput::ok(""));
    let m = Arc::new(m);
    let inst = Installer::new(m.clone(), PathBuf::from("bin"), None);
    let out = inst
        .install_missing(&[
            failing(ids::WSL2, true),
            failing(ids::WINDOWS_FEATURES, true),
        ])
        .await
        .unwrap();
    assert_eq!(out.len(), 2);
    for o in &out {
        assert!(!o.installed);
        assert!(!o.reboot_required);
        assert_eq!(
            o.message,
            "run as administrator: wsl --install --no-distribution"
        );
    }
    assert!(!m.was_called("wsl", &["--install"]));
}

#[tokio::test]
async fn wsl_install_when_elevated_needs_reboot() {
    let m = MockCommandRunner::new();
    elevated(&m, true);
    m.on(
        "wsl",
        &["--install", "--no-distribution"],
        CommandOutput::ok("The requested operation is successful."),
    );
    let m = Arc::new(m);
    let inst = Installer::new(m.clone(), PathBuf::from("bin"), None);
    let out = inst
        .install_missing(&[failing(ids::WSL2, true)])
        .await
        .unwrap();
    assert!(out[0].installed);
    assert!(out[0].reboot_required);
    assert!(m.was_called("wsl", &["--install", "--no-distribution"]));
}

#[tokio::test]
async fn libimobiledevice_download_extracts_into_bin_dir_with_progress() {
    let server = MockServer::start().await;
    let asset = manifest::download_for(ids::LIBIMOBILEDEVICE).unwrap();
    let zip_bytes = make_zip(&[
        ("libimobiledevice/idevice_id.exe", b"MZ1"),
        ("libimobiledevice/ideviceinfo.exe", b"MZ2"),
        ("libimobiledevice/ideviceinstaller.exe", b"MZ3"),
        ("libimobiledevice/idevicesyslog.exe", b"MZ4"),
        ("libimobiledevice/libimobiledevice.dll", b"DLL"),
    ]);
    Mock::given(method("GET"))
        .and(path(asset.path))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(zip_bytes))
        .expect(1)
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let inst = Installer::new(Arc::new(MockCommandRunner::new()), bin.clone(), Some(bus))
        .with_download_base(server.uri());
    let out = inst
        .install_missing(&[failing(ids::LIBIMOBILEDEVICE, true)])
        .await
        .unwrap();
    assert!(out[0].installed, "{out:?}");
    assert_eq!(
        std::fs::read(bin.join("idevicesyslog.exe")).unwrap(),
        b"MZ4"
    );
    assert!(bin.join("libimobiledevice.dll").exists());
    // Staging archive is cleaned up.
    let staging: Vec<_> = std::fs::read_dir(bin.join(".downloads")).unwrap().collect();
    assert!(staging.is_empty());

    let events = drain(&mut rx);
    assert!(events.iter().all(|e| e.component == "libimobiledevice"));
    let last = events.last().unwrap();
    assert!(last.done);
    assert_eq!(last.percent, Some(100.0));
    assert!(events.iter().any(|e| e.percent == Some(90.0) && !e.done));
    // Percent is monotonic.
    let pcts: Vec<f32> = events.iter().filter_map(|e| e.percent).collect();
    assert!(pcts.windows(2).all(|w| w[0] <= w[1]), "{pcts:?}");
}

#[tokio::test]
async fn zsign_checksum_mismatch_is_reported_not_installed() {
    let server = MockServer::start().await;
    let asset = manifest::download_for(ids::ZSIGN).unwrap();
    assert!(asset.sha256.is_some());
    Mock::given(method("GET"))
        .and(path(asset.path))
        .respond_with(
            ResponseTemplate::new(200).set_body_bytes(make_zip(&[("zsign.exe", b"tampered")])),
        )
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let inst = Installer::new(
        Arc::new(MockCommandRunner::new()),
        dir.path().to_path_buf(),
        None,
    )
    .with_download_base(server.uri());
    let out = inst
        .install_missing(&[failing(ids::ZSIGN, true)])
        .await
        .unwrap();
    assert!(!out[0].installed);
    assert!(
        out[0].message.contains("checksum mismatch"),
        "{}",
        out[0].message
    );
    assert!(!dir.path().join("zsign.exe").exists());
}

#[tokio::test]
async fn custom_manifest_with_matching_checksum_and_missing_binaries() {
    use sha2::{Digest, Sha256};
    let server = MockServer::start().await;
    let body = make_zip(&[("tool.exe", b"MZ")]);
    let sha: &'static str = Box::leak(hex::encode(Sha256::digest(&body)).into_boxed_str());
    Mock::given(method("GET"))
        .and(path("/dl/tool.zip"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let assets = vec![
        DownloadAsset {
            check_id: "tool-ok",
            component: "tool",
            version: "1.0",
            path: "/dl/tool.zip",
            sha256: Some(sha),
            provides: &["tool"],
        },
        DownloadAsset {
            check_id: "tool-missing",
            component: "tool2",
            version: "1.0",
            path: "/dl/tool.zip",
            sha256: Some(sha),
            provides: &["other"],
        },
        DownloadAsset {
            check_id: "tool-404",
            component: "tool3",
            version: "1.0",
            path: "/dl/absent.zip",
            sha256: None,
            provides: &[],
        },
    ];
    let inst = Installer::new(
        Arc::new(MockCommandRunner::new()),
        dir.path().to_path_buf(),
        None,
    )
    .with_download_base(format!("{}/", server.uri()))
    .with_downloads(assets);
    let out = inst
        .install_missing(&[
            failing("tool-ok", true),
            failing("tool-missing", true),
            failing("tool-404", true),
        ])
        .await
        .unwrap();
    assert!(out[0].installed, "{out:?}");
    assert!(!out[1].installed);
    assert!(out[1].message.contains("missing: other"));
    assert!(!out[2].installed);
    assert!(out[2].message.contains("404"), "{}", out[2].message);
}

#[test]
fn outcome_serializes_camel_case() {
    let o = winios_bootstrap::InstallOutcome {
        check_id: "wsl2".into(),
        installed: false,
        message: "m".into(),
        reboot_required: true,
    };
    let v = serde_json::to_value(o).unwrap();
    assert_eq!(v["checkId"], "wsl2");
    assert_eq!(v["rebootRequired"], true);
}
