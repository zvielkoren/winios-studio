#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Hot reload / hot restart against a simulated `flutter run --machine` process.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use winios_build_pipeline::{BuildError, BuildPipeline, DevSessionOptions};
use winios_core::{
    AppEvent, BuildConfig, CommandOutput, CommandRunner, CommandSpec, EventBus, LineStream,
    StreamLine, VmConfig,
};

const MACHINE: &str = include_str!("fixtures/flutter_machine.jsonl");

/// Simulates the guest: the `flutter run` stream is a channel we push to, and
/// requests written to the FIFO (via `ssh printf`) produce responses on it.
#[derive(Debug, Default)]
struct FakeFlutter {
    calls: Mutex<Vec<CommandSpec>>,
    tx: Mutex<Option<mpsc::Sender<StreamLine>>>,
    reject_reloads: AtomicBool,
    exit_immediately: AtomicBool,
}

fn script(spec: &CommandSpec) -> String {
    spec.args.last().cloned().unwrap_or_default()
}

fn request_id(script: &str) -> u64 {
    let start = script.find("\"id\":").unwrap() + 5;
    script[start..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .unwrap()
}

impl FakeFlutter {
    fn sender(&self) -> Option<mpsc::Sender<StreamLine>> {
        self.tx.lock().unwrap().clone()
    }

    fn scripts(&self) -> Vec<String> {
        self.calls.lock().unwrap().iter().map(script).collect()
    }
}

#[async_trait]
impl CommandRunner for FakeFlutter {
    async fn run(&self, spec: &CommandSpec) -> winios_core::Result<CommandOutput> {
        self.calls.lock().unwrap().push(spec.clone());
        let s = script(spec);
        if s.contains("app.restart") {
            let id = request_id(&s);
            let line = if self.reject_reloads.load(Ordering::SeqCst) {
                format!(
                    r#"[{{"id":{id},"result":{{"code":1,"message":"Reload rejected: syntax error"}}}}]"#
                )
            } else {
                format!(
                    r#"[{{"id":{id},"result":{{"code":0,"message":"Reloaded 3 of 512 libraries"}}}}]"#
                )
            };
            if let Some(tx) = self.sender() {
                tx.send(StreamLine::Stdout(line)).await.unwrap();
            }
        } else if s.contains("app.stop") {
            if let Some(tx) = self.sender() {
                let _ = tx
                    .send(StreamLine::Stdout(
                        MACHINE.lines().last().unwrap().to_string(),
                    ))
                    .await;
                let _ = tx.send(StreamLine::Exit(Some(0))).await;
            }
        }
        Ok(CommandOutput::ok(""))
    }

    async fn stream(&self, spec: &CommandSpec) -> winios_core::Result<LineStream> {
        self.calls.lock().unwrap().push(spec.clone());
        let (tx, rx) = mpsc::channel(64);
        if script(spec).contains("flutter run --machine") {
            if self.exit_immediately.load(Ordering::SeqCst) {
                tx.send(StreamLine::Stderr(
                    "Error: No devices found with name or id matching 'nope'".into(),
                ))
                .await
                .unwrap();
                tx.send(StreamLine::Exit(Some(1))).await.unwrap();
            } else {
                for l in MACHINE.lines().take(8) {
                    tx.send(StreamLine::Stdout(l.to_string())).await.unwrap();
                }
                *self.tx.lock().unwrap() = Some(tx);
            }
        } else {
            tx.send(StreamLine::Exit(Some(0))).await.unwrap();
        }
        Ok(LineStream::from_parts(rx, CancellationToken::new()))
    }
}

fn setup(runner: Arc<FakeFlutter>) -> (BuildPipeline, EventBus, tempfile::TempDir) {
    let tmp = tempfile::tempdir().unwrap();
    let build = BuildConfig {
        project_dir: Some(tmp.path().to_path_buf()),
        ..BuildConfig::default()
    };
    let bus = EventBus::default();
    let p = BuildPipeline::new(runner, build, VmConfig::default(), bus.clone())
        .with_staging_dir(tmp.path().join("staging"));
    (p, bus, tmp)
}

#[tokio::test]
async fn reload_without_session_fails() {
    let (p, _bus, _tmp) = setup(Arc::new(FakeFlutter::default()));
    assert!(
        matches!(p.hot_reload().await, Err(BuildError::Failed { ref stage, .. }) if stage == "hotReload")
    );
    assert!(
        matches!(p.hot_restart().await, Err(BuildError::Failed { ref stage, .. }) if stage == "hotRestart")
    );
    assert!(p.dev_session().await.is_none());
    p.stop_dev_session().await.unwrap();
}

#[tokio::test]
async fn full_session_lifecycle() {
    let runner = Arc::new(FakeFlutter::default());
    let (p, bus, _tmp) = setup(runner.clone());
    let mut rx = bus.subscribe();

    let info = tokio::time::timeout(
        Duration::from_secs(10),
        p.start_dev_session("00008110-001A2B3C4D5E801E"),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(info.started);
    assert_eq!(
        info.app_id.as_deref(),
        Some("5b7a1c2e-1111-4a2b-9c3d-abcdef012345")
    );
    assert_eq!(
        info.vm_service_uri.as_deref(),
        Some("ws://127.0.0.1:52345/abcDEF=/ws")
    );
    assert!(info.session_id.starts_with("dev-"));

    let run_script = runner
        .scripts()
        .into_iter()
        .find(|s| s.contains("flutter run --machine"))
        .unwrap();
    assert!(run_script.contains("-d 00008110-001A2B3C4D5E801E --debug"));
    assert!(run_script.contains("mkfifo"));

    // second start is refused while running
    assert!(matches!(
        p.start_dev_session("other").await,
        Err(BuildError::Failed { .. })
    ));

    p.hot_reload().await.unwrap();
    p.hot_restart().await.unwrap();
    let writes: Vec<String> = runner
        .scripts()
        .into_iter()
        .filter(|s| s.contains("app.restart"))
        .collect();
    assert_eq!(writes.len(), 2);
    assert!(writes[0].contains(r#""fullRestart":false"#));
    assert!(writes[1].contains(r#""fullRestart":true"#));
    assert!(writes[0].contains("/tmp/winios-dev-"));
    // sources re-synced before each reload: initial + 2 reloads
    let syncs = runner
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|c| c.program == "tar")
        .count();
    assert_eq!(syncs, 3);

    runner.reject_reloads.store(true, Ordering::SeqCst);
    match p.hot_reload().await {
        Err(BuildError::Failed { detail, .. }) => assert!(detail.contains("Reload rejected")),
        other => panic!("unexpected {other:?}"),
    }

    p.stop_dev_session().await.unwrap();
    assert!(p.dev_session().await.is_none());
    assert!(runner.scripts().iter().any(|s| s.contains("app.stop")));
    assert!(runner.scripts().iter().any(|s| s.contains("kill -TERM")));
    assert!(matches!(
        p.hot_reload().await,
        Err(BuildError::Failed { .. })
    ));

    let mut saw_log = false;
    let mut saw_note = false;
    while let Ok(e) = rx.try_recv() {
        match e {
            AppEvent::BuildLog(l)
                if l.build_id == info.session_id && l.line.contains("Hello from WinIOS") =>
            {
                saw_log = true
            }
            AppEvent::Notification(n) if n.title == "Hot reload" => saw_note = true,
            _ => {}
        }
    }
    assert!(saw_log && saw_note);
}

#[tokio::test]
async fn early_exit_is_reported() {
    let runner = Arc::new(FakeFlutter::default());
    runner.exit_immediately.store(true, Ordering::SeqCst);
    let (p, _bus, _tmp) = setup(runner);
    match p.start_dev_session("nope").await {
        Err(BuildError::Failed { detail, .. }) => {
            assert!(detail.contains("code Some(1)"), "{detail}");
            assert!(detail.contains("No devices found"), "{detail}");
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(p.dev_session().await.is_none());
}

#[tokio::test]
async fn options_validation() {
    let (p, _bus, _tmp) = setup(Arc::new(FakeFlutter::default()));
    assert!(matches!(
        p.start_dev_session_with(DevSessionOptions::default()).await,
        Err(BuildError::InvalidConfig(_))
    ));
}
