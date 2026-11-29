#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Integration tests for `winios-signer`. All fixtures are synthetic; no real
//! certificates, devices, VMs or network are used.

use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{TimeZone, Utc};
use winios_core::process::mock::MockCommandRunner;
use winios_core::{
    AppEvent, CommandOutput, EventBus, SharedRunner, SigningConfig, SigningMode, VmConfig,
};
use winios_signer::*;

const PASSWORD: &str = "synthetic-p12-pass-42";
const DEV_UDID: &str = "00008030-001A2B3C4D5E6F70";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn xml_info_plist(bundle_id: &str) -> Vec<u8> {
    let mut d = plist::Dictionary::new();
    d.insert("CFBundleIdentifier".into(), bundle_id.into());
    d.insert("CFBundleName".into(), "Runner".into());
    let mut buf = Vec::new();
    plist::to_writer_xml(&mut buf, &plist::Value::Dictionary(d)).unwrap();
    buf
}

fn binary_info_plist(bundle_id: &str) -> Vec<u8> {
    let mut d = plist::Dictionary::new();
    d.insert("CFBundleIdentifier".into(), bundle_id.into());
    let mut buf = Vec::new();
    plist::to_writer_binary(&mut buf, &plist::Value::Dictionary(d)).unwrap();
    buf
}

/// Build an in-memory ipa containing `Payload/Runner.app/Info.plist` (plus a
/// nested framework plist that must be ignored).
fn make_ipa(info_plist: &[u8]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file(
        "Payload/Runner.app/Frameworks/Flutter.framework/Info.plist",
        opts,
    )
    .unwrap();
    zip.write_all(&xml_info_plist("io.flutter.flutter"))
        .unwrap();
    zip.start_file("Payload/Runner.app/Info.plist", opts)
        .unwrap();
    zip.write_all(info_plist).unwrap();
    zip.start_file("Payload/Runner.app/Runner", opts).unwrap();
    zip.write_all(b"\xcf\xfa\xed\xfe synthetic mach-o").unwrap();
    zip.finish().unwrap().into_inner()
}

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ipa: PathBuf,
    cert: PathBuf,
    profile: PathBuf,
}

fn setup(bundle_id: &str, profile_fixture: &str) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let ipa = root.join("Runner.ipa");
    std::fs::write(&ipa, make_ipa(&xml_info_plist(bundle_id))).unwrap();
    let cert = root.join("synthetic.p12");
    std::fs::write(&cert, b"SYNTHETIC-NOT-A-REAL-P12").unwrap();
    let profile = root.join("profile.mobileprovision");
    std::fs::copy(fixture(profile_fixture), &profile).unwrap();
    Env {
        _dir: dir,
        root,
        ipa,
        cert,
        profile,
    }
}

fn config(env: &Env, mode: SigningMode) -> SigningConfig {
    SigningConfig {
        mode,
        certificate_path: Some(env.cert.clone()),
        certificate_password_env: Some("WINIOS_P12_PASSWORD".into()),
        provisioning_profile: Some(env.profile.clone()),
        team_id: Some("TEAMID1234".into()),
        bundle_id_override: None,
    }
}

fn signer(mock: &Arc<MockCommandRunner>, cfg: SigningConfig, bus: &EventBus) -> Signer {
    let runner: SharedRunner = mock.clone();
    Signer::new(runner, cfg, VmConfig::default(), bus.clone())
        .with_env_source(EnvSource::from_pairs([("WINIOS_P12_PASSWORD", PASSWORD)]))
}

fn drain(rx: &mut tokio::sync::broadcast::Receiver<AppEvent>) -> Vec<AppEvent> {
    let mut v = Vec::new();
    while let Ok(e) = rx.try_recv() {
        v.push(e);
    }
    v
}

fn assert_no_password_in_events(events: &[AppEvent]) {
    for e in events {
        let json = serde_json::to_string(e).unwrap();
        assert!(!json.contains(PASSWORD), "password leaked in event: {json}");
    }
}

// ---------------------------------------------------------------------------
// profile parsing & validation
// ---------------------------------------------------------------------------

#[test]
fn parses_synthetic_cms_wrapped_profile() {
    let p = Signer::parse_profile(&fixture("synthetic.mobileprovision")).unwrap();
    assert_eq!(p.name, "WinIOS Synthetic Development");
    assert_eq!(p.uuid, "11111111-2222-3333-4444-555555555555");
    assert_eq!(p.team_id, "TEAMID1234");
    assert_eq!(p.app_id, "TEAMID1234.com.example.*");
    assert_eq!(
        p.expiration,
        Utc.with_ymd_and_hms(2099, 1, 1, 0, 0, 0).unwrap()
    );
    assert_eq!(p.provisioned_devices.len(), 2);
    assert!(p.get_task_allow);
    assert!(p.is_wildcard());
}

