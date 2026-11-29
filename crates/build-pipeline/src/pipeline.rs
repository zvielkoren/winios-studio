//! The remote build flow behind [`BuildPipeline::build_with_cancel`].
//!
//! Stages (each transition published as `AppEvent::BuildProgress`, validated by
//! [`BuildStage::can_transition_to`]; every raw tool line published as
//! `AppEvent::BuildLog`):
//!
//! 1. **SyncingSources** — `tar` the host project (excluding `build/`,
//!    `.dart_tool/`, `Pods/`, `.git/`), move it to the guest (shared folder when
//!    configured, else `scp`), unpack and `rsync --delete` it into
//!    `remote_workspace`. Skipped when the project already *is* the workspace
//!    through the shared folder.
//! 2. **ResolvingDependencies** — `flutter pub get`; `pod install` only when the
//!    Podfile / Podfile.lock fingerprint changed or `Pods/` is out of sync;
//!    `xcodebuild -resolvePackageDependencies` for Xcode projects.
//! 3. **Compiling → Linking → Archiving → Exporting** — `flutter build ipa` or
//!    `xcodebuild archive` + `-exportArchive`, driven by the [`crate::progress`]
//!    parser.
//! 4. The `.ipa` is copied back to `%LOCALAPPDATA%\WinIOS-Studio\artifacts\<build_id>\`.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::Utc;
use tokio_util::sync::CancellationToken;
use winios_core::{
    AppEvent, BuildLogLine, BuildProgress, BuildStage, CommandOutput, CommandSpec, CoreError,
    EventBus, Notification, NotificationLevel, SharedRunner, StreamLine,
};

use crate::export_options::{is_known_export_method, ExportOptions};
use crate::progress::{DiagnosticCollector, ProgressParser, ProgressTracker, ProgressUpdate};
use crate::project::{
    choose_xcode_container, is_valid_build_id, list_project_entries, map_remote_to_host,
    read_pod_fingerprint, SharedFolder, XcodeContainer,
};
use crate::remote::{
    extract_script, kill_group_script, pidfile_line, posix_join, preamble, remote_path,
    scp_download_spec, scp_upload_spec, sh_quote, ssh_spec, tar_create_spec, CacheDirs,
    SHORT_TIMEOUT,
};
use crate::{
    BuildArtifact, BuildConfiguration, BuildError, BuildKind, BuildPipeline, BuildRequest, Result,
};

/// Number of trailing output lines kept for error messages.
const TAIL_LINES: usize = 30;

/// Stable lower-camel name of a stage (matches the JSON/IPC representation).
pub fn stage_name(stage: BuildStage) -> String {
    serde_json::to_value(stage)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{stage:?}"))
}

/// Flag passed to `flutter build ipa` / name passed to `xcodebuild -configuration`.
impl BuildConfiguration {
    /// `--debug` / `--profile` / `--release`.
    pub fn flutter_flag(self) -> &'static str {
        match self {
            BuildConfiguration::Debug => "--debug",
            BuildConfiguration::Profile => "--profile",
            BuildConfiguration::Release => "--release",
        }
    }

    /// `Debug` / `Profile` / `Release`.
    pub fn xcode_name(self) -> &'static str {
        match self {
            BuildConfiguration::Debug => "Debug",
            BuildConfiguration::Profile => "Profile",
            BuildConfiguration::Release => "Release",
        }
    }
}

/// Runs commands for one build / dev session, publishing every output line as
/// `AppEvent::BuildLog` and honouring cancellation.
#[derive(Debug)]
pub(crate) struct Exec {
    pub runner: SharedRunner,
    pub bus: EventBus,
    pub id: String,
    pub cancel: CancellationToken,
    tail: VecDeque<String>,
}

impl Exec {
    pub fn new(runner: SharedRunner, bus: EventBus, id: String, cancel: CancellationToken) -> Self {
        Self {
            runner,
            bus,
            id,
            cancel,
            tail: VecDeque::with_capacity(TAIL_LINES),
        }
    }

    pub fn log(&mut self, line: &str, is_stderr: bool) {
        self.bus.publish(AppEvent::BuildLog(BuildLogLine {
            build_id: self.id.clone(),
            line: line.to_string(),
            is_stderr,
        }));
        if self.tail.len() >= TAIL_LINES {
            self.tail.pop_front();
        }
        self.tail.push_back(line.to_string());
    }

