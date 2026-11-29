#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! End-to-end `BuildPipeline` flows against `MockCommandRunner` (no ssh, no macOS).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use winios_build_pipeline::{
    BuildConfiguration, BuildError, BuildKind, BuildPipeline, BuildRequest, DiagnosticSeverity,
};
use winios_core::process::mock::MockCommandRunner;
use winios_core::{
    AppEvent, BuildConfig, BuildStage, CommandOutput, CommandRunner, CommandSpec, EventBus,
    LineStream, StreamLine, VmConfig,
};

const FLUTTER_OK: &str = include_str!("fixtures/flutter_build_ipa.log");
const XCODE_OK: &str = include_str!("fixtures/xcodebuild_archive.log");
const XCODE_ERR: &str = include_str!("fixtures/xcodebuild_archive_error.log");
const XCODE_EXPORT: &str = include_str!("fixtures/xcodebuild_export.log");

fn drain(rx: &mut broadcast::Receiver<AppEvent>) -> Vec<AppEvent> {
    let mut v = Vec::new();
    while let Ok(e) = rx.try_recv() {
        v.push(e);
    }
    v
}

fn stages(events: &[AppEvent]) -> Vec<BuildStage> {
    let mut out: Vec<BuildStage> = Vec::new();
    for e in events {
        if let AppEvent::BuildProgress(p) = e {
            if out.last() != Some(&p.stage) {
                out.push(p.stage);
            }
        }
    }
    out
}

fn assert_valid_transitions(events: &[AppEvent]) {
    let mut cur: Option<BuildStage> = None;
    for e in events {
        if let AppEvent::BuildProgress(p) = e {
            if let Some(c) = cur {
                assert!(
                    c == p.stage || c.can_transition_to(p.stage),
                    "{c:?} -> {:?}",
                    p.stage
                );
            }
            cur = Some(p.stage);
        }
    }
}

fn ssh_script(spec: &CommandSpec) -> &str {
    spec.args.last().map(String::as_str).unwrap_or("")
}

fn flutter_project(root: &Path) -> PathBuf {
    let p = root.join("app");
    std::fs::create_dir_all(p.join("ios")).unwrap();
    std::fs::create_dir_all(p.join("lib")).unwrap();
    std::fs::write(p.join("pubspec.yaml"), "name: winios_demo\n").unwrap();
    std::fs::write(p.join("ios").join("Podfile"), "platform :ios, '13.0'\n").unwrap();
    p
}

fn xcode_project(root: &Path) -> PathBuf {
    let p = root.join("demo");
    std::fs::create_dir_all(p.join("Demo.xcodeproj")).unwrap();
    std::fs::write(p.join("Podfile"), "platform :ios, '15.0'\n").unwrap();
    p
}

