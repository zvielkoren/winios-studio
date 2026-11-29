//! Flutter hot-reload dev sessions (`flutter run --machine` inside the guest).
//!
//! ## Approach
//!
//! The machine protocol needs a long-lived process whose **stdin** we can write
//! to at any time, but [`winios_core::CommandRunner`] only offers one-shot stdin.
//! We therefore keep stdin on the *remote* side:
//!
//! 1. One streaming `ssh` runs a script that creates a FIFO
//!    (`/tmp/winios-dev-<id>.fifo`), keeps it open with a background writer
//!    (`while :; do sleep 3600; done > fifo &`, so `flutter` never sees EOF) and
//!    starts `flutter run --machine -d <udid> < fifo`. Its stdout (JSON-RPC
//!    events) is consumed by a background task that publishes every line as
//!    `AppEvent::BuildLog` (with the session id as `build_id`) and tracks
//!    `app.start` / `app.started` / responses.
//! 2. Every command (`app.restart`, `app.stop`) is a short separate
//!    `ssh … printf '%s\n' '<json>' > fifo`; the matching response is awaited on
//!    the event stream.
//! 3. Stopping sends `app.stop`, cancels the stream and kills the remote process
//!    group recorded in a pidfile.
//!
//! Before each reload the sources are re-synced (configurable), so edits made on
//! Windows reach the guest workspace.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use winios_core::{
    AppEvent, BuildLogLine, EventBus, LineStream, Notification, NotificationLevel, StreamLine,
};

use crate::flutter_machine::{
    app_restart_request, app_stop_request, parse_machine_line, DaemonEvent, DaemonResponse,
    MachineMessage,
};
use crate::pipeline::Exec;
use crate::project::generate_build_id;
use crate::remote::{pidfile_line, preamble, remote_path, sh_quote, ssh_spec};
use crate::{BuildConfiguration, BuildError, BuildPipeline, Result};

const TAIL: usize = 20;

/// Options for [`BuildPipeline::start_dev_session_with`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DevSessionOptions {
    /// Target device UDID (as seen by the macOS guest).
    pub udid: String,
    /// Host project dir; falls back to `BuildConfig::project_dir`.
    pub project_dir: Option<PathBuf>,
    /// Hot reload requires `Debug`.
    pub configuration: BuildConfiguration,
    /// Flutter flavor; falls back to `BuildConfig::flutter_flavor`.
    pub flavor: Option<String>,
    /// Extra `flutter run` arguments.
    pub extra_args: Vec<String>,
    /// Re-sync sources before every hot reload / restart.
    pub sync_before_reload: bool,
    /// How long to wait for `app.started` (first build + install can be slow).
    pub start_timeout_secs: u64,
    /// How long to wait for a reload / restart response.
    pub request_timeout_secs: u64,
}

impl Default for DevSessionOptions {
    fn default() -> Self {
        Self {
            udid: String::new(),
            project_dir: None,
            configuration: BuildConfiguration::Debug,
            flavor: None,
            extra_args: Vec::new(),
            sync_before_reload: true,
            start_timeout_secs: 15 * 60,
            request_timeout_secs: 120,
        }
    }
}

/// Snapshot of a dev session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevSessionInfo {
    /// Session id; also the `build_id` of its `BuildLog` events.
    pub session_id: String,
    pub udid: String,
    /// Flutter app id (known after `app.start`).
    pub app_id: Option<String>,
    /// Dart VM service URI (from `app.debugPort`).
    pub vm_service_uri: Option<String>,
    /// `app.started` received.
    pub started: bool,
    /// The `flutter run` process has exited.
    pub ended: bool,
}

#[derive(Debug, Default)]
struct DevState {
    app_id: Option<String>,
    vm_service_uri: Option<String>,
    started: bool,
    ended: bool,
    exit_code: Option<i32>,
    stop_error: Option<String>,
    responses: HashMap<u64, DaemonResponse>,
    tail: VecDeque<String>,
}

#[derive(Debug, Default)]
struct DevShared {
    state: std::sync::Mutex<DevState>,
    notify: Notify,
}

impl DevShared {
    fn with<T>(&self, f: impl FnOnce(&mut DevState) -> T) -> T {
        let mut g = match self.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        f(&mut g)
    }