    pub(crate) fn tail_text(&self) -> String {
        self.tail
            .iter()
            .rev()
            .filter(|l| !l.trim().is_empty())
            .take(8)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Error for a failed step, including the last output lines.
    pub fn failed(&self, stage: &str, what: &str) -> BuildError {
        let tail = self.tail_text();
        BuildError::Failed {
            stage: stage.to_string(),
            detail: if tail.is_empty() {
                what.to_string()
            } else {
                format!("{what}\n{tail}")
            },
        }
    }

    /// Run to completion (cancellable), log its output, require exit code 0.
    pub async fn run(&mut self, spec: &CommandSpec, stage: &str) -> Result<CommandOutput> {
        let out = self.run_unchecked(spec).await?;
        if out.success() {
            Ok(out)
        } else {
            let what = ssh_unreachable(&spec.program, out.code, &self.tail_text())
                .unwrap_or_else(|| format!("`{}` {}", spec.program, describe_exit(out.code)));
            Err(self.failed(stage, &what))
        }
    }

    /// Run to completion (cancellable) and log its output; non-zero exit is not an error.
    pub async fn run_unchecked(&mut self, spec: &CommandSpec) -> Result<CommandOutput> {
        let out = tokio::select! {
            biased;
            () = self.cancel.cancelled() => return Err(BuildError::Cancelled),
            r = self.runner.run(spec) => r?,
        };
        for l in out.stdout.lines() {
            self.log(l, false);
        }
        for l in out.stderr.lines() {
            self.log(l, true);
        }
        Ok(out)
    }

    /// Stream a process line by line, calling `on_line(line, is_stderr)` for each.
    /// Returns the exit code (`None` if killed / unknown).
    pub async fn stream<F>(&mut self, spec: &CommandSpec, mut on_line: F) -> Result<Option<i32>>
    where
        F: FnMut(&str, bool),
    {
        let mut stream = tokio::select! {
            biased;
            () = self.cancel.cancelled() => return Err(BuildError::Cancelled),
            r = self.runner.stream(spec) => r?,
        };
        loop {
            let next = tokio::select! {
                biased;
                () = self.cancel.cancelled() => {
                    stream.cancel();
                    return Err(BuildError::Cancelled);
                }
                n = stream.next_line() => n,
            };
            match next {
                Some(StreamLine::Stdout(l)) => {
                    self.log(&l, false);
                    on_line(&l, false);
                }
                Some(StreamLine::Stderr(l)) => {
                    self.log(&l, true);
                    on_line(&l, true);
                }
                Some(StreamLine::Exit(code)) => return Ok(code),
                None => return Ok(None),
            }
        }
    }
}

/// Artifact facts announced by the tool output.
#[derive(Debug, Default, Clone)]
struct Hints {
    ipa_path: Option<String>,
    ipa_dir: Option<String>,
    bundle_id: Option<String>,
}

/// Stage / percent / diagnostics state of one build.
#[derive(Debug)]
struct Progress {
    bus: EventBus,
    build_id: String,
    tracker: ProgressTracker,
    parser: ProgressParser,
    diags: DiagnosticCollector,
    hints: Hints,
    remote_workspace: String,
    project_dir: PathBuf,
    failure_marker: bool,
}

impl Progress {
    fn publish(&self, u: ProgressUpdate) {
        self.bus.publish(AppEvent::BuildProgress(BuildProgress {
            build_id: self.build_id.clone(),
            stage: u.stage,
            percent: u.percent,
            message: u.message,
            timestamp: Utc::now(),
        }));
    }

    fn publish_current(&self, message: &str) {
        self.publish(ProgressUpdate {
            stage: self.tracker.stage(),
            percent: Some(self.tracker.percent()),
            message: message.to_string(),
        });
    }

    fn enter(&mut self, stage: BuildStage, message: impl Into<String>) {
        let message = message.into();
        let from = self.tracker.stage();
        match self.tracker.transition(stage, message) {
            Some(u) => self.publish(u),
            None if from != stage => tracing::warn!(
                build_id = %self.build_id,
                ?from,
                to = ?stage,
                "ignoring invalid build stage transition"
            ),
            None => {}
        }
    }

    fn push_diag(&mut self, mut d: crate::BuildDiagnostic) {
        if let Some(f) = &d.file {
            d.host_file = map_remote_to_host(f, &self.remote_workspace, &self.project_dir);
        }
        self.diags.push(d);
    }

    fn handle_line(&mut self, line: &str) {
        let parsed = self.parser.feed(line);
        for d in parsed.diagnostics.iter().cloned() {
            self.push_diag(d);
        }
        if parsed.failure {
            self.failure_marker = true;
        }
        if let Some(p) = &parsed.ipa_path {
            self.hints.ipa_path = Some(p.clone());
        }
        if let Some(p) = &parsed.ipa_dir {
            if p.ends_with(".ipa") {
                self.hints.ipa_path = Some(p.clone());
            } else {
                self.hints.ipa_dir = Some(p.clone());
            }
        }
        if let Some(b) = &parsed.bundle_id {
            self.hints.bundle_id.get_or_insert_with(|| b.clone());
        }
        if let Some(u) = self.tracker.apply(&parsed) {
            self.publish(u);
        }
    }

    fn finish_stream(&mut self) {
        if let Some(d) = self.parser.finish() {
            self.push_diag(d);
        }
    }

    /// Error describing a failed parsed step.
    fn step_error(&self, exec: &Exec, stage: &str, what: &str) -> BuildError {
        if self.diags.error_count() > 0 {
            BuildError::Compilation {
                stage: stage.to_string(),
                diagnostics: self.diags.items().to_vec(),
            }
        } else {
            exec.failed(stage, what)
        }
    }
}

/// Parse the `WINIOS_IPA=` / `WINIOS_BUNDLE=` lines printed by the locate script.
pub fn parse_locate_output(stdout: &str) -> (Option<String>, Option<String>) {
    let mut ipa = None;
    let mut bundle = None;
    for line in stdout.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("WINIOS_IPA=") {
            if !v.trim().is_empty() {
                ipa = Some(v.trim().to_string());
            }
        } else if let Some(v) = line.strip_prefix("WINIOS_BUNDLE=") {
            let v = v.trim();
            if !v.is_empty() && !v.contains(' ') {
                bundle = Some(v.to_string());
            }
        }
    }
    (ipa, bundle)
}