#[tokio::test]
async fn flutter_build_via_shared_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let project = flutter_project(tmp.path());
    let shared = tmp.path().join("shared");
    let artifacts = tmp.path().join("artifacts");
    let build_id = "b-flutter-1".to_string();

    // The shared folder is where the guest drops the IPA for us.
    let drop_dir = shared.join(".winios-staging").join(&build_id);
    std::fs::create_dir_all(&drop_dir).unwrap();
    std::fs::write(drop_dir.join("Runner.ipa"), b"PK\x03\x04fake-ipa").unwrap();

    let mock = MockCommandRunner::new();
    mock.on("tar", &[], CommandOutput::ok(""));
    // ssh calls in order: extract, deps (stream), build (stream), locate, copy-to-shared.
    mock.on_once("ssh", &[], CommandOutput::ok("winios: sources synced"));
    mock.on_once(
        "ssh",
        &[],
        CommandOutput::ok("Resolving dependencies...\nGot dependencies!\nwinios: Podfile changed, running pod install\nPod installation complete!"),
    );
    mock.on_once("ssh", &[], CommandOutput::ok(FLUTTER_OK));
    mock.on_once(
        "ssh",
        &[],
        CommandOutput::ok("WINIOS_IPA=/Users/user/winios-shared/workspace/build/ios/ipa/Runner.ipa\nWINIOS_BUNDLE=com.example.fromPlist\n"),
    );
    mock.on_once("ssh", &[], CommandOutput::ok(""));
    let mock = mock.shared();

    let vm = VmConfig {
        mode: Some(winios_core::VmMode::Local),
        shared_host_dir: Some(shared.clone()),
        ..VmConfig::default()
    };
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let pipeline = BuildPipeline::new(mock.clone(), BuildConfig::default(), vm, bus)
        .with_artifacts_dir(&artifacts);

    let artifact = pipeline
        .build_with_id(
            BuildRequest {
                kind: BuildKind::Flutter,
                configuration: BuildConfiguration::Release,
                project_dir: Some(project.clone()),
                clean: false,
            },
            build_id.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    assert_eq!(artifact.build_id, build_id);
    assert_eq!(
        artifact.ipa_path,
        artifacts.join(&build_id).join("Runner.ipa")
    );
    assert!(artifact.ipa_path.is_file());
    // flutter's "Archiving <bundle>..." line wins over the plist lookup
    assert_eq!(
        artifact.bundle_id.as_deref(),
        Some("com.example.winiosDemo")
    );
    assert!(!drop_dir.exists(), "shared staging dir cleaned up");

    let events = drain(&mut rx);
    assert_valid_transitions(&events);
    assert_eq!(
        stages(&events),
        vec![
            BuildStage::Queued,
            BuildStage::SyncingSources,
            BuildStage::ResolvingDependencies,
            BuildStage::Compiling,
            BuildStage::Linking,
            BuildStage::Archiving,
            BuildStage::Exporting,
            BuildStage::Completed,
        ]
    );
    let logs = events
        .iter()
        .filter(|e| matches!(e, AppEvent::BuildLog(l) if l.build_id == build_id))
        .count();
    assert!(logs >= FLUTTER_OK.lines().count(), "logs: {logs}");
    let last_progress = events
        .iter()
        .rev()
        .find_map(|e| match e {
            AppEvent::BuildProgress(p) => Some(p.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(last_progress.percent, Some(100.0));
    assert!(events
        .iter()
        .any(|e| matches!(e, AppEvent::Notification(_))));

    // Commands
    let calls = mock.calls();
    assert!(!mock.was_called("scp", &[]), "shared folder replaces scp");
    let tar = calls.iter().find(|c| c.program == "tar").unwrap();
    assert_eq!(tar.cwd.as_deref(), Some(project.as_path()));
    assert!(tar.args.contains(&"--exclude=.dart_tool".to_string()));
    assert!(tar.args[3].contains(".winios-staging"));
    let ssh: Vec<&str> = calls
        .iter()
        .filter(|c| c.program == "ssh")
        .map(ssh_script)
        .collect();
    assert_eq!(ssh.len(), 5);
    assert!(ssh[0].contains("/Users/user/winios-shared/.winios-staging/b-flutter-1.tgz"));
    assert!(ssh[1].contains("flutter pub get"));
    assert!(ssh[1].contains("pod install"));
    assert!(ssh[1].contains("PUB_CACHE"));
    assert!(ssh[2].contains("flutter build ipa --release --export-method development"));
    assert!(ssh[3].contains("WINIOS_IPA="));
    assert!(ssh[3].contains("/Users/user/winios-shared/workspace/build/ios/ipa"));
    assert!(ssh[4].contains("cp /Users/user/winios-shared/workspace/build/ios/ipa/Runner.ipa"));
    let first = calls.iter().find(|c| c.program == "ssh").unwrap();
    assert_eq!(&first.args[..2], ["-p", "50922"]);
    assert!(first.args.contains(&"BatchMode=yes".to_string()));
}

#[tokio::test]
async fn xcode_build_via_scp_with_export_options() {
    let tmp = tempfile::tempdir().unwrap();
    let project = xcode_project(tmp.path());
    let artifacts = tmp.path().join("artifacts");
    let staging = tmp.path().join("staging");
    let build_id = "b-xcode-1".to_string();
    // scp "downloads" the IPA: pre-create the destination the mock cannot write.
    std::fs::create_dir_all(artifacts.join(&build_id)).unwrap();
    std::fs::write(artifacts.join(&build_id).join("Demo.ipa"), b"PK").unwrap();

    let mock = MockCommandRunner::new();
    mock.on("tar", &[], CommandOutput::ok(""));
    mock.on("scp", &[], CommandOutput::ok(""));
    mock.on_once("ssh", &[], CommandOutput::ok("synced"));
    mock.on_once(
        "ssh",
        &[],
        CommandOutput::ok(
            "winios: Podfile unchanged, skipping pod install\nResolved source packages:",
        ),
    );
    mock.on_once("ssh", &[], CommandOutput::ok(XCODE_OK));
    mock.on_once("ssh", &[], CommandOutput::ok(XCODE_EXPORT));
    mock.on_once(
        "ssh",
        &[],
        CommandOutput::ok("WINIOS_IPA=/Users/user/winios-shared/workspace/build/winios/export/Demo.ipa\nWINIOS_BUNDLE=com.example.demo\n"),
    );
    let mock = mock.shared();

    let build = BuildConfig {
        scheme: Some("Demo".into()),
        export_method: "ad-hoc".into(),
        extra_args: vec!["CODE_SIGN_STYLE=Automatic".into()],
        ..BuildConfig::default()
    };
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let pipeline = BuildPipeline::new(mock.clone(), build, VmConfig::default(), bus)
        .with_artifacts_dir(&artifacts)
        .with_staging_dir(&staging)
        .with_team_id(Some("ABCDE12345".into()));

    let artifact = pipeline
        .build_with_id(
            BuildRequest {
                kind: BuildKind::Xcode,
                configuration: BuildConfiguration::Release,
                project_dir: Some(project.clone()),
                clean: true,
            },
            build_id.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        artifact.ipa_path,
        artifacts.join(&build_id).join("Demo.ipa")
    );
    assert_eq!(artifact.bundle_id.as_deref(), Some("com.example.demo"));

    let events = drain(&mut rx);
    assert_valid_transitions(&events);
    assert_eq!(
        stages(&events),
        vec![
            BuildStage::Queued,
            BuildStage::SyncingSources,
            BuildStage::ResolvingDependencies,
            BuildStage::Compiling,
            BuildStage::Linking,
            BuildStage::Archiving,
            BuildStage::Exporting,
            BuildStage::Completed,
        ]
    );

    let calls = mock.calls();
    let scps: Vec<&CommandSpec> = calls.iter().filter(|c| c.program == "scp").collect();
    assert_eq!(scps.len(), 2);
    assert_eq!(scps[0].cwd.as_deref(), Some(staging.as_path()));
    assert_eq!(
        scps[0].args.last().unwrap(),
        "user@127.0.0.1:/tmp/winios-b-xcode-1.tgz"
    );
    assert_eq!(
        scps[1].cwd.as_deref(),
        Some(artifacts.join(&build_id).as_path())
    );
    assert_eq!(
        scps[1].args[scps[1].args.len() - 2],
        "user@127.0.0.1:/Users/user/winios-shared/workspace/build/winios/export/Demo.ipa"
    );
    // local staging archive removed
    assert!(!staging.join("b-xcode-1.tgz").exists());

    let ssh: Vec<&str> = calls
        .iter()
        .filter(|c| c.program == "ssh")
        .map(ssh_script)
        .collect();
    assert!(ssh[1].contains("pod install"));
    assert!(ssh[1].contains(
        "xcodebuild clean -workspace Demo.xcworkspace -scheme Demo -configuration Release"
    ));
    assert!(ssh[1].contains("-resolvePackageDependencies"));
    assert!(ssh[2].contains("-archivePath build/winios/Demo.xcarchive"));
    assert!(ssh[2].contains("CODE_SIGN_STYLE=Automatic archive"));
    assert!(ssh[3].contains("<key>method</key>"));
    assert!(ssh[3].contains("<string>ad-hoc</string>"));
    assert!(ssh[3].contains("<string>ABCDE12345</string>"));
    assert!(ssh[3].contains("-exportArchive"));
}

#[tokio::test]
async fn xcode_compile_errors_become_diagnostics() {
    let tmp = tempfile::tempdir().unwrap();
    let project = xcode_project(tmp.path());
    let mock = MockCommandRunner::new();
    mock.on("tar", &[], CommandOutput::ok(""));
    mock.on("scp", &[], CommandOutput::ok(""));
    mock.on_once("ssh", &[], CommandOutput::ok("synced"));
    mock.on_once("ssh", &[], CommandOutput::ok("deps ok"));
    mock.on_once("ssh", &[], CommandOutput::ok(XCODE_ERR));
    let mock = mock.shared();

    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let pipeline = BuildPipeline::new(
        mock.clone(),
        BuildConfig::default(),
        VmConfig::default(),
        bus,
    )
    .with_artifacts_dir(tmp.path().join("a"))
    .with_staging_dir(tmp.path().join("s"));
    let err = pipeline
        .build(BuildRequest {
            kind: BuildKind::Xcode,
            configuration: BuildConfiguration::Release,
            project_dir: Some(project.clone()),
            clean: false,
        })
        .await
        .unwrap_err();

    match &err {
        BuildError::Compilation { stage, diagnostics } => {
            assert_eq!(stage, "compiling");
            let swift = diagnostics
                .iter()
                .find(|d| d.message == "cannot find 'undefinedSymbol' in scope")
                .unwrap();
            assert_eq!(swift.severity, DiagnosticSeverity::Error);
            assert_eq!(
                swift.host_file.as_deref(),
                Some(project.join("Demo").join("ContentView.swift").as_path())
            );
            assert!(diagnostics
                .iter()
                .any(|d| d.severity == DiagnosticSeverity::Warning));
        }
        other => panic!("unexpected error {other:?}"),
    }
    assert!(err.to_string().contains("error(s)"));
    assert!(!err.diagnostics().is_empty());

    let events = drain(&mut rx);
    assert_valid_transitions(&events);
    assert_eq!(stages(&events).last(), Some(&BuildStage::Failed));
    assert!(!stages(&events).contains(&BuildStage::Exporting));
}

#[tokio::test]
async fn failing_command_reports_stage_and_tail() {
    let tmp = tempfile::tempdir().unwrap();
    let project = flutter_project(tmp.path());
    let mock = MockCommandRunner::new();
    mock.on("tar", &[], CommandOutput::ok(""));
    mock.on(
        "scp",
        &[],
        CommandOutput::failed(
            255,
            "ssh: connect to host 127.0.0.1 port 50922: Connection refused",
        ),
    );
    let mock = mock.shared();
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let pipeline = BuildPipeline::new(mock, BuildConfig::default(), VmConfig::default(), bus)
        .with_staging_dir(tmp.path().join("s"));
    let err = pipeline
        .build(BuildRequest {
            project_dir: Some(project),
            ..BuildRequest::default()
        })
        .await
        .unwrap_err();
    match err {
        BuildError::Failed { stage, detail } => {
            assert_eq!(stage, "syncingSources");
            assert!(detail.contains("Connection refused"), "{detail}");
        }
        other => panic!("unexpected {other:?}"),
    }
    let events = drain(&mut rx);
    assert_eq!(
        stages(&events),
        vec![
            BuildStage::Queued,
            BuildStage::SyncingSources,
            BuildStage::Failed
        ]
    );
}

#[tokio::test]
async fn validation_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = MockCommandRunner::new().shared();
    let pipeline = BuildPipeline::new(
        mock.clone(),
        BuildConfig::default(),
        VmConfig::default(),
        EventBus::default(),
    );
    assert!(matches!(
        pipeline.build(BuildRequest::default()).await,
        Err(BuildError::NoProject)
    ));
    assert!(matches!(
        pipeline
            .build(BuildRequest {
                project_dir: Some(tmp.path().join("missing")),
                ..BuildRequest::default()
            })
            .await,
        Err(BuildError::ProjectNotFound(_))
    ));
    let bad = BuildPipeline::new(
        mock.clone(),
        BuildConfig {
            export_method: "sideways".into(),
            ..BuildConfig::default()
        },
        VmConfig::default(),
        EventBus::default(),
    );
    assert!(matches!(
        bad.build(BuildRequest {
            project_dir: Some(tmp.path().to_path_buf()),
            ..BuildRequest::default()
        })
        .await,
        Err(BuildError::InvalidConfig(_))
    ));
    // Xcode kind without any container
    assert!(matches!(
        pipeline
            .build(BuildRequest {
                kind: BuildKind::Xcode,
                project_dir: Some(tmp.path().to_path_buf()),
                ..BuildRequest::default()
            })
            .await,
        Err(BuildError::InvalidConfig(_))
    ));
    assert!(matches!(
        pipeline
            .build_with_id(
                BuildRequest::default(),
                "../evil".into(),
                CancellationToken::new()
            )
            .await,
        Err(BuildError::InvalidConfig(_))
    ));
    assert!(
        mock.calls().is_empty(),
        "nothing executed for invalid requests"
    );
}

/// Runner whose `flutter build ipa` stream never ends (until cancelled).
#[derive(Debug, Default)]
struct HangingRunner {
    calls: Mutex<Vec<CommandSpec>>,
    held: Mutex<Vec<mpsc::Sender<StreamLine>>>,
}

#[async_trait]
impl CommandRunner for HangingRunner {
    async fn run(&self, spec: &CommandSpec) -> winios_core::Result<CommandOutput> {
        self.calls.lock().unwrap().push(spec.clone());
        Ok(CommandOutput::ok(""))
    }

    async fn stream(&self, spec: &CommandSpec) -> winios_core::Result<LineStream> {
        self.calls.lock().unwrap().push(spec.clone());
        if ssh_script(spec).contains("flutter build ipa") {
            let (tx, rx) = mpsc::channel(16);
            tx.send(StreamLine::Stdout("Running Xcode build...".into()))
                .await
                .unwrap();
            self.held.lock().unwrap().push(tx);
            Ok(LineStream::from_parts(rx, CancellationToken::new()))
        } else {
            Ok(LineStream::from_lines(Vec::<String>::new()))
        }
    }
}

#[tokio::test]
async fn cancellation_kills_remote_and_publishes_cancelled() {
    let tmp = tempfile::tempdir().unwrap();
    let project = flutter_project(tmp.path());
    let runner = Arc::new(HangingRunner::default());
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let pipeline = BuildPipeline::new(
        runner.clone(),
        BuildConfig::default(),
        VmConfig::default(),
        bus,
    )
    .with_staging_dir(tmp.path().join("s"));
    let cancel = CancellationToken::new();
    let c2 = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        c2.cancel();
    });
    let res = tokio::time::timeout(
        Duration::from_secs(10),
        pipeline.build_with_id(
            BuildRequest {
                project_dir: Some(project),
                ..BuildRequest::default()
            },
            "b-cancel".into(),
            cancel,
        ),
    )
    .await
    .expect("cancellation must be prompt");
    assert!(matches!(res, Err(BuildError::Cancelled)));

    let events = drain(&mut rx);
    assert_valid_transitions(&events);
    let st = stages(&events);
    assert!(st.contains(&BuildStage::Compiling));
    assert_eq!(st.last(), Some(&BuildStage::Cancelled));

    let calls = runner.calls.lock().unwrap().clone();
    let kill = calls.last().unwrap();
    assert!(ssh_script(kill).contains("kill -TERM"));
    assert!(ssh_script(kill).contains("/tmp/winios-build-b-cancel.pid"));

    // Already-cancelled token: nothing runs.
    let token = CancellationToken::new();
    token.cancel();
    assert!(matches!(
        pipeline
            .build_with_cancel(BuildRequest::default(), token)
            .await,
        Err(BuildError::Cancelled)
    ));
}

