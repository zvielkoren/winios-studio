#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Config round-trip, partial files, validation and the ConfigManager.

use winios_core::{AppConfig, ConfigManager, CoreError, SigningMode, VideoBackend};

#[test]
fn toml_round_trip() {
    let mut cfg = AppConfig::default();
    cfg.vm.cpus = 6;
    cfg.signing.mode = SigningMode::AppleDeveloper;
    cfg.signing.team_id = Some("ABCDE12345".into());
    cfg.mirror.backend = VideoBackend::QuickTimeUsb;
    cfg.build.extra_args = vec!["--verbose".into()];
    cfg.general.bin_dir = Some(r"C:\tools".into());
    let text = cfg.to_toml_string().unwrap();
    assert!(text.contains("[vm]"));
    assert!(text.contains("ramGb = 8"), "{text}");
    assert_eq!(AppConfig::from_toml_str(&text).unwrap(), cfg);
}

#[test]
fn partial_file_uses_defaults() {
    let cfg = AppConfig::from_toml_str("[vm]\ncpus = 2\n\n[mirror]\nbackend = \"wdaScreenshot\"\n")
        .unwrap();
    let d = AppConfig::default();
    assert_eq!(cfg.vm.cpus, 2);
    assert_eq!(cfg.vm.ram_gb, d.vm.ram_gb);
    assert_eq!(cfg.mirror.backend, VideoBackend::WdaScreenshot);
    assert_eq!(cfg.mirror.wda_url, d.mirror.wda_url);
    assert_eq!(cfg.general, d.general);
    assert_eq!(cfg.version, d.version);
    assert_eq!(AppConfig::from_toml_str("").unwrap(), d);
}

#[test]
fn bad_toml_is_an_error() {
    assert!(AppConfig::from_toml_str("[vm\ncpus = 1").is_err());
    assert!(AppConfig::from_toml_str("[vm]\ncpus = \"four\"").is_err());
}

#[test]
fn default_config_has_no_errors() {
    let issues = AppConfig::default().validate();
    assert!(!AppConfig::has_errors(&issues), "{issues:?}");
}

fn has_error(cfg: &AppConfig, field: &str) -> bool {
    cfg.validate()
        .iter()
        .any(|i| i.is_error() && i.field == field)
}

#[test]
fn validation_bounds() {
    let mut c = AppConfig::default();
    c.vm.cpus = 0;
    c.vm.ram_gb = 1;
    c.vm.disk_gb = 10;
    c.vm.ssh_port = 0;
    c.mirror.video_port = 0;
    c.mirror.target_fps = 1000;
    c.usb.poll_interval_ms = 10;
    c.telemetry.max_buffered_entries = 1;
    c.telemetry.default_threshold_db = 12.0;
    for f in [
        "vm.cpus",
        "vm.ramGb",
        "vm.diskGb",
        "vm.sshPort",
        "mirror.videoPort",
        "mirror.targetFps",
        "usb.pollIntervalMs",
        "telemetry.maxBufferedEntries",
        "telemetry.defaultThresholdDb",
    ] {
        assert!(has_error(&c, f), "expected error for {f}");
    }
    c.telemetry.default_threshold_db = f32::NAN;
    assert!(has_error(&c, "telemetry.defaultThresholdDb"));
}

#[test]
fn validation_names_and_urls() {
    let mut c = AppConfig::default();
    c.vm.container_name = " ".into();
    c.vm.ssh_user = String::new();
    c.general.wsl_distro = String::new();
    c.vm.shared_guest_dir = "relative/dir".into();
    c.mirror.wda_url = "ftp://x".into();
    c.build.export_method = "whatever".into();
    c.usb.apple_vendor_id = "apple".into();
    c.signing.certificate_password_env = Some("my password".into());
    c.signing.team_id = Some("short".into());
    c.signing.bundle_id_override = Some("nodots".into());
    for f in [
        "vm.containerName",
        "vm.sshUser",
        "general.wslDistro",
        "vm.sharedGuestDir",
        "mirror.wdaUrl",
        "build.exportMethod",
        "usb.appleVendorId",
        "signing.certificatePasswordEnv",
        "signing.teamId",
        "signing.bundleIdOverride",
    ] {
        assert!(has_error(&c, f), "expected error for {f}");
    }
    c.mirror.wda_url = "not a url".into();
    assert!(has_error(&c, "mirror.wdaUrl"));
    c.mirror.wda_url = "http://".into();
    assert!(has_error(&c, "mirror.wdaUrl"));
}

#[test]
fn validation_port_conflicts_and_warnings() {
    let mut c = AppConfig::default();
    c.mirror.video_port = c.vm.ssh_port;
    assert!(has_error(&c, "mirror.videoPort"));
    c.mirror.backend = VideoBackend::UxPlay;
    c.mirror.video_port = 8100; // same as default wdaUrl port
    assert!(has_error(&c, "mirror.videoPort"));
    // Screenshot backends never open the video port.
    c.mirror.backend = VideoBackend::UsbScreenshot;
    assert!(!has_error(&c, "mirror.videoPort"));

    let mut c = AppConfig::default();
    c.vm.ram_gb = 4;
    c.vm.macos_version = "atlantis".into();
    c.version = 99;
    let issues = c.validate();
    assert!(!AppConfig::has_errors(&issues), "{issues:?}");
    for f in ["vm.ramGb", "vm.macosVersion", "version"] {
        assert!(
            issues.iter().any(|i| i.field == f && !i.is_error()),
            "warning for {f}"
        );
    }
    let json = serde_json::to_value(&issues[0]).unwrap();
    assert!(json.get("severity").is_some() && json.get("field").is_some());
}