/// Safe local file name for a remote `.ipa` path.
pub fn local_ipa_name(remote: &str) -> String {
    let name = remote.rsplit('/').next().unwrap_or("");
    let ok = name.ends_with(".ipa")
        && name.len() > 4
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_. ".contains(c));
    if ok {
        name.to_string()
    } else {
        "app.ipa".to_string()
    }
}

/// Script fragment running `pod install` in the current directory only when
/// needed. The host-computed fingerprint is stored in `Pods/.winios-podhash`.
pub fn pod_gate_script(fingerprint: &str) -> String {
    let fp = sh_quote(fingerprint);
    format!(
        "if [ ! -d Pods ] || [ ! -f Pods/Manifest.lock ] \
|| {{ [ -f Podfile.lock ] && ! cmp -s Podfile.lock Pods/Manifest.lock; }} \
|| [ \"$(cat Pods/.winios-podhash 2>/dev/null)\" != {fp} ]; then\n\
  echo \"winios: Podfile changed, running pod install\"\n\
  pod install\n\
  echo {fp} > Pods/.winios-podhash\n\
else\n\
  echo \"winios: Podfile unchanged, skipping pod install\"\n\
fi\n"
    )
}

/// Inputs shared by the remote script builders.
#[derive(Debug, Clone)]
pub struct ScriptContext {
    pub workspace: String,
    pub pidfile: String,
    pub caches: Option<CacheDirs>,
}

impl ScriptContext {
    fn header(&self) -> String {
        format!(
            "{}{}cd {}\n",
            preamble(self.caches.as_ref()),
            pidfile_line(&self.pidfile),
            remote_path(&self.workspace)
        )
    }
}

/// Dependency-resolution script for a Flutter project.
pub fn flutter_deps_script(
    ctx: &ScriptContext,
    clean: bool,
    pod_fingerprint: Option<&str>,
) -> String {
    let mut s = ctx.header();
    if clean {
        s.push_str("flutter clean\n");
    }
    s.push_str("flutter pub get\n");
    if let Some(fp) = pod_fingerprint {
        s.push_str("cd ios\n");
        s.push_str(&pod_gate_script(fp));
        s.push_str("cd ..\n");
    }
    s
}

/// `flutter build ipa` script.
pub fn flutter_build_script(
    ctx: &ScriptContext,
    configuration: BuildConfiguration,
    flavor: Option<&str>,
    export_method: &str,
    extra_args: &[String],
) -> String {
    let mut cmd = vec![
        "flutter".to_string(),
        "build".into(),
        "ipa".into(),
        configuration.flutter_flag().into(),
        "--export-method".into(),
        sh_quote(export_method),
    ];
    if let Some(f) = flavor.filter(|f| !f.is_empty()) {
        cmd.push("--flavor".into());
        cmd.push(sh_quote(f));
    }
    cmd.extend(extra_args.iter().map(|a| sh_quote(a)));
    format!("{}rm -rf build/ios/ipa\n{}\n", ctx.header(), cmd.join(" "))
}

fn xcode_target_args(c: &XcodeContainer, scheme: &str) -> String {
    format!(
        "{} {} -scheme {}",
        c.flag(),
        sh_quote(&c.path),
        sh_quote(scheme)
    )
}

fn spm_arg(caches: Option<&CacheDirs>) -> String {
    caches
        .map(|c| format!(" -clonedSourcePackagesDirPath {}", remote_path(&c.spm)))
        .unwrap_or_default()
}

/// Remote dir (relative to the workspace) for Xcode build products.
pub const XCODE_OUT_DIR: &str = "build/winios";

/// Dependency-resolution script for an Xcode project.
pub fn xcode_deps_script(
    ctx: &ScriptContext,
    container: &XcodeContainer,
    scheme: &str,
    configuration: BuildConfiguration,
    clean: bool,
    pod_fingerprint: Option<&str>,
) -> String {
    let mut s = ctx.header();
    if let Some(fp) = pod_fingerprint {
        let dir = if container.dir.is_empty() {
            "."
        } else {
            container.dir.as_str()
        };
        s.push_str(&format!("cd {}\n", sh_quote(dir)));
        s.push_str(&pod_gate_script(fp));
        s.push_str(&format!("cd {}\n", remote_path(&ctx.workspace)));
    }
    let target = xcode_target_args(container, scheme);
    if clean {
        s.push_str(&format!(
            "xcodebuild clean {target} -configuration {}\n",
            configuration.xcode_name()
        ));
    }
    s.push_str(&format!(
        "xcodebuild -resolvePackageDependencies {target}{}\n",
        spm_arg(ctx.caches.as_ref())
    ));
    s
}

/// `xcodebuild archive` script.
pub fn xcode_archive_script(
    ctx: &ScriptContext,
    container: &XcodeContainer,
    scheme: &str,
    configuration: BuildConfiguration,
    extra_args: &[String],
) -> String {
    let archive = format!("{XCODE_OUT_DIR}/{scheme}.xcarchive");
    let extra: String = extra_args
        .iter()
        .map(|a| format!(" {}", sh_quote(a)))
        .collect();
    format!(
        "{}mkdir -p {out}\nrm -rf {out}/export {a}\n\
         xcodebuild {target} -configuration {conf} -destination 'generic/platform=iOS' -archivePath {a}{spm}{extra} archive\n",
        ctx.header(),
        out = XCODE_OUT_DIR,
        a = sh_quote(&archive),
        target = xcode_target_args(container, scheme),
        conf = configuration.xcode_name(),
        spm = spm_arg(ctx.caches.as_ref()),
    )
}