#[test]
fn extracts_only_the_embedded_plist() {
    let data = std::fs::read(fixture("synthetic.mobileprovision")).unwrap();
    let xml = extract_plist_bytes(&data).unwrap();
    assert!(xml.starts_with(b"<?xml"));
    assert!(xml.ends_with(b"</plist>"));
    assert!(xml.len() < data.len());
}

#[test]
fn rejects_garbage_profile() {
    assert!(matches!(
        parse_profile_bytes(b"\x30\x82 no plist here"),
        Err(SignError::InvalidProfile(_))
    ));
    assert!(matches!(
        parse_profile_bytes(b"<?xml version=\"1.0\"?><plist><dict></dict></plist>"),
        Err(SignError::InvalidProfile(_))
    ));
    assert!(matches!(
        Signer::parse_profile(Path::new("does/not/exist.mobileprovision")),
        Err(SignError::InvalidProfile(_))
    ));
}

#[test]
fn validate_expiry() {
    let p = Signer::parse_profile(&fixture("expired.mobileprovision")).unwrap();
    assert!(!p.get_task_allow);
    let err = validate_for(&p, "com.example.app", None, Utc::now()).unwrap_err();
    assert!(matches!(err, SignError::ProfileExpired(_)));
    let before = Utc.with_ymd_and_hms(2019, 6, 1, 0, 0, 0).unwrap();
    assert!(validate_for(&p, "com.example.app", None, before).is_ok());
    // exactly at expiration counts as expired
    assert!(validate_for(&p, "com.example.app", None, p.expiration).is_err());
}

#[test]
fn validate_wildcard_and_explicit_app_ids() {
    let now = Utc.with_ymd_and_hms(2026, 11, 28, 0, 0, 0).unwrap();
    let wild = Signer::parse_profile(&fixture("synthetic.mobileprovision")).unwrap();
    assert!(wild.validate_for("com.example.runner", None, now).is_ok());
    assert!(matches!(
        wild.validate_for("org.other.app", None, now),
        Err(SignError::BundleIdMismatch { .. })
    ));
    let all = Signer::parse_profile(&fixture("all-devices.mobileprovision")).unwrap();
    assert!(all.validate_for("org.other.app", None, now).is_ok());
}

#[test]
fn validate_device_inclusion() {
    let now = Utc.with_ymd_and_hms(2026, 11, 28, 0, 0, 0).unwrap();
    let p = Signer::parse_profile(&fixture("synthetic.mobileprovision")).unwrap();
    assert!(p
        .validate_for("com.example.app", Some(DEV_UDID), now)
        .is_ok());
    // case-insensitive
    assert!(p
        .validate_for("com.example.app", Some(&DEV_UDID.to_lowercase()), now)
        .is_ok());
    assert!(p
        .validate_for(
            "com.example.app",
            Some("A1B2C3D4E5F60718293A4B5C6D7E8F9012345678"),
            now
        )
        .is_ok());
    assert!(matches!(
        p.validate_for("com.example.app", Some("00008101-FFFFFFFFFFFFFFFF"), now),
        Err(SignError::DeviceNotProvisioned(_))
    ));
    // profiles without a device list (enterprise / ProvisionsAllDevices) accept any device
    let all = Signer::parse_profile(&fixture("all-devices.mobileprovision")).unwrap();
    assert!(all.provisioned_devices.is_empty());
    assert!(all
        .validate_for("com.example.app", Some("00008101-FFFFFFFFFFFFFFFF"), now)
        .is_ok());
}

// ---------------------------------------------------------------------------
// zsign spec & redaction
// ---------------------------------------------------------------------------