    /// Wait until `f` yields `Some`, or `timeout` elapses.
    async fn wait_for<T>(
        &self,
        timeout: Duration,
        mut f: impl FnMut(&mut DevState) -> Option<T>,
    ) -> Option<T> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(v) = self.with(&mut f) {
                return Some(v);
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return self.with(&mut f);
            }
        }
    }

    fn tail_text(&self) -> String {
        self.with(|s| s.tail.iter().cloned().collect::<Vec<_>>().join("\n"))
    }

    /// Apply one output line.
    fn apply_line(&self, line: &str) {
        let msg = parse_machine_line(line);
        self.with(|s| {
            if msg.is_none()
                || matches!(msg, Some(MachineMessage::Event(DaemonEvent::AppLog { .. })))
            {
                if s.tail.len() >= TAIL {
                    s.tail.pop_front();
                }
                s.tail.push_back(line.to_string());
            }
            match msg {
                Some(MachineMessage::Event(ev)) => match ev {
                    DaemonEvent::AppStart { app_id, .. } => s.app_id = Some(app_id),
                    DaemonEvent::AppStarted { app_id } => {
                        if !app_id.is_empty() {
                            s.app_id = Some(app_id);
                        }
                        s.started = true;
                    }
                    DaemonEvent::AppDebugPort { ws_uri, .. } => s.vm_service_uri = Some(ws_uri),
                    DaemonEvent::AppStop { error, .. } => {
                        s.stop_error = error;
                        s.started = false;
                    }
                    _ => {}
                },
                Some(MachineMessage::Response(r)) => {
                    s.responses.insert(r.id, r);
                }
                None => {}
            }
        });
        self.notify.notify_waiters();
    }

    fn mark_ended(&self, code: Option<i32>) {
        self.with(|s| {
            s.ended = true;
            s.started = false;
            s.exit_code = code;
        });
        self.notify.notify_waiters();
    }
}

/// A running dev session.
#[derive(Debug)]
pub(crate) struct DevSession {
    session_id: String,
    udid: String,
    fifo: String,
    pidfile: String,
    options: DevSessionOptions,
    project_dir: PathBuf,
    shared: Arc<DevShared>,
    cancel: CancellationToken,
    task: std::sync::Mutex<Option<JoinHandle<()>>>,
    next_id: AtomicU64,
}

impl DevSession {
    fn info(&self) -> DevSessionInfo {
        self.shared.with(|s| DevSessionInfo {
            session_id: self.session_id.clone(),
            udid: self.udid.clone(),
            app_id: s.app_id.clone(),
            vm_service_uri: s.vm_service_uri.clone(),
            started: s.started,
            ended: s.ended,
        })
    }

    fn take_task(&self) -> Option<JoinHandle<()>> {
        match self.task.lock() {
            Ok(mut g) => g.take(),
            Err(p) => p.into_inner().take(),
        }
    }
}

/// The remote script that runs `flutter run --machine` reading from a FIFO.
#[allow(clippy::too_many_arguments)]
pub fn dev_run_script(
    workspace: &str,
    fifo: &str,
    pidfile: &str,
    udid: &str,
    configuration: BuildConfiguration,
    flavor: Option<&str>,
    extra_args: &[String],
    caches: Option<&crate::remote::CacheDirs>,
) -> String {
    let f = sh_quote(fifo);
    let p = sh_quote(pidfile);
    let mut cmd = format!(
        "flutter run --machine -d {} {}",
        sh_quote(udid),
        configuration.flutter_flag()
    );
    if let Some(fl) = flavor.filter(|f| !f.is_empty()) {
        cmd.push_str(&format!(" --flavor {}", sh_quote(fl)));
    }
    for a in extra_args {
        cmd.push(' ');
        cmd.push_str(&sh_quote(a));
    }
    format!(
        "{pre}{pid}cd {ws}\n\
         rm -f {f}\nmkfifo {f}\n\
         ( while :; do sleep 3600; done ) > {f} &\n\
         HOLD=$!\n\
         cleanup() {{ kill $HOLD 2>/dev/null || true; rm -f {f} {p}; }}\n\
         trap cleanup EXIT\n\
         trap 'cleanup; exit 143' TERM INT HUP\n\
         {cmd} < {f}\n",
        pre = preamble(caches),
        pid = pidfile_line(pidfile),
        ws = remote_path(workspace),
    )
}