/// `xcodebuild -exportArchive` script; writes `ExportOptions.plist` via heredoc.
pub fn xcode_export_script(ctx: &ScriptContext, scheme: &str, options: &ExportOptions) -> String {
    let archive = format!("{XCODE_OUT_DIR}/{scheme}.xcarchive");
    format!(
        "{}mkdir -p {out}\ncat > {out}/ExportOptions.plist <<'WINIOS_EOF'\n{plist}WINIOS_EOF\n\
         xcodebuild -exportArchive -archivePath {a} -exportPath {out}/export -exportOptionsPlist {out}/ExportOptions.plist\n",
        ctx.header(),
        out = XCODE_OUT_DIR,
        plist = options.to_plist_xml(),
        a = sh_quote(&archive),
    )
}

/// Script printing `WINIOS_IPA=<abs path>` and `WINIOS_BUNDLE=<id>`.
pub fn locate_script(
    workspace: &str,
    pidfile: &str,
    ipa_hint: Option<&str>,
    ipa_dir: &str,
    archive_glob: &str,
) -> String {
    let hint = ipa_hint
        .map(|h| {
            let q = sh_quote(h);
            format!("if [ -f {q} ]; then IPA={q}; fi\n")
        })
        .unwrap_or_default();
    format!(
        "cd {ws}\nIPA=\"\"\n{hint}\
         if [ -z \"$IPA\" ]; then IPA=$(ls -t {dir}/*.ipa 2>/dev/null | head -n 1 || true); fi\n\
         case \"$IPA\" in /*) ;; ?*) IPA=\"$PWD/$IPA\" ;; esac\n\
         echo \"WINIOS_IPA=$IPA\"\n\
         for a in {glob}; do if [ -f \"$a/Info.plist\" ]; then echo \"WINIOS_BUNDLE=$(/usr/libexec/PlistBuddy -c 'Print :ApplicationProperties:CFBundleIdentifier' \"$a/Info.plist\" 2>/dev/null || true)\"; break; fi; done\n\
         rm -f {pid}\n",
        ws = remote_path(workspace),
        dir = sh_quote(ipa_dir),
        glob = archive_glob,
        pid = sh_quote(pidfile),
    )
}

/// Remote pidfile of a build.
pub fn build_pidfile(build_id: &str) -> String {
    format!("/tmp/winios-build-{build_id}.pid")
}

impl BuildPipeline {
    pub(crate) fn caches(&self) -> Option<CacheDirs> {
        self.build
            .persist_dependency_caches
            .then(CacheDirs::default_remote)
    }

    pub(crate) fn shared_folder(&self) -> Option<SharedFolder> {
        // A remote Mac cannot mount the 9p share; sources go over scp instead.
        let host = self.vm.active_shared_host_dir()?.to_path_buf();
        let guest = self.vm.shared_guest_dir.trim();
        if guest.is_empty() {
            return None;
        }
        Some(SharedFolder {
            host,
            guest: guest.to_string(),
        })
    }

    /// Root under which per-build artifact folders are created.
    pub fn artifacts_root(&self) -> Result<PathBuf> {
        match &self.artifacts_dir {
            Some(d) => Ok(d.clone()),
            None => Ok(winios_core::paths::local_data_dir()?.join("artifacts")),
        }
    }

    fn local_staging_root(&self) -> Result<PathBuf> {
        match &self.staging_dir {
            Some(d) => Ok(d.clone()),
            None => Ok(winios_core::paths::cache_dir()?.join("build-staging")),
        }
    }