#[test]
fn zsign_arg_building() {
    let spec = build_zsign_spec(&ZsignArgs {
        certificate: Path::new("cert.p12"),
        password: PASSWORD,
        profile: Path::new("dev.mobileprovision"),
        bundle_id: Some("com.example.override"),
        output: Path::new("out.ipa"),
        input: Path::new("in.ipa"),
    });
    assert_eq!(spec.program, "zsign");
    assert_eq!(
        spec.args,
        vec![
            "-k",
            "cert.p12",
            "-p",
            PASSWORD,
            "-m",
            "dev.mobileprovision",
            "-b",
            "com.example.override",
            "-o",
            "out.ipa",
            "in.ipa"
        ]
    );
    let no_bundle = build_zsign_spec(&ZsignArgs {
        bundle_id: None,
        certificate: Path::new("c.p12"),
        password: "x",
        profile: Path::new("p"),
        output: Path::new("o.ipa"),
        input: Path::new("i.ipa"),
    });
    assert!(!no_bundle.args.iter().any(|a| a == "-b"));
}

#[test]
fn password_redaction() {
    let args = ZsignArgs {
        certificate: Path::new("cert.p12"),
        password: PASSWORD,
        profile: Path::new("dev.mobileprovision"),
        bundle_id: None,
        output: Path::new("out.ipa"),
        input: Path::new("in.ipa"),
    };
    let spec = build_zsign_spec(&args);
    let shown = redacted_display(&spec);
    assert!(!shown.contains(PASSWORD));
    assert!(shown.contains(&format!("-p {}", winios_signer::zsign::REDACTED)));
    assert!(shown.contains("cert.p12") && shown.contains("in.ipa"));
    assert!(!format!("{args:?}").contains(PASSWORD));
}

// ---------------------------------------------------------------------------
// identities
// ---------------------------------------------------------------------------

#[test]
fn find_identity_parser_on_fixture() {
    let text = std::fs::read_to_string(fixture("find_identity.txt")).unwrap();
    let ids = parse_find_identity(&text);
    assert_eq!(ids.len(), 3, "duplicate sha1 must be removed");
    assert_eq!(
        ids[0].common_name,
        "Apple Development: Jane Doe (TEAMID1234)"
    );
    assert_eq!(ids[0].team_id.as_deref(), Some("TEAMID1234"));
    assert_eq!(
        ids[1].sha1.as_deref(),
        Some("0123456789ABCDEF0123456789ABCDEF01234567")
    );
    assert_eq!(ids[1].team_id.as_deref(), Some("ZYXWVU9876"));
    assert_eq!(ids[2].team_id.as_deref(), Some("AB12CD34EF"));
}

#[tokio::test]
async fn list_identities_over_ssh() {
    let mock = Arc::new(MockCommandRunner::new());
    let text = std::fs::read_to_string(fixture("find_identity.txt")).unwrap();
    mock.on("ssh", &[], CommandOutput::ok(text));
    let bus = EventBus::new(16);
    let s = signer(&mock, SigningConfig::default(), &bus);
    let ids = s.list_identities().await.unwrap();
    assert_eq!(ids.len(), 3);
    let call = &mock.calls()[0];
    assert!(call
        .args
        .last()
        .unwrap()
        .contains("security find-identity -v -p codesigning"));
}

// ---------------------------------------------------------------------------
// bundle id
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bundle_id_from_xml_and_binary_info_plist() {
    let ipa = make_ipa(&xml_info_plist("com.example.xml"));
    assert_eq!(read_bundle_id_from_bytes(&ipa).unwrap(), "com.example.xml");
    let ipa = make_ipa(&binary_info_plist("com.example.bin"));
    assert_eq!(read_bundle_id_from_bytes(&ipa).unwrap(), "com.example.bin");

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.ipa");
    std::fs::write(&path, &ipa).unwrap();
    assert_eq!(read_bundle_id(&path).await.unwrap(), "com.example.bin");
}

#[test]
fn bundle_id_errors() {
    assert!(matches!(
        read_bundle_id_from_bytes(b"not a zip"),
        Err(SignError::InvalidIpa(_))
    ));
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("README", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"x").unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    assert!(matches!(
        read_bundle_id_from_bytes(&bytes),
        Err(SignError::InvalidIpa(_))
    ));
}

// ---------------------------------------------------------------------------
// flows
// ---------------------------------------------------------------------------