/// Remote script writing one request line into the session FIFO.
pub fn fifo_write_script(fifo: &str, line: &str) -> String {
    let f = sh_quote(fifo);
    format!("[ -p {f} ] || {{ echo 'winios: dev session FIFO missing' >&2; exit 3; }}\nprintf '%s\\n' {} > {f}\n", sh_quote(line))
}

async fn reader_task(
    mut stream: LineStream,
    shared: Arc<DevShared>,
    bus: EventBus,
    session_id: String,
    cancel: CancellationToken,
) {
    let code = loop {
        let next = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                stream.cancel();
                break None;
            }
            n = stream.next_line() => n,
        };
        match next {
            Some(StreamLine::Stdout(l)) => {
                bus.publish(AppEvent::BuildLog(BuildLogLine {
                    build_id: session_id.clone(),
                    line: l.clone(),
                    is_stderr: false,
                }));
                shared.apply_line(&l);
            }
            Some(StreamLine::Stderr(l)) => {
                let is_stderr = true;
                bus.publish(AppEvent::BuildLog(BuildLogLine {
                    build_id: session_id.clone(),
                    line: l.clone(),
                    is_stderr,
                }));
                shared.apply_line(&l);
            }
            Some(StreamLine::Exit(code)) => break code,
            None => break None,
        }
    };
    tracing::info!(%session_id, ?code, "flutter dev session ended");
    shared.mark_ended(code);
}

fn dev_err(stage: &str, detail: impl Into<String>) -> BuildError {
    BuildError::Failed {
        stage: stage.to_string(),
        detail: detail.into(),
    }
}

impl BuildPipeline {
    fn notify_dev(&self, level: NotificationLevel, title: &str, message: &str) {
        self.bus.publish(AppEvent::Notification(Notification {
            level,
            title: title.to_string(),
            message: message.to_string(),
        }));
    }

    /// Start `flutter run --machine -d <udid>` in the guest (debug mode) and wait
    /// until the app has started. Required before [`BuildPipeline::hot_reload`].
    pub async fn start_dev_session(&self, udid: &str) -> Result<DevSessionInfo> {
        self.start_dev_session_with(DevSessionOptions {
            udid: udid.to_string(),
            ..DevSessionOptions::default()
        })
        .await
    }