    /// Mirror `project_dir` into `remote_workspace` (see module docs).
    pub(crate) async fn sync_sources(&self, exec: &mut Exec, project_dir: &Path) -> Result<()> {
        const STAGE: &str = "syncingSources";
        let ws = self.build.remote_workspace.clone();
        let shared = self.shared_folder();
        if let Some(sf) = &shared {
            if sf.is_same_dir(project_dir, &ws) {
                exec.log(
                    "winios: project is the shared remote workspace; no sync needed",
                    false,
                );
                return Ok(());
            }
        }
        let name = format!("{}.tgz", exec.id);
        let (local_dir, remote_archive) = match &shared {
            Some(sf) => (
                sf.host.join(".winios-staging"),
                posix_join(&sf.guest, &format!(".winios-staging/{name}")),
            ),
            None => (self.local_staging_root()?, format!("/tmp/winios-{name}")),
        };
        tokio::fs::create_dir_all(&local_dir).await?;
        let local_archive = local_dir.join(&name);

        let result = async {
            exec.run(&tar_create_spec(project_dir, &local_archive), STAGE)
                .await?;
            if shared.is_none() {
                exec.run(
                    &scp_upload_spec(&self.vm, &local_dir, &name, &remote_archive),
                    STAGE,
                )
                .await?;
            }
            let staging = format!("/tmp/winios-src-{}", exec.id);
            exec.run(
                &ssh_spec(&self.vm, &extract_script(&remote_archive, &ws, &staging))
                    .timeout(crate::remote::TRANSFER_TIMEOUT),
                STAGE,
            )
            .await?;
            Ok::<(), BuildError>(())
        }
        .await;

        if let Err(e) = tokio::fs::remove_file(&local_archive).await {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::debug!(%e, path = %local_archive.display(), "could not remove staging archive");
            }
        }
        result
    }

    /// Best-effort: kill the remote process group recorded in `pidfile`.
    pub(crate) async fn kill_remote(&self, pidfile: &str) {
        let spec = ssh_spec(&self.vm, &kill_group_script(pidfile)).timeout(Duration::from_secs(20));
        match self.runner.run(&spec).await {
            Ok(out) if out.success() => {}
            Ok(out) => tracing::debug!(code = ?out.code, "remote kill returned non-zero"),
            Err(e) => tracing::debug!(%e, "remote kill failed"),
        }
    }

    /// Build with a caller-chosen `build_id` (so the UI can subscribe to its events
    /// before the build starts). `build_id` must match `[A-Za-z0-9_-]{1,64}`.
    #[tracing::instrument(skip(self, request, cancel), fields(kind = ?request.kind))]
    pub async fn build_with_id(
        &self,
        request: BuildRequest,
        build_id: String,
        cancel: CancellationToken,
    ) -> Result<BuildArtifact> {
        if !is_valid_build_id(&build_id) {
            return Err(BuildError::InvalidConfig(format!(
                "invalid build id `{build_id}` (allowed: A-Z a-z 0-9 - _, max 64 chars)"
            )));
        }
        let _guard = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(BuildError::Cancelled),
            g = self.build_lock.lock() => g,
        };
        let started = Instant::now();
        let mut exec = Exec::new(
            self.runner.clone(),
            self.bus.clone(),
            build_id.clone(),
            cancel.clone(),
        );
        let mut progress = Progress {
            bus: self.bus.clone(),
            build_id: build_id.clone(),
            tracker: ProgressTracker::new(),
            parser: ProgressParser::new(),
            diags: DiagnosticCollector::new(),
            hints: Hints::default(),
            remote_workspace: self.build.remote_workspace.clone(),
            project_dir: PathBuf::new(),
            failure_marker: false,
        };
        progress.publish_current("Build queued");
        tracing::info!(%build_id, "build started");

        let result = self
            .run_build(&mut exec, &mut progress, &request, started)
            .await;
        let pidfile = build_pidfile(&build_id);
        match result {
            Ok(artifact) => {
                progress.enter(
                    BuildStage::Completed,
                    format!("Build completed: {}", artifact.ipa_path.display()),
                );
                self.notify(
                    NotificationLevel::Success,
                    "Build succeeded",
                    &artifact.ipa_path.display().to_string(),
                );
                tracing::info!(%build_id, ipa = %artifact.ipa_path.display(), ms = artifact.duration_ms, "build completed");
                Ok(artifact)
            }
            Err(BuildError::Cancelled) | Err(BuildError::Core(CoreError::Cancelled)) => {
                self.kill_remote(&pidfile).await;
                progress.enter(BuildStage::Cancelled, "Build cancelled");
                self.notify(NotificationLevel::Warning, "Build cancelled", &build_id);
                tracing::info!(%build_id, "build cancelled");
                Err(BuildError::Cancelled)
            }
            Err(e) => {
                progress.enter(BuildStage::Failed, e.to_string());
                self.notify(NotificationLevel::Error, "Build failed", &e.to_string());
                tracing::warn!(%build_id, error = %e, "build failed");
                Err(e)
            }
        }
    }

    fn notify(&self, level: NotificationLevel, title: &str, message: &str) {
        self.bus.publish(AppEvent::Notification(Notification {
            level,
            title: title.to_string(),
            message: message.to_string(),
        }));
    }

    async fn run_build(
        &self,
        exec: &mut Exec,
        progress: &mut Progress,
        request: &BuildRequest,
        started: Instant,
    ) -> Result<BuildArtifact> {
        // ---- validate ----------------------------------------------------------
        let project_dir = request
            .project_dir
            .clone()
            .or_else(|| self.build.project_dir.clone())
            .ok_or(BuildError::NoProject)?;
        let project_dir = resolve_project_root(&project_dir, request.kind).await;
        match tokio::fs::metadata(&project_dir).await {
            Ok(m) if m.is_dir() => {}
            _ => return Err(BuildError::ProjectNotFound(project_dir)),
        }
        progress.project_dir = project_dir.clone();
        let export_method = self.build.export_method.trim().to_string();
        if !is_known_export_method(&export_method) {
            return Err(BuildError::InvalidConfig(format!(
                "unknown export method `{export_method}` (expected development, ad-hoc, app-store or enterprise)"
            )));
        }
        if self.build.remote_workspace.trim().is_empty() {
            return Err(BuildError::InvalidConfig(
                "build.remoteWorkspace is empty".into(),
            ));
        }

        let (container, scheme, pod_fp) = match request.kind {
            BuildKind::Flutter => {
                if request.configuration == BuildConfiguration::Debug {
                    tracing::warn!("`flutter build ipa --debug` is not supported by all Flutter versions; prefer profile/release");
                }
                let fp = read_pod_fingerprint(&project_dir.join("ios")).await?;
                (None, None, fp)
            }
            BuildKind::Xcode => {
                let entries = list_project_entries(&project_dir).await?;
                let container = choose_xcode_container(&entries).ok_or_else(|| {
                    BuildError::InvalidConfig(format!(
                        "no .xcworkspace or .xcodeproj found in {} or its ios/ folder",
                        project_dir.display()
                    ))
                })?;
                let scheme = self
                    .build
                    .scheme
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| container.name.clone());
                let fp = if container.has_podfile {
                    read_pod_fingerprint(&crate::project::join_posix(&project_dir, &container.dir))
                        .await?
                } else {
                    None
                };
                (Some(container), Some(scheme), fp)
            }
        };

        let ctx = ScriptContext {
            workspace: self.build.remote_workspace.clone(),
            pidfile: build_pidfile(&exec.id),
            caches: self.caches(),
        };

        // ---- 1. sync -----------------------------------------------------------
        progress.enter(
            BuildStage::SyncingSources,
            format!("Syncing {} to {}", project_dir.display(), ctx.workspace),
        );
        self.sync_sources(exec, &project_dir).await?;

        // ---- 2. dependencies ---------------------------------------------------
        progress.enter(BuildStage::ResolvingDependencies, "Resolving dependencies");
        let deps_script = match (&container, &scheme) {
            (Some(c), Some(s)) => xcode_deps_script(
                &ctx,
                c,
                s,
                request.configuration,
                request.clean,
                pod_fp.as_deref(),
            ),
            _ => flutter_deps_script(&ctx, request.clean, pod_fp.as_deref()),
        };
        self.parsed_step(
            exec,
            progress,
            &ssh_spec(&self.vm, &deps_script),
            BuildStage::ResolvingDependencies,
        )
        .await?;

        // ---- 3. compile / archive / export --------------------------------------
        let (ipa_dir, archive_glob) = match (&container, &scheme) {
            (Some(c), Some(s)) => {
                progress.enter(BuildStage::Compiling, format!("xcodebuild archive ({s})"));
                let script =
                    xcode_archive_script(&ctx, c, s, request.configuration, &self.build.extra_args);
                self.parsed_step(
                    exec,
                    progress,
                    &ssh_spec(&self.vm, &script),
                    BuildStage::Compiling,
                )
                .await?;
                progress.enter(BuildStage::Archiving, "Archive created");
                progress.enter(
                    BuildStage::Exporting,
                    format!("Exporting IPA ({export_method})"),
                );
                let options =
                    ExportOptions::new(export_method.clone()).with_team_id(self.team_id.clone());
                let script = xcode_export_script(&ctx, s, &options);
                self.parsed_step(
                    exec,
                    progress,
                    &ssh_spec(&self.vm, &script),
                    BuildStage::Exporting,
                )
                .await?;
                (
                    format!("{XCODE_OUT_DIR}/export"),
                    sh_quote(&format!("{XCODE_OUT_DIR}/{s}.xcarchive")),
                )
            }
            _ => {
                progress.enter(BuildStage::Compiling, "flutter build ipa");
                let script = flutter_build_script(
                    &ctx,
                    request.configuration,
                    self.build.flutter_flavor.as_deref(),
                    &export_method,
                    &self.build.extra_args,
                );
                self.parsed_step(
                    exec,
                    progress,
                    &ssh_spec(&self.vm, &script),
                    BuildStage::Compiling,
                )
                .await?;
                let dir = progress
                    .hints
                    .ipa_dir
                    .clone()
                    .unwrap_or_else(|| "build/ios/ipa".to_string());
                (dir, "build/ios/archive/*.xcarchive".to_string())
            }
        };
        progress.enter(BuildStage::Exporting, "Collecting IPA");

        // ---- 4. locate + copy back ---------------------------------------------
        let script = locate_script(
            &ctx.workspace,
            &ctx.pidfile,
            progress.hints.ipa_path.as_deref(),
            &ipa_dir,
            &archive_glob,
        );
        let out = exec
            .run(
                &ssh_spec(&self.vm, &script).timeout(SHORT_TIMEOUT),
                "exporting",
            )
            .await?;
        let (remote_ipa, bundle) = parse_locate_output(&out.stdout);
        let remote_ipa = remote_ipa.ok_or_else(|| {
            exec.failed(
                "exporting",
                &format!("no .ipa found in {ipa_dir} after a successful build"),
            )
        })?;
        let ipa_path = self.copy_back(exec, &remote_ipa).await?;

        Ok(BuildArtifact {
            build_id: exec.id.clone(),
            ipa_path,
            bundle_id: progress.hints.bundle_id.clone().or(bundle),
            duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        })
    }

    /// Stream a remote step through the progress parser; fail on non-zero exit or
    /// on a definitive failure marker.
    async fn parsed_step(
        &self,
        exec: &mut Exec,
        progress: &mut Progress,
        spec: &CommandSpec,
        stage: BuildStage,
    ) -> Result<()> {
        progress.failure_marker = false;
        let code = exec
            .stream(spec, |line, _| progress.handle_line(line))
            .await?;
        progress.finish_stream();
        let name = stage_name(stage);
        if code != Some(0) {
            return Err(progress.step_error(
                exec,
                &name,
                &ssh_unreachable("ssh", code, &exec.tail_text())
                    .unwrap_or_else(|| format!("remote step {}", describe_exit(code))),
            ));
        }
        if progress.failure_marker {
            return Err(progress.step_error(exec, &name, "the build tool reported a failure"));
        }
        Ok(())
    }

    /// Copy the remote `.ipa` to `artifacts/<build_id>/`.
    async fn copy_back(&self, exec: &mut Exec, remote_ipa: &str) -> Result<PathBuf> {
        const STAGE: &str = "exporting";
        let dest_dir = self.artifacts_root()?.join(&exec.id);
        tokio::fs::create_dir_all(&dest_dir).await?;
        let name = local_ipa_name(remote_ipa);
        let dest = dest_dir.join(&name);

        if let Some(sf) = self.shared_folder() {
            let guest_dir = posix_join(&sf.guest, &format!(".winios-staging/{}", exec.id));
            let script = format!(
                "mkdir -p {d}\ncp {src} {d}/{n}\n",
                d = remote_path(&guest_dir),
                src = sh_quote(remote_ipa),
                n = sh_quote(&name)
            );
            exec.run(&ssh_spec(&self.vm, &script).timeout(SHORT_TIMEOUT), STAGE)
                .await?;
            let host_dir = sf.host.join(".winios-staging").join(&exec.id);
            let src = host_dir.join(&name);
            tokio::fs::copy(&src, &dest).await.map_err(|e| {
                exec.failed(
                    STAGE,
                    &format!(
                        "could not copy {} from the shared folder: {e}",
                        src.display()
                    ),
                )
            })?;
            if let Err(e) = tokio::fs::remove_dir_all(&host_dir).await {
                tracing::debug!(%e, "could not remove shared staging dir");
            }
        } else {
            exec.run(
                &scp_download_spec(&self.vm, remote_ipa, &dest_dir, &name),
                STAGE,
            )
            .await?;
        }

        match tokio::fs::metadata(&dest).await {
            Ok(m) if m.is_file() && m.len() > 0 => Ok(dest),
            _ => Err(exec.failed(
                STAGE,
                &format!("{} is missing or empty after copy", dest.display()),
            )),
        }
    }
}