#[tokio::test]
async fn project_already_in_shared_folder_skips_sync() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = tmp.path().join("shared");
    let project = shared.join("workspace");
    std::fs::create_dir_all(&project).unwrap();
    let mock = MockCommandRunner::new();
    mock.on_once("ssh", &[], CommandOutput::ok("deps"));
    mock.on_once("ssh", &[], CommandOutput::ok("** BUILD FAILED **"));
    let mock = mock.shared();
    let vm = VmConfig {
        mode: Some(winios_core::VmMode::Local),
        shared_host_dir: Some(shared),
        ..VmConfig::default()
    };
    let pipeline = BuildPipeline::new(
        mock.clone(),
        BuildConfig::default(),
        vm,
        EventBus::default(),
    );
    let err = pipeline
        .build(BuildRequest {
            project_dir: Some(project),
            ..BuildRequest::default()
        })
        .await
        .unwrap_err();
    assert!(
        matches!(err, BuildError::Failed { ref stage, .. } if stage == "compiling"),
        "{err:?}"
    );
    assert!(!mock.was_called("tar", &[]));
}

#[test]
fn remote_mac_never_uses_the_shared_folder() {
    let vm = VmConfig {
        mode: Some(winios_core::VmMode::Remote),
        ssh_host: "mac.example.net".into(),
        shared_host_dir: Some(std::path::PathBuf::from(r"C:\src")),
        ..VmConfig::default()
    };
    assert!(vm.active_shared_host_dir().is_none());
}