#[tokio::test]
async fn zsign_flow_success() {
    let env = setup("com.example.runner", "synthetic.mobileprovision");
    // zsign is mocked, so create the output it would have produced.
    std::fs::write(env.root.join("Runner-signed.ipa"), b"signed").unwrap();
    let mock = Arc::new(MockCommandRunner::new());
    mock.on("zsign", &[], CommandOutput::ok(">>> Signed OK!"));
    let bus = EventBus::new(64);
    let mut rx = bus.subscribe();
    let s = signer(&mock, config(&env, SigningMode::Zsign), &bus);

    let art = s.sign_for_device(&env.ipa, Some(DEV_UDID)).await.unwrap();
    assert_eq!(art.ipa_path, env.root.join("Runner-signed.ipa"));
    assert_eq!(art.bundle_id.as_deref(), Some("com.example.runner"));
    assert_eq!(art.profile.unwrap().team_id, "TEAMID1234");

    let calls = mock.calls();
    assert_eq!(calls.len(), 1);
    let args = &calls[0].args;
    let p = args.iter().position(|a| a == "-p").unwrap();
    assert_eq!(args[p + 1], PASSWORD);
    assert_eq!(args.last().unwrap(), &env.ipa.to_string_lossy());

    let events = drain(&mut rx);
    let stages: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            AppEvent::SignProgress(p) => Some(p.stage.clone()),
            _ => None,
        })
        .collect();
    assert!(stages.contains(&"profile".to_string()));
    assert!(stages.contains(&"zsign".to_string()));
    assert_eq!(stages.last().map(String::as_str), Some("done"));
    assert_no_password_in_events(&events);
}

#[tokio::test]
async fn zsign_flow_with_bundle_override() {
    let env = setup("com.original.app", "synthetic.mobileprovision");
    std::fs::write(env.root.join("Runner-signed.ipa"), b"signed").unwrap();
    let mock = Arc::new(MockCommandRunner::new());
    mock.on("zsign", &[], CommandOutput::ok(""));
    let bus = EventBus::new(64);
    let mut cfg = config(&env, SigningMode::Zsign);
    cfg.bundle_id_override = Some("com.example.renamed".into());
    let art = signer(&mock, cfg, &bus).sign(&env.ipa).await.unwrap();
    assert_eq!(art.bundle_id.as_deref(), Some("com.example.renamed"));
    assert!(mock.was_called("zsign", &[]));
    let args = &mock.calls()[0].args;
    let b = args.iter().position(|a| a == "-b").unwrap();
    assert_eq!(args[b + 1], "com.example.renamed");
}

#[tokio::test]
async fn zsign_missing_password_env() {
    let env = setup("com.example.runner", "synthetic.mobileprovision");
    let mock = Arc::new(MockCommandRunner::new());
    let bus = EventBus::new(16);
    let runner: SharedRunner = mock.clone();
    let s = Signer::new(
        runner,
        config(&env, SigningMode::Zsign),
        VmConfig::default(),
        bus,
    )
    .with_env_source(EnvSource::from_pairs(Vec::<(String, String)>::new()));
    let err = s.sign(&env.ipa).await.unwrap_err();
    assert!(matches!(err, SignError::MissingPassword(ref n) if n == "WINIOS_P12_PASSWORD"));
    assert!(mock.calls().is_empty());
}

#[tokio::test]
async fn zsign_failure_is_redacted() {
    let env = setup("com.example.runner", "synthetic.mobileprovision");
    let mock = Arc::new(MockCommandRunner::new());
    mock.on(
        "zsign",
        &[],
        CommandOutput::failed(255, format!(">>> Can't load p12 with password {PASSWORD}")),
    );
    let bus = EventBus::new(64);
    let mut rx = bus.subscribe();
    let s = signer(&mock, config(&env, SigningMode::Zsign), &bus);
    let err = s.sign(&env.ipa).await.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("zsign"));
    assert!(msg.contains(winios_signer::zsign::REDACTED));
    assert!(!msg.contains(PASSWORD), "{msg}");
    assert_no_password_in_events(&drain(&mut rx));
}

#[tokio::test]
async fn zsign_missing_output_is_an_error() {
    let env = setup("com.example.runner", "synthetic.mobileprovision");
    let mock = Arc::new(MockCommandRunner::new());
    mock.on("zsign", &[], CommandOutput::ok(""));
    let bus = EventBus::new(16);
    let err = signer(&mock, config(&env, SigningMode::Zsign), &bus)
        .sign(&env.ipa)
        .await
        .unwrap_err();
    assert!(!err.to_string().contains(PASSWORD));
    assert!(matches!(err, SignError::Core(_)));
}