/// Accept a `.xcodeproj` / `.xcworkspace` path or a Flutter app's `ios/` folder
/// as the project directory and resolve it to the real project root.
async fn resolve_project_root(dir: &Path, kind: BuildKind) -> PathBuf {
    let dir = crate::project::strip_xcode_container(dir);
    if kind == BuildKind::Flutter {
        if let Some(root) = crate::project::flutter_root_candidate(&dir) {
            if tokio::fs::try_exists(root.join("pubspec.yaml"))
                .await
                .unwrap_or(false)
            {
                tracing::info!(from = %dir.display(), to = %root.display(), "using Flutter project root");
                return root;
            }
        }
    }
    dir
}

/// `exited with code 1` / `was terminated by a signal`.
pub(crate) fn describe_exit(code: Option<i32>) -> String {
    match code {
        Some(c) => format!("exited with code {c}"),
        None => "was terminated before exiting".to_string(),
    }
}

/// Plain-language explanation when `ssh`/`scp` could not talk to macOS at all.
///
/// OpenSSH exits with 255 for connection-level failures. A fresh Docker-OSX VM
/// sits in the macOS installer with no sshd, so Docker accepts the TCP
/// connection and the client reports "Connection closed".
pub(crate) fn ssh_unreachable(program: &str, code: Option<i32>, output: &str) -> Option<String> {
    let stem = std::path::Path::new(program)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(program)
        .to_ascii_lowercase();
    if !matches!(stem.as_str(), "ssh" | "scp" | "rsync") || code != Some(255) {
        return None;
    }
    let lower = output.to_ascii_lowercase();
    let connection = [
        "connection closed",
        "connection refused",
        "connection reset",
        "connection timed out",
        "kex_exchange_identification",
        "no route to host",
        "could not resolve",
    ]
    .iter()
    .any(|m| lower.contains(m));
    if !connection && !lower.is_empty() {
        return None;
    }
    Some(
        "cannot reach macOS over SSH (the VM accepted the connection but no SSH server answered). \
         If this is a fresh VM, finish the macOS install in a VNC viewer at localhost:5999, \
         enable Remote Login (System Settings → General → Sharing) and retry"
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn explains_unreachable_ssh() {
        let msg = ssh_unreachable(
            r"C:\Windows\System32\OpenSSH\scp.exe",
            Some(255),
            r"C:\Windows\System32\OpenSSH\scp.exe: Connection closed",
        )
        .unwrap();
        assert!(msg.contains("localhost:5999"));
        assert!(ssh_unreachable("ssh", Some(255), "").is_some());
        assert!(ssh_unreachable("ssh", Some(255), "Permission denied (publickey)").is_none());
        assert!(ssh_unreachable("scp", Some(1), "Connection closed").is_none());
        assert!(ssh_unreachable("tar", Some(255), "Connection closed").is_none());
        assert_eq!(describe_exit(Some(255)), "exited with code 255");
        assert_eq!(describe_exit(None), "was terminated before exiting");
    }

    use super::*;
    use crate::project::XcodeContainerKind;

    fn ctx(caches: bool) -> ScriptContext {
        ScriptContext {
            workspace: "/Users/user/ws".into(),
            pidfile: "/tmp/winios-build-b1.pid".into(),
            caches: caches.then(CacheDirs::default_remote),
        }
    }

    fn container() -> XcodeContainer {
        XcodeContainer {
            kind: XcodeContainerKind::Workspace,
            path: "Demo.xcworkspace".into(),
            dir: String::new(),
            name: "Demo".into(),
            has_podfile: true,
        }
    }

    #[test]
    fn flutter_scripts() {
        let s = flutter_deps_script(&ctx(true), true, Some("abc"));
        assert!(s.contains("echo $$ > /tmp/winios-build-b1.pid"));
        assert!(s.contains("cd /Users/user/ws\nflutter clean\nflutter pub get\ncd ios\n"));
        assert!(s.contains("pod install"));
        assert!(s.contains("PUB_CACHE"));
        let s = flutter_deps_script(&ctx(false), false, None);
        assert!(!s.contains("pod install"));
        assert!(!s.contains("flutter clean"));
        assert!(!s.contains("CP_HOME_DIR"));

        let s = flutter_build_script(
            &ctx(true),
            BuildConfiguration::Release,
            Some("prod"),
            "ad-hoc",
            &[
                "--build-number=7".to_string(),
                "--dart-define=A=b c".to_string(),
            ],
        );
        assert!(s.contains("rm -rf build/ios/ipa\nflutter build ipa --release --export-method ad-hoc --flavor prod --build-number=7 '--dart-define=A=b c'\n"));
    }

    #[test]
    fn pod_gate_checks_hash_and_manifest() {
        let s = pod_gate_script("deadbeef");
        assert!(s.contains("cmp -s Podfile.lock Pods/Manifest.lock"));
        assert!(s.contains("!= deadbeef"));
        assert!(s.contains("echo deadbeef > Pods/.winios-podhash"));
        assert!(s.contains("skipping pod install"));
    }

    #[test]
    fn xcode_scripts() {
        let c = container();
        let s = xcode_deps_script(
            &ctx(true),
            &c,
            "Demo",
            BuildConfiguration::Release,
            true,
            Some("fp"),
        );
        assert!(s.contains("cd .\n"));
        assert!(s.contains(
            "xcodebuild clean -workspace Demo.xcworkspace -scheme Demo -configuration Release"
        ));
        assert!(s.contains("xcodebuild -resolvePackageDependencies -workspace Demo.xcworkspace -scheme Demo -clonedSourcePackagesDirPath \"$HOME\"/winios-cache/spm"));
        let clean_at = s.find("xcodebuild clean").unwrap();
        let pod_at = s.find("pod install").unwrap();
        assert!(pod_at < clean_at);

        let s = xcode_archive_script(&ctx(false), &c, "Demo", BuildConfiguration::Debug, &[]);
        assert!(s.contains("xcodebuild -workspace Demo.xcworkspace -scheme Demo -configuration Debug -destination 'generic/platform=iOS' -archivePath build/winios/Demo.xcarchive archive"));
        assert!(!s.contains("clonedSourcePackagesDirPath"));

        let s = xcode_export_script(&ctx(false), "Demo", &ExportOptions::new("development"));
        assert!(s.contains("cat > build/winios/ExportOptions.plist <<'WINIOS_EOF'\n<?xml"));
        assert!(s.contains("</plist>\nWINIOS_EOF\n"));
        assert!(s.contains("xcodebuild -exportArchive -archivePath build/winios/Demo.xcarchive -exportPath build/winios/export -exportOptionsPlist build/winios/ExportOptions.plist"));
    }

    #[test]
    fn locate() {
        let s = locate_script(
            "/ws",
            "/tmp/p.pid",
            Some("build/ios/ipa/Runner.ipa"),
            "build/ios/ipa",
            "build/ios/archive/*.xcarchive",
        );
        assert!(
            s.contains("if [ -f build/ios/ipa/Runner.ipa ]; then IPA=build/ios/ipa/Runner.ipa; fi")
        );
        assert!(s.contains("ls -t build/ios/ipa/*.ipa"));
        assert!(s.contains("for a in build/ios/archive/*.xcarchive; do"));
        assert_eq!(
            parse_locate_output(
                "noise\nWINIOS_IPA=/ws/build/ios/ipa/Runner.ipa\nWINIOS_BUNDLE=com.example.app\n"
            ),
            (
                Some("/ws/build/ios/ipa/Runner.ipa".into()),
                Some("com.example.app".into())
            )
        );
        assert_eq!(
            parse_locate_output("WINIOS_IPA=\nWINIOS_BUNDLE=Print: Entry, \":x\", Does Not Exist"),
            (None, None)
        );
    }

    #[test]
    fn ipa_names() {
        assert_eq!(local_ipa_name("/ws/build/ios/ipa/Runner.ipa"), "Runner.ipa");
        assert_eq!(local_ipa_name("/ws/My App.ipa"), "My App.ipa");
        assert_eq!(local_ipa_name("/ws/evil;rm.ipa"), "app.ipa");
        assert_eq!(local_ipa_name("/ws/x.zip"), "app.ipa");
    }

    #[test]
    fn configuration_flags_and_stage_names() {
        assert_eq!(BuildConfiguration::Profile.flutter_flag(), "--profile");
        assert_eq!(BuildConfiguration::Release.xcode_name(), "Release");
        assert_eq!(
            stage_name(BuildStage::ResolvingDependencies),
            "resolvingDependencies"
        );
    }
}