    /// [`BuildPipeline::start_dev_session`] with explicit options.
    #[tracing::instrument(skip(self, options), fields(udid = %options.udid))]
    pub async fn start_dev_session_with(
        &self,
        options: DevSessionOptions,
    ) -> Result<DevSessionInfo> {
        const STAGE: &str = "devSession";
        if options.udid.trim().is_empty() {
            return Err(BuildError::InvalidConfig("device UDID is required".into()));
        }
        let project_dir = options
            .project_dir
            .clone()
            .or_else(|| self.build.project_dir.clone())
            .ok_or(BuildError::NoProject)?;
        match tokio::fs::metadata(&project_dir).await {
            Ok(m) if m.is_dir() => {}
            _ => return Err(BuildError::ProjectNotFound(project_dir)),
        }

        let session_id = format!("dev-{}", generate_build_id());
        let fifo = format!("/tmp/winios-dev-{session_id}.fifo");
        let pidfile = format!("/tmp/winios-dev-{session_id}.pid");
        let cancel = CancellationToken::new();

        {
            let mut slot = self.dev.lock().await;
            if let Some(existing) = slot.as_ref() {
                if !existing.info().ended {
                    return Err(dev_err(
                        STAGE,
                        "a flutter dev session is already running; stop it first",
                    ));
                }
            }
            *slot = None;
        }

        let mut exec = Exec::new(
            self.runner.clone(),
            self.bus.clone(),
            session_id.clone(),
            cancel.clone(),
        );
        self.sync_sources(&mut exec, &project_dir).await?;

        let flavor = options
            .flavor
            .clone()
            .or_else(|| self.build.flutter_flavor.clone());
        let script = dev_run_script(
            &self.build.remote_workspace,
            &fifo,
            &pidfile,
            &options.udid,
            options.configuration,
            flavor.as_deref(),
            &options.extra_args,
            self.caches().as_ref(),
        );
        let stream = self.runner.stream(&ssh_spec(&self.vm, &script)).await?;
        let shared = Arc::new(DevShared::default());
        let task = tokio::spawn(reader_task(
            stream,
            shared.clone(),
            self.bus.clone(),
            session_id.clone(),
            cancel.clone(),
        ));
        let session = Arc::new(DevSession {
            session_id: session_id.clone(),
            udid: options.udid.clone(),
            fifo,
            pidfile,
            options: options.clone(),
            project_dir,
            shared: shared.clone(),
            cancel,
            task: std::sync::Mutex::new(Some(task)),
            next_id: AtomicU64::new(1),
        });
        *self.dev.lock().await = Some(session.clone());

        let outcome = shared
            .wait_for(Duration::from_secs(options.start_timeout_secs), |s| {
                if s.started {
                    Some(Ok(()))
                } else if s.ended {
                    Some(Err(()))
                } else {
                    None
                }
            })
            .await;
        match outcome {
            Some(Ok(())) => {
                let info = session.info();
                self.notify_dev(
                    NotificationLevel::Success,
                    "Flutter app started",
                    &format!("Hot reload ready on {}", options.udid),
                );
                tracing::info!(%session_id, app_id = ?info.app_id, "dev session started");
                Ok(info)
            }
            Some(Err(())) => {
                let (code, stop_err) = shared.with(|s| (s.exit_code, s.stop_error.clone()));
                self.stop_dev_session().await?;
                Err(dev_err(
                    STAGE,
                    format!(
                        "flutter run exited before the app started (code {code:?}){}\n{}",
                        stop_err.map(|e| format!(": {e}")).unwrap_or_default(),
                        shared.tail_text()
                    ),
                ))
            }
            None => {
                self.stop_dev_session().await?;
                Err(dev_err(
                    STAGE,
                    format!(
                        "timed out after {}s waiting for the app to start\n{}",
                        options.start_timeout_secs,
                        shared.tail_text()
                    ),
                ))
            }
        }
    }

    /// Snapshot of the current dev session, if any.
    pub async fn dev_session(&self) -> Option<DevSessionInfo> {
        self.dev.lock().await.as_ref().map(|s| s.info())
    }

    /// Stop the dev session (sends `app.stop`, then kills the remote process group).
    /// Succeeds when no session is running.
    #[tracing::instrument(skip(self))]
    pub async fn stop_dev_session(&self) -> Result<()> {
        let Some(session) = self.dev.lock().await.take() else {
            return Ok(());
        };
        let info = session.info();
        if let (Some(app_id), false) = (info.app_id.as_deref(), info.ended) {
            let id = session.next_id.fetch_add(1, Ordering::SeqCst);
            let script = fifo_write_script(&session.fifo, &app_stop_request(id, app_id));
            match self
                .runner
                .run(&ssh_spec(&self.vm, &script).timeout(Duration::from_secs(20)))
                .await
            {
                Ok(_) => {
                    session
                        .shared
                        .wait_for(Duration::from_secs(10), |s| s.ended.then_some(()))
                        .await;
                }
                Err(e) => tracing::debug!(%e, "app.stop failed"),
            }
        }
        session.cancel.cancel();
        self.kill_remote(&session.pidfile).await;
        if let Some(task) = session.take_task() {
            if tokio::time::timeout(Duration::from_secs(10), task)
                .await
                .is_err()
            {
                tracing::warn!(session_id = %session.session_id, "dev session reader did not stop in time");
            }
        }
        session.shared.mark_ended(None);
        tracing::info!(session_id = %session.session_id, "dev session stopped");
        Ok(())
    }