#[test]
fn manager_load_or_init_writes_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested").join("config.toml");
    let mgr = ConfigManager::load_or_init_at(&path).unwrap();
    assert!(path.exists());
    assert_eq!(mgr.get(), AppConfig::default());
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        AppConfig::from_toml_str(&text).unwrap(),
        AppConfig::default()
    );

    // Second run loads the existing file and keeps user edits.
    mgr.update(|c| c.vm.cpus = 3).unwrap();
    let again = ConfigManager::load_or_init_at(&path).unwrap();
    assert_eq!(again.get().vm.cpus, 3);
    // No temp files left behind.
    let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty());
}

#[test]
fn manager_load_from_missing_does_not_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mgr = ConfigManager::load_from(&path).unwrap();
    assert!(!path.exists());
    assert_eq!(mgr.get(), AppConfig::default());
    mgr.save().unwrap();
    assert!(path.exists());
}

#[test]
fn manager_reports_parse_errors_with_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[vm]\ncpus = \"x\"\n").unwrap();
    match ConfigManager::load_from(&path) {
        Err(CoreError::Config { path: p, .. }) => assert_eq!(p, path),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn manager_tolerates_bom_and_reload() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "\u{feff}[vm]\ncpus = 5\n").unwrap();
    let mgr = ConfigManager::load_from(&path).unwrap();
    assert_eq!(mgr.get().vm.cpus, 5);
    std::fs::write(&path, "[vm]\ncpus = 7\n").unwrap();
    assert_eq!(mgr.reload().unwrap().vm.cpus, 7);
    assert_eq!(mgr.get().vm.cpus, 7);
}

#[test]
fn manager_concurrent_updates_are_not_lost() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = ConfigManager::load_or_init_at(dir.path().join("config.toml")).unwrap();
    mgr.update(|c| c.build.extra_args.clear()).unwrap();
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let m = mgr.clone();
            std::thread::spawn(move || {
                m.update(|c| c.build.extra_args.push(i.to_string()))
                    .unwrap()
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(mgr.get().build.extra_args.len(), 8);
    let on_disk = ConfigManager::load_from(mgr.path()).unwrap();
    assert_eq!(on_disk.get().build.extra_args.len(), 8);
}

#[test]
fn default_backend_needs_no_extra_install() {
    assert_eq!(
        AppConfig::default().mirror.backend,
        VideoBackend::UsbScreenshot
    );
    let cfg = AppConfig::from_toml_str("[mirror]\nbackend = \"usbScreenshot\"\n").unwrap();
    assert_eq!(cfg.mirror.backend, VideoBackend::UsbScreenshot);
}

#[test]
fn new_configs_use_a_remote_mac_old_ones_keep_the_local_vm() {
    use winios_core::VmMode;
    let fresh = AppConfig::default();
    assert_eq!(fresh.vm.mode(), VmMode::Remote);
    assert!(
        fresh.vm.remote_host_missing(),
        "loopback default is not a remote Mac"
    );
    let text = fresh.to_toml_string().unwrap();
    assert!(text.contains("mode = \"remote\""), "{text}");
    assert_eq!(
        AppConfig::from_toml_str(&text).unwrap().vm.mode(),
        VmMode::Remote
    );

    // A config saved by 1.0.5 has a [vm] section without `mode`.
    let old = AppConfig::from_toml_str("[vm]\nsshHost = \"127.0.0.1\"\nsshPort = 50922\n").unwrap();
    assert_eq!(old.vm.mode, None);
    assert_eq!(old.vm.mode(), VmMode::Local);
    assert!(!old.vm.remote_host_missing());
    let resaved = AppConfig::from_toml_str(&old.to_toml_string().unwrap()).unwrap();
    assert_eq!(
        resaved.vm.mode, None,
        "saving must not flip an old setup to remote"
    );

    let remote = AppConfig::from_toml_str(
        "[vm]\nmode = \"remote\"\nsshHost = \"mac.example.net\"\nsshPort = 22022\nsharedHostDir = 'C:\\src'\n",
    )
    .unwrap();
    assert!(remote.vm.is_remote());
    assert!(!remote.vm.remote_host_missing());
    assert!(
        remote.vm.active_shared_host_dir().is_none(),
        "9p only works locally"
    );
}

#[test]
fn cloudflare_tunnel_adds_a_proxy_command_for_remote_macs_only() {
    let cfg = AppConfig::from_toml_str(
        "[vm]\nmode = \"remote\"\nsshHost = \"mac-ssh.example.com\"\nsshPort = 22\nsshTransport = \"cloudflareTunnel\"\n",
    )
    .unwrap();
    assert!(cfg.vm.uses_cloudflare_tunnel());
    assert_eq!(
        cfg.vm.ssh_transport_options(),
        ["-o", "ProxyCommand=cloudflared access ssh --hostname %h"]
    );

    let mut local = cfg.vm.clone();
    local.mode = Some(winios_core::VmMode::Local);
    assert!(
        local.ssh_transport_options().is_empty(),
        "the local VM is always direct"
    );

    let direct = AppConfig::default();
    assert_eq!(direct.vm.ssh_transport, winios_core::SshTransport::Direct);
    assert!(direct.vm.ssh_transport_options().is_empty());
}