#[tokio::test]
async fn zsign_rejects_mismatch_expired_device_and_team() {
    let bus = EventBus::new(16);

    let env = setup("org.other.app", "synthetic.mobileprovision");
    let mock = Arc::new(MockCommandRunner::new());
    let err = signer(&mock, config(&env, SigningMode::Zsign), &bus)
        .sign(&env.ipa)
        .await
        .unwrap_err();
    assert!(matches!(err, SignError::BundleIdMismatch { .. }));

    let env = setup("com.example.app", "expired.mobileprovision");
    let err = signer(&mock, config(&env, SigningMode::Zsign), &bus)
        .sign(&env.ipa)
        .await
        .unwrap_err();
    assert!(matches!(err, SignError::ProfileExpired(_)));

    let env = setup("com.example.app", "synthetic.mobileprovision");
    let err = signer(&mock, config(&env, SigningMode::Zsign), &bus)
        .sign_for_device(&env.ipa, Some("00008101-0000000000000000"))
        .await
        .unwrap_err();
    assert!(matches!(err, SignError::DeviceNotProvisioned(_)));

    let mut cfg = config(&env, SigningMode::Zsign);
    cfg.team_id = Some("OTHERTEAM1".into());
    let err = signer(&mock, cfg, &bus).sign(&env.ipa).await.unwrap_err();
    assert!(matches!(err, SignError::TeamMismatch { .. }));

    let mut cfg = config(&env, SigningMode::Zsign);
    cfg.certificate_path = None;
    let err = signer(&mock, cfg, &bus).sign(&env.ipa).await.unwrap_err();
    assert!(matches!(err, SignError::NotConfigured(_)));

    let err = signer(&mock, config(&env, SigningMode::Zsign), &bus)
        .sign(&env.root.join("missing.ipa"))
        .await
        .unwrap_err();
    assert!(matches!(err, SignError::InvalidIpa(_)));

    assert!(
        mock.calls().is_empty(),
        "zsign must not run on invalid input"
    );
}

#[tokio::test]
async fn none_mode_returns_input() {
    let env = setup("com.example.runner", "synthetic.mobileprovision");
    let mock = Arc::new(MockCommandRunner::new());
    let bus = EventBus::new(16);
    let art = signer(&mock, config(&env, SigningMode::None), &bus)
        .sign(&env.ipa)
        .await
        .unwrap();
    assert_eq!(art.ipa_path, env.ipa);
    assert_eq!(art.bundle_id.as_deref(), Some("com.example.runner"));
    assert!(art.profile.is_none());
    assert!(mock.calls().is_empty());
}

#[tokio::test]
async fn sideloader_handoff_launches_sideloadly() {
    let env = setup("com.example.runner", "synthetic.mobileprovision");
    let pf = env.root.join("ProgramFiles");
    std::fs::create_dir_all(pf.join("Sideloadly")).unwrap();
    let exe = pf.join("Sideloadly").join("sideloadly.exe");
    std::fs::write(&exe, b"").unwrap();

    let mock = Arc::new(MockCommandRunner::new());
    mock.on("cmd", &["/C", "start"], CommandOutput::ok(""));
    let bus = EventBus::new(64);
    let mut rx = bus.subscribe();
    let runner: SharedRunner = mock.clone();
    let s = Signer::new(
        runner,
        config(&env, SigningMode::Sideloader),
        VmConfig::default(),
        bus.clone(),
    )
    .with_env_source(EnvSource::from_pairs([(
        "ProgramFiles",
        pf.to_string_lossy().into_owned(),
    )]));
    let art = s.sign(&env.ipa).await.unwrap();
    assert_eq!(art.ipa_path, env.ipa);
    assert!(art.profile.is_none());
    let call = &mock.calls()[0];
    assert_eq!(call.args[3], exe.to_string_lossy());
    assert_eq!(call.args[4], env.ipa.to_string_lossy());
    let events = drain(&mut rx);
    assert!(events
        .iter()
        .any(|e| matches!(e, AppEvent::Notification(n) if n.message.contains("7 days"))));
}

#[tokio::test]
async fn sideloader_altserver_and_not_found() {
    let env = setup("com.example.runner", "synthetic.mobileprovision");
    let mock = Arc::new(MockCommandRunner::new());
    mock.on("cmd", &[], CommandOutput::ok(""));
    let bus = EventBus::new(16);
    let runner: SharedRunner = mock.clone();

    let empty = env.root.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let s = Signer::new(
        runner.clone(),
        config(&env, SigningMode::Sideloader),
        VmConfig::default(),
        bus.clone(),
    )
    .with_env_source(EnvSource::from_pairs([
        ("ProgramFiles", empty.to_string_lossy().into_owned()),
        ("ProgramFiles(x86)", empty.to_string_lossy().into_owned()),
    ]));
    assert!(matches!(
        s.sign(&env.ipa).await,
        Err(SignError::SideloaderNotFound)
    ));

    let pf86 = env.root.join("x86");
    std::fs::create_dir_all(pf86.join("AltServer")).unwrap();
    let exe = pf86.join("AltServer").join("AltServer.exe");
    std::fs::write(&exe, b"").unwrap();
    let s = s.with_env_source(EnvSource::from_pairs([(
        "ProgramFiles(x86)",
        pf86.to_string_lossy().into_owned(),
    )]));
    s.sign(&env.ipa).await.unwrap();
    let call = mock.calls().pop().unwrap();
    assert_eq!(call.args.len(), 4, "AltServer is launched without the ipa");
    assert_eq!(call.args[3], exe.to_string_lossy());
}