    /// Shared implementation of hot reload / hot restart.
    pub(crate) async fn dev_restart(&self, full_restart: bool) -> Result<()> {
        let stage = if full_restart {
            "hotRestart"
        } else {
            "hotReload"
        };
        let session = self.dev.lock().await.clone();
        let Some(session) = session.filter(|s| !s.info().ended) else {
            return Err(dev_err(
                stage,
                "no active flutter dev session (call start_dev_session first)",
            ));
        };
        let Some(app_id) = session.info().app_id.filter(|_| session.info().started) else {
            return Err(dev_err(stage, "the Flutter app has not started yet"));
        };

        if session.options.sync_before_reload {
            let mut exec = Exec::new(
                self.runner.clone(),
                self.bus.clone(),
                session.session_id.clone(),
                session.cancel.child_token(),
            );
            self.sync_sources(&mut exec, &session.project_dir).await?;
        }

        let id = session.next_id.fetch_add(1, Ordering::SeqCst);
        let request = app_restart_request(id, &app_id, full_restart);
        let spec = ssh_spec(&self.vm, &fifo_write_script(&session.fifo, &request))
            .timeout(Duration::from_secs(30));
        let out = self.runner.run(&spec).await?;
        if !out.success() {
            return Err(dev_err(
                stage,
                format!(
                    "could not send the request to flutter: {}",
                    out.stderr.trim()
                ),
            ));
        }

        let timeout = Duration::from_secs(session.options.request_timeout_secs);
        let response = session
            .shared
            .wait_for(timeout, |s| {
                if let Some(r) = s.responses.remove(&id) {
                    Some(Ok(r))
                } else if s.ended {
                    Some(Err(()))
                } else {
                    None
                }
            })
            .await;
        match response {
            Some(Ok(r)) => match r.outcome() {
                Ok(msg) => {
                    let title = if full_restart {
                        "Hot restart"
                    } else {
                        "Hot reload"
                    };
                    self.notify_dev(
                        NotificationLevel::Info,
                        title,
                        if msg.is_empty() { "done" } else { &msg },
                    );
                    tracing::info!(%stage, %msg, "flutter request succeeded");
                    Ok(())
                }
                Err(msg) => Err(dev_err(stage, msg)),
            },
            Some(Err(())) => Err(dev_err(stage, "the flutter dev session ended")),
            None => Err(dev_err(
                stage,
                format!("no response from flutter within {}s", timeout.as_secs()),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_script_shape() {
        let s = dev_run_script(
            "/Users/u/ws",
            "/tmp/winios-dev-x.fifo",
            "/tmp/winios-dev-x.pid",
            "00008110-001A2B3C4D5E801E",
            BuildConfiguration::Debug,
            Some("dev"),
            &["--dart-define=X=1".into()],
            None,
        );
        assert!(s.contains("mkfifo /tmp/winios-dev-x.fifo"));
        assert!(s.contains("( while :; do sleep 3600; done ) > /tmp/winios-dev-x.fifo &"));
        assert!(s.contains("flutter run --machine -d 00008110-001A2B3C4D5E801E --debug --flavor dev --dart-define=X=1 < /tmp/winios-dev-x.fifo"));
        assert!(s.contains("echo $$ > /tmp/winios-dev-x.pid"));
        assert!(s.contains("trap cleanup EXIT"));
    }

    #[test]
    fn fifo_write() {
        let s = fifo_write_script("/tmp/f.fifo", r#"[{"id":1,"method":"app.restart"}]"#);
        assert!(s.contains(r#"printf '%s\n' '[{"id":1,"method":"app.restart"}]' > /tmp/f.fifo"#));
        assert!(s.contains("[ -p /tmp/f.fifo ]"));
    }

    #[tokio::test]
    async fn shared_state_tracks_fixture() {
        let shared = DevShared::default();
        for l in include_str!("../tests/fixtures/flutter_machine.jsonl")
            .lines()
            .take(8)
        {
            shared.apply_line(l);
        }
        shared.with(|s| {
            assert!(s.started);
            assert_eq!(
                s.app_id.as_deref(),
                Some("5b7a1c2e-1111-4a2b-9c3d-abcdef012345")
            );
            assert_eq!(
                s.vm_service_uri.as_deref(),
                Some("ws://127.0.0.1:52345/abcDEF=/ws")
            );
            assert_eq!(s.tail.len(), 2);
        });
        let got = shared
            .wait_for(Duration::from_millis(50), |s| s.responses.remove(&1))
            .await;
        assert!(got.is_none());
        shared.apply_line(r#"[{"id":1,"result":{"code":0,"message":"ok"}}]"#);
        let got = shared
            .wait_for(Duration::from_millis(50), |s| s.responses.remove(&1))
            .await
            .unwrap();
        assert_eq!(got.outcome().unwrap(), "ok");
        shared.mark_ended(Some(0));
        assert!(shared.with(|s| s.ended && !s.started));
    }
}