#[tokio::test]
async fn apple_developer_provisions_keychain_and_profile() {
    let env = setup("com.example.runner", "synthetic.mobileprovision");
    let mock = Arc::new(MockCommandRunner::new());
    mock.on_once("ssh", &[], CommandOutput::ok("WINIOS_PROFILE_INSTALLED\n"));
    mock.on_once("ssh", &[], CommandOutput::ok("WINIOS_KEYCHAIN_READY\n"));
    let bus = EventBus::new(64);
    let mut rx = bus.subscribe();
    let runner: SharedRunner = mock.clone();
    let s = Signer::new(
        runner,
        config(&env, SigningMode::AppleDeveloper),
        VmConfig::default(),
        bus.clone(),
    )
    .with_env_source(EnvSource::from_pairs([
        ("WINIOS_P12_PASSWORD", PASSWORD),
        ("WINIOS_KEYCHAIN_PASSWORD", "synthetic-keychain-pass"),
    ]));

    let art = s.sign_for_device(&env.ipa, Some(DEV_UDID)).await.unwrap();
    assert_eq!(art.ipa_path, env.ipa);
    assert_eq!(art.bundle_id.as_deref(), Some("com.example.runner"));
    assert_eq!(
        art.profile.as_ref().unwrap().uuid,
        "11111111-2222-3333-4444-555555555555"
    );

    let calls = mock.calls();
    assert_eq!(calls.len(), 2);
    // profile install
    let remote = calls[0].args.last().unwrap();
    assert!(remote.contains("Provisioning Profiles"));
    assert!(remote.contains("11111111-2222-3333-4444-555555555555.mobileprovision"));
    // keychain import
    let remote = calls[1].args.last().unwrap();
    for needle in [
        "winios.keychain-db",
        "create-keychain",
        "set-keychain-settings -lut 21600",
        "unlock-keychain",
        "-T /usr/bin/codesign",
        "set-key-partition-list -S apple-tool:,apple:,codesign:",
        "list-keychains -d user -s",
    ] {
        assert!(remote.contains(needle), "missing `{needle}` in script");
    }
    // secrets only on stdin, never in args
    for c in &calls {
        assert!(!c.args.iter().any(|a| a.contains(PASSWORD)));
        assert!(!c.args.iter().any(|a| a.contains("synthetic-keychain-pass")));
        assert!(!redacted_display(c).contains(PASSWORD));
    }
    let stdin = calls[1].stdin.as_deref().unwrap();
    assert!(stdin.starts_with(&format!("{PASSWORD}\nsynthetic-keychain-pass\n")));
    assert_no_password_in_events(&drain(&mut rx));
}

#[tokio::test]
async fn apple_developer_failure_is_reported_and_redacted() {
    let env = setup("com.example.runner", "synthetic.mobileprovision");
    let mock = Arc::new(MockCommandRunner::new());
    mock.on_once("ssh", &[], CommandOutput::ok("WINIOS_PROFILE_INSTALLED\n"));
    mock.on_once(
        "ssh",
        &[],
        CommandOutput::failed(1, format!("security import failed: bad pass {PASSWORD}")),
    );
    let bus = EventBus::new(16);
    let err = signer(&mock, config(&env, SigningMode::AppleDeveloper), &bus)
        .sign(&env.ipa)
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("security import failed"));
    assert!(!msg.contains(PASSWORD));

    // missing success marker
    let mock = Arc::new(MockCommandRunner::new());
    mock.on("ssh", &[], CommandOutput::ok(""));
    let err = signer(&mock, config(&env, SigningMode::AppleDeveloper), &bus)
        .provision_build_host()
        .await
        .unwrap_err();
    assert!(matches!(err, SignError::Provisioning(_)));
}
