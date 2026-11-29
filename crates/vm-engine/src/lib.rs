//! # winios-vm-engine
//!
//! Headless Docker-OSX / KVM macOS container lifecycle over WSL2.
//!
//! **Public API contract** (see `CLAUDE.md`): [`VmEngine`] with `new`, `status`,
//! `setup`, `start`, `stop`, `telemetry`, `spawn_telemetry_poller`, `exec`, `ssh_spec`.
//!
//! Every external process (`docker`, `wsl`, `ssh`) runs through
//! [`winios_core::CommandRunner`]; recovery images are fetched over HTTP with
//! [`recovery::RecoveryClient`]. Parsing and argument building live in pure
//! functions in [`docker`], [`stats`], [`ssh`], [`volume`] and [`recovery`].
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod docker;
mod guided;
pub mod provision;
pub mod recovery;
pub mod ssh;
pub mod stats;
pub mod volume;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use winios_core::{
    AppEvent, CommandOutput, CommandSpec, CoreError, EventBus, InstallProgress, SharedRunner,
    StreamLine, VmConfig, VmPhase, VmState, VmTelemetry,
};

pub use docker::{
    create_args, parse_inspect_state, vm_state_for, ContainerState, CreateOptions, PullProgress,
};
pub use guided::{ssh_dir, SshKeyPair};
pub use provision::{GuestSshStatus, ProvisionReport, ProvisionStepResult, StepOutcome};
pub use recovery::{
    find_release, MacOsRelease, RecoveryClient, RecoveryFiles, RecoveryImageInfo, MACOS_RELEASES,
};
pub use stats::{parse_size, parse_stats};
pub use volume::{docker_desktop_path, wsl_path};

/// Errors from the VM engine.
#[derive(Debug, thiserror::Error)]
pub enum VmError {
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error("docker daemon is not reachable: {0}")]
    DockerUnavailable(String),
    #[error("KVM is not available inside WSL2: {0}")]
    KvmUnavailable(String),
    #[error("macOS recovery image download failed: {0}")]
    Recovery(String),
    #[error("the VM is not running")]
    NotRunning,
    /// The Docker-OSX container does not exist (run setup first).
    #[error("the macOS container does not exist; run `winios setup` first")]
    NotInstalled,
    /// macOS did not become reachable over SSH in time.
    #[error(
        "macOS did not become reachable over SSH within {seconds}s — on first boot, finish the macOS          install in a VNC viewer at localhost:5999 and enable Remote Login (System Settings → Sharing)"
    )]
    BootTimeout { seconds: u64 },
    /// The container stopped while we were waiting for it to boot.
    #[error("the macOS container stopped while booting: {0}")]
    ContainerExited(String),
    /// SSH itself failed (connection refused, authentication, host key).
    #[error("ssh to macOS failed: {0}")]
    Ssh(String),
    /// Shared-folder mount inside macOS failed.
    #[error("shared folder mount failed: {0}")]
    SharedFolder(String),
    /// `VmConfig::macos_version` is not in the recovery board-id table.
    #[error("unknown macOS version `{0}` (supported: high-sierra … tahoe)")]
    UnknownMacosVersion(String),
    /// Filesystem error (recovery cache).
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The action only applies to the local VM, but macOS is a remote Mac.
    #[error("{0}")]
    RemoteMac(String),
}

/// Result alias for this crate.
pub type Result<T, E = VmError> = std::result::Result<T, E>;

/// Options for first-run setup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SetupOptions {
    /// Re-download the recovery image even if cached.
    pub force_redownload: bool,
    /// Directory where recovery images are cached (default `%LOCALAPPDATA%\WinIOS-Studio\cache\recovery`).
    pub cache_dir: Option<PathBuf>,
}

/// SSH readiness polling policy used by [`VmEngine::start`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BootPolicy {
    /// Give up after this long (first boot of a fresh macOS can take ~15 min).
    pub timeout: Duration,
    /// Delay after the first failed probe.
    pub initial_interval: Duration,
    /// Upper bound for the exponential (×1.5) backoff.
    pub max_interval: Duration,
    /// `ssh -o ConnectTimeout` for each probe.
    pub probe_connect_timeout: Duration,
}

impl Default for BootPolicy {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(15 * 60),
            initial_interval: Duration::from_secs(5),
            max_interval: Duration::from_secs(30),
            probe_connect_timeout: Duration::from_secs(3),
        }
    }
}

impl BootPolicy {
    /// Policy with near-zero delays (for tests).
    pub fn immediate(timeout: Duration) -> Self {
        Self {
            timeout,
            initial_interval: Duration::from_millis(1),
            max_interval: Duration::from_millis(5),
            probe_connect_timeout: Duration::from_secs(1),
        }
    }
}

/// How [`VmEngine::check_kvm`] verifies that `/dev/kvm` is usable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KvmCheck {
    /// `docker run --rm --device /dev/kvm alpine true` (checks the Docker Desktop VM).
    #[default]
    DockerDevice,
    /// `wsl -- test -e /dev/kvm` (checks the default WSL distro).
    WslDevice,
    /// Do not check.
    Skip,
}

#[derive(Debug, Clone)]
struct EngineSettings {
    boot: BootPolicy,
    kvm_check: KvmCheck,
    stop_grace: Duration,
    create: CreateOptions,
    recovery: Option<RecoveryClient>,
}

impl Default for EngineSettings {
    fn default() -> Self {
        Self {
            boot: BootPolicy::default(),
            kvm_check: KvmCheck::default(),
            stop_grace: Duration::from_secs(60),
            create: CreateOptions::default(),
            recovery: None,
        }
    }
}

const DOCKER_TIMEOUT: Duration = Duration::from_secs(60);
const DOCKER_START_TIMEOUT: Duration = Duration::from_secs(180);
const KVM_CHECK_TIMEOUT: Duration = Duration::from_secs(300);
/// Creating the disk is instant; converting the ~800 MB recovery image takes a minute or two.
const DISK_PREPARE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const STDERR_TAIL: usize = 20;

/// Install-progress component ids published during setup.
pub mod components {
    /// `docker pull` of the Docker-OSX image.
    pub const IMAGE: &str = "docker-osx-image";
    /// Apple recovery image download.
    pub const RECOVERY: &str = "macos-recovery";
    /// `docker create`.
    pub const CONTAINER: &str = "docker-osx-container";
}

/// Docker-OSX container lifecycle manager. Cheap to clone.
#[derive(Debug, Clone)]
pub struct VmEngine {
    runner: SharedRunner,
    config: VmConfig,
    bus: EventBus,
    settings: EngineSettings,
}

impl VmEngine {
    /// Create an engine.
    pub fn new(runner: SharedRunner, config: VmConfig, bus: EventBus) -> Self {
        Self {
            runner,
            config,
            bus,
            settings: EngineSettings::default(),
        }
    }

    /// Override the SSH boot-wait policy.
    pub fn with_boot_policy(mut self, policy: BootPolicy) -> Self {
        self.settings.boot = policy;
        self
    }

    /// Override how KVM availability is checked during setup.
    pub fn with_kvm_check(mut self, check: KvmCheck) -> Self {
        self.settings.kvm_check = check;
        self
    }

    /// Grace period passed to `docker stop -t` (default 60 s).
    pub fn with_stop_grace(mut self, grace: Duration) -> Self {
        self.settings.stop_grace = grace;
        self
    }

    /// Extra container-creation options (headless mode, extra env). The
    /// `recovery_dir` field is filled in by [`VmEngine::setup`].
    pub fn with_create_options(mut self, opts: CreateOptions) -> Self {
        self.settings.create = opts;
        self
    }

    /// Use a specific recovery client (e.g. pointing at a `wiremock` server).
    pub fn with_recovery_client(mut self, client: RecoveryClient) -> Self {
        self.settings.recovery = Some(client);
        self
    }

    /// Active configuration.
    pub fn config(&self) -> &VmConfig {
        &self.config
    }

    /// Active boot policy.
    pub fn boot_policy(&self) -> BootPolicy {
        self.settings.boot
    }

    fn publish_state(&self, phase: VmPhase, message: Option<String>) {
        tracing::debug!(?phase, ?message, "vm state");
        self.bus
            .publish(AppEvent::VmState(VmState { phase, message }));
    }

    fn publish_progress(&self, component: &str, message: String, percent: Option<f32>, done: bool) {
        self.bus.publish(AppEvent::InstallProgress(InstallProgress {
            component: component.to_string(),
            message,
            percent,
            done,
        }));
    }

    // -----------------------------------------------------------------------
    // docker helpers
    // -----------------------------------------------------------------------

    fn docker_spec<I, S>(args: I, timeout: Duration) -> CommandSpec
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        CommandSpec::new("docker").args(args).timeout(timeout)
    }

    fn map_docker_failure(spec: &CommandSpec, out: CommandOutput) -> VmError {
        let msg = if out.stderr.trim().is_empty() {
            out.stdout.trim().to_string()
        } else {
            out.stderr.trim().to_string()
        };
        match docker::classify_docker_error(&msg) {
            docker::DockerFailure::NoSuchContainer => VmError::NotInstalled,
            docker::DockerFailure::DaemonUnavailable => VmError::DockerUnavailable(msg),
            docker::DockerFailure::Other => match out.ensure_success(spec) {
                Err(e) => e.into(),
                Ok(_) => VmError::DockerUnavailable(msg),
            },
        }
    }

    fn map_runner_error(e: CoreError) -> VmError {
        match e {
            CoreError::BinaryNotFound(p) if p.to_ascii_lowercase().starts_with("docker") => {
                VmError::DockerUnavailable(
                    "the `docker` CLI was not found; install Docker Desktop (WSL2 backend)".into(),
                )
            }
            other => other.into(),
        }
    }

    async fn docker(&self, spec: CommandSpec) -> Result<CommandOutput> {
        let out = self
            .runner
            .run(&spec)
            .await
            .map_err(Self::map_runner_error)?;
        if out.success() {
            Ok(out)
        } else {
            Err(Self::map_docker_failure(&spec, out))
        }
    }

    /// Verify the Docker daemon is reachable; returns the server version.
    #[tracing::instrument(skip(self))]
    pub async fn check_docker(&self) -> Result<String> {
        let spec = Self::docker_spec(
            ["version", "--format", "{{.Server.Version}}"],
            Duration::from_secs(20),
        );
        let out = self
            .runner
            .run(&spec)
            .await
            .map_err(Self::map_runner_error)?;
        let version = out.stdout.trim().to_string();
        if !out.success() || version.is_empty() {
            let msg = if out.stderr.trim().is_empty() {
                "Docker Desktop is not running".to_string()
            } else {
                out.stderr.trim().to_string()
            };
            return Err(VmError::DockerUnavailable(msg));
        }
        Ok(version)
    }

    /// Verify `/dev/kvm` is usable according to the configured [`KvmCheck`].
    #[tracing::instrument(skip(self))]
    pub async fn check_kvm(&self) -> Result<()> {
        let spec = match self.settings.kvm_check {
            KvmCheck::Skip => return Ok(()),
            KvmCheck::DockerDevice => Self::docker_spec(
                ["run", "--rm", "--device", "/dev/kvm", "alpine", "true"],
                KVM_CHECK_TIMEOUT,
            ),
            KvmCheck::WslDevice => CommandSpec::new("wsl")
                .args(["--", "test", "-e", "/dev/kvm"])
                .timeout(Duration::from_secs(60)),
        };
        let out = self
            .runner
            .run(&spec)
            .await
            .map_err(Self::map_runner_error)?;
        if out.success() {
            return Ok(());
        }
        let detail = format!(
            "`{}` failed: {}. Enable nested virtualization (`nestedVirtualization=true` in .wslconfig) and VT-x/AMD-V in firmware",
            spec.display(),
            if out.stderr.trim().is_empty() {
                format!("exit code {:?}", out.code)
            } else {
                out.stderr.trim().to_string()
            }
        );
        Err(VmError::KvmUnavailable(detail))
    }

    /// `docker inspect` the container; `Ok(None)` if it does not exist.
    #[tracing::instrument(skip(self))]
    pub async fn container_state(&self) -> Result<Option<ContainerState>> {
        let spec = Self::docker_spec(
            docker::inspect_args(&self.config.container_name),
            DOCKER_TIMEOUT,
        );
        match self.docker(spec).await {
            Ok(out) => Ok(Some(parse_inspect_state(&out.stdout)?)),
            Err(VmError::NotInstalled) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Whether macOS answers an SSH probe right now.
    #[tracing::instrument(skip(self))]
    pub async fn ssh_reachable(&self) -> Result<bool> {
        let spec = ssh::ssh_probe_command(&self.config, self.settings.boot.probe_connect_timeout);
        match self.runner.run(&spec).await {
            Ok(out) => Ok(out.success()),
            Err(e @ CoreError::BinaryNotFound(_)) => Err(e.into()),
            Err(e) => {
                tracing::debug!(%e, "ssh probe failed");
                Ok(false)
            }
        }
    }

    // -----------------------------------------------------------------------
    // contract
    // -----------------------------------------------------------------------

    /// `host:port` of the remote Mac, for messages.
    fn remote_address(&self) -> String {
        format!("{}:{}", self.config.ssh_host.trim(), self.config.ssh_port)
    }

    pub(crate) fn remote_only_error(&self, action: &str) -> VmError {
        VmError::RemoteMac(format!(
            "macOS runs on a remote Mac ({}); {action} it on that machine (for a Proxmox VM: in the Proxmox web UI)",
            self.remote_address()
        ))
    }

    /// State of a remote Mac: reachable over SSH or not.
    async fn remote_status(&self) -> Result<VmState> {
        if self.config.remote_host_missing() {
            return Ok(VmState {
                phase: VmPhase::NotInstalled,
                message: Some(
                    "enter your Mac's address in Settings → macOS (or switch to the local VM)"
                        .into(),
                ),
            });
        }
        Ok(match self.ssh_reachable().await {
            Ok(true) => VmState {
                phase: VmPhase::Running,
                message: None,
            },
            Ok(false) => VmState {
                phase: VmPhase::Stopped,
                message: Some(format!(
                    "remote Mac {} is not reachable over SSH",
                    self.remote_address()
                )),
            },
            Err(e) => VmState {
                phase: VmPhase::Error,
                message: Some(format!("cannot probe SSH: {e}")),
            },
        })
    }

    /// Query the current container state (or, for a remote Mac, SSH reachability).
    #[tracing::instrument(skip(self))]
    pub async fn status(&self) -> Result<VmState> {
        if self.config.is_remote() {
            return self.remote_status().await;
        }
        let Some(state) = self.container_state().await? else {
            return Ok(VmState {
                phase: VmPhase::NotInstalled,
                message: None,
            });
        };
        let running = state.running && !state.paused && !state.restarting;
        if !running {
            return Ok(vm_state_for(&state, false));
        }
        match self.ssh_reachable().await {
            Ok(ok) => Ok(vm_state_for(&state, ok)),
            Err(e) => Ok(VmState {
                phase: VmPhase::Booting,
                message: Some(format!("cannot probe SSH: {e}")),
            }),
        }
    }

    /// First-run setup: verify KVM, pull image, fetch the macOS recovery image
    /// from Apple's servers, create the container.
    pub async fn setup(&self, opts: SetupOptions) -> Result<()> {
        self.setup_with_cancel(opts, CancellationToken::new()).await
    }

    /// [`VmEngine::setup`] with cancellation (partial downloads are kept and resumed).
    #[tracing::instrument(skip(self, cancel))]
    pub async fn setup_with_cancel(
        &self,
        opts: SetupOptions,
        cancel: CancellationToken,
    ) -> Result<()> {
        let result = self.setup_inner(&opts, &cancel).await;
        if let Err(e) = &result {
            tracing::error!(%e, "vm setup failed");
            self.publish_state(VmPhase::Error, Some(e.to_string()));
        }
        result
    }

    async fn setup_inner(&self, opts: &SetupOptions, cancel: &CancellationToken) -> Result<()> {
        if self.config.is_remote() {
            // Nothing to download or create on this PC; report where macOS is.
            let state = self.remote_status().await?;
            self.publish_state(state.phase, state.message);
            return Ok(());
        }
        self.publish_state(VmPhase::Downloading, Some("checking Docker Desktop".into()));
        let version = self.check_docker().await?;
        tracing::info!(%version, "docker daemon reachable");
        self.check_kvm().await?;
        if cancel.is_cancelled() {
            return Err(CoreError::Cancelled.into());
        }

        self.pull_image(cancel).await?;
        let recovery = self.fetch_recovery(opts, cancel).await?;
        self.create_container(Some(recovery.dir)).await?;

        self.publish_state(VmPhase::Stopped, Some("macOS container is ready".into()));
        Ok(())
    }

    /// `docker pull <image>`, streaming `InstallProgress` events.
    #[tracing::instrument(skip(self, cancel))]
    pub async fn pull_image(&self, cancel: &CancellationToken) -> Result<()> {
        let image = self.config.image.clone();
        self.publish_state(VmPhase::Downloading, Some(format!("pulling {image}")));
        self.publish_progress(
            components::IMAGE,
            format!("pulling {image}"),
            Some(0.0),
            false,
        );
        let spec = CommandSpec::new("docker").args(["pull", image.as_str()]);
        let mut stream = self
            .runner
            .stream(&spec)
            .await
            .map_err(Self::map_runner_error)?;
        let mut tracker = PullProgress::new();
        let mut stderr_tail: VecDeque<String> = VecDeque::with_capacity(STDERR_TAIL);
        let mut exit: Option<Option<i32>> = None;
        loop {
            let line = tokio::select! {
                l = stream.next_line() => l,
                () = cancel.cancelled() => {
                    stream.cancel();
                    return Err(CoreError::Cancelled.into());
                }
            };
            match line {
                Some(StreamLine::Stdout(l)) => {
                    if let Some(u) = tracker.observe(&l) {
                        self.publish_progress(components::IMAGE, u.message, u.percent, false);
                    }
                }
                Some(StreamLine::Stderr(l)) => {
                    tracing::debug!(line = %l, "docker pull stderr");
                    if stderr_tail.len() == STDERR_TAIL {
                        stderr_tail.pop_front();
                    }
                    stderr_tail.push_back(l);
                }
                Some(StreamLine::Exit(code)) => {
                    exit = Some(code);
                    break;
                }
                None => break,
            }
        }
        if exit != Some(Some(0)) {
            let stderr = stderr_tail.into_iter().collect::<Vec<_>>().join("\n");
            let out = CommandOutput {
                code: exit.flatten(),
                stdout: String::new(),
                stderr,
            };
            return Err(Self::map_docker_failure(&spec, out));
        }
        self.publish_progress(
            components::IMAGE,
            format!("{image} is up to date"),
            Some(100.0),
            true,
        );
        Ok(())
    }

    /// Directory where the recovery image for the configured release is cached.
    pub fn recovery_dir(&self, opts: &SetupOptions) -> Result<PathBuf> {
        let release = self.release()?;
        let base = match &opts.cache_dir {
            Some(d) => d.clone(),
            None => winios_core::paths::cache_dir()?.join("recovery"),
        };
        Ok(base.join(release.shortname))
    }

    fn release(&self) -> Result<&'static MacOsRelease> {
        find_release(&self.config.macos_version)
            .ok_or_else(|| VmError::UnknownMacosVersion(self.config.macos_version.clone()))
    }

    /// Download (or reuse) `BaseSystem.dmg` + chunklist from Apple's recovery servers.
    #[tracing::instrument(skip(self, cancel))]
    pub async fn fetch_recovery(
        &self,
        opts: &SetupOptions,
        cancel: &CancellationToken,
    ) -> Result<RecoveryFiles> {
        let release = self.release()?;
        let dir = self.recovery_dir(opts)?;
        let client = match &self.settings.recovery {
            Some(c) => c.clone(),
            None => RecoveryClient::new()?,
        };
        self.publish_state(
            VmPhase::Downloading,
            Some(format!(
                "fetching {} recovery image from Apple",
                release.name
            )),
        );
        self.publish_progress(
            components::RECOVERY,
            format!("requesting {} recovery image", release.name),
            Some(0.0),
            false,
        );
        let bus = self.bus.clone();
        let progress = move |p: &recovery::DownloadProgress| {
            let message = match p.total {
                Some(t) => format!("{}: {} / {} bytes", p.file, p.downloaded, t),
                None => format!("{}: {} bytes", p.file, p.downloaded),
            };
            bus.publish(AppEvent::InstallProgress(InstallProgress {
                component: components::RECOVERY.to_string(),
                message,
                percent: p.percent(),
                done: false,
            }));
        };
        let files = client
            .fetch(release, &dir, opts.force_redownload, &progress, cancel)
            .await?;
        let msg = if files.from_cache {
            format!("using cached {} recovery image", release.name)
        } else {
            format!("{} recovery image downloaded and verified", release.name)
        };
        self.publish_progress(components::RECOVERY, msg, Some(100.0), true);
        Ok(files)
    }

    /// `docker create` the Docker-OSX container unless it already exists.
    /// Returns `true` if a container was created.
    #[tracing::instrument(skip(self))]
    pub async fn create_container(&self, recovery_dir: Option<PathBuf>) -> Result<bool> {
        if self.container_state().await?.is_some() {
            tracing::info!(name = %self.config.container_name, "container already exists");
            self.publish_progress(
                components::CONTAINER,
                format!("container {} already exists", self.config.container_name),
                Some(100.0),
                true,
            );
            return Ok(false);
        }
        let mut opts = self.settings.create.clone();
        if recovery_dir.is_some() {
            opts.recovery_dir = recovery_dir;
        }
        if opts.persistent_disk {
            self.publish_progress(
                components::CONTAINER,
                format!(
                    "preparing the macOS disk (volume {})",
                    docker::disk_volume_name(&self.config.container_name)
                ),
                None,
                false,
            );
            self.docker(Self::docker_spec(
                docker::prepare_disk_args(&self.config, opts.recovery_dir.as_deref()),
                DISK_PREPARE_TIMEOUT,
            ))
            .await?;
        }
        let spec = Self::docker_spec(create_args(&self.config, &opts), DOCKER_START_TIMEOUT);
        self.publish_progress(
            components::CONTAINER,
            format!("creating container {}", self.config.container_name),
            None,
            false,
        );
        self.docker(spec).await?;
        self.publish_progress(
            components::CONTAINER,
            format!("container {} created", self.config.container_name),
            Some(100.0),
            true,
        );
        Ok(true)
    }

    /// Start the container and wait until SSH is reachable.
    pub async fn start(&self) -> Result<()> {
        self.start_with_cancel(CancellationToken::new()).await
    }

    /// [`VmEngine::start`] with cancellation of the boot wait.
    #[tracing::instrument(skip(self, cancel))]
    pub async fn start_with_cancel(&self, cancel: CancellationToken) -> Result<()> {
        let result = self.start_inner(&cancel).await;
        if let Err(e) = &result {
            match e {
                VmError::Core(CoreError::Cancelled) => {
                    self.publish_state(VmPhase::Booting, Some("stopped waiting for SSH".into()));
                }
                VmError::NotInstalled => self.publish_state(VmPhase::NotInstalled, None),
                _ => self.publish_state(VmPhase::Error, Some(e.to_string())),
            }
        }
        result
    }

    async fn start_inner(&self, cancel: &CancellationToken) -> Result<()> {
        if self.config.is_remote() {
            if self.config.remote_host_missing() {
                return Err(VmError::RemoteMac(
                    "enter your Mac's address in Settings → macOS first".into(),
                ));
            }
            // A remote Mac is started on its own machine; just wait until it answers.
            self.publish_state(
                VmPhase::Booting,
                Some(format!("connecting to {}", self.remote_address())),
            );
            self.wait_for_ssh(cancel).await?;
            self.publish_state(VmPhase::Running, None);
            return Ok(());
        }
        let state = self.container_state().await?.ok_or(VmError::NotInstalled)?;
        if state.running && !state.paused {
            if self.ssh_reachable().await? {
                self.publish_state(VmPhase::Running, None);
                return Ok(());
            }
        } else {
            self.publish_state(VmPhase::Starting, None);
            let verb = if state.paused { "unpause" } else { "start" };
            self.docker(Self::docker_spec(
                [verb, self.config.container_name.as_str()],
                DOCKER_START_TIMEOUT,
            ))
            .await?;
        }
        self.publish_state(VmPhase::Booting, Some("waiting for macOS SSH".into()));
        self.wait_for_ssh(cancel).await?;
        self.publish_state(VmPhase::Running, None);
        Ok(())
    }

    /// Poll SSH with exponential backoff until reachable, the boot timeout
    /// elapses, the container exits, or `cancel` fires.
    #[tracing::instrument(skip(self, cancel))]
    pub async fn wait_for_ssh(&self, cancel: &CancellationToken) -> Result<()> {
        let policy = self.settings.boot;
        let started = Instant::now();
        let deadline = started + policy.timeout;
        let mut delay = policy.initial_interval;
        let mut attempt: u32 = 0;
        loop {
            attempt += 1;
            if self.ssh_reachable().await? {
                tracing::info!(attempt, elapsed = ?started.elapsed(), "macOS SSH reachable");
                return Ok(());
            }
            if !self.config.is_remote() {
                match self.container_state().await? {
                    None => return Err(VmError::NotInstalled),
                    Some(s) if !s.running => {
                        let msg = vm_state_for(&s, false)
                            .message
                            .unwrap_or_else(|| format!("container status `{}`", s.status));
                        return Err(VmError::ContainerExited(msg));
                    }
                    Some(_) => {}
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(VmError::BootTimeout {
                    seconds: policy.timeout.as_secs(),
                });
            }
            let sleep_for = delay.min(deadline - now);
            tracing::debug!(attempt, ?sleep_for, "SSH not ready yet");
            tokio::select! {
                () = tokio::time::sleep(sleep_for) => {}
                () = cancel.cancelled() => return Err(CoreError::Cancelled.into()),
            }
            delay = (delay * 3 / 2)
                .min(policy.max_interval)
                .max(Duration::from_millis(1));
        }
    }

    /// Gracefully stop the container.
    #[tracing::instrument(skip(self))]
    pub async fn stop(&self) -> Result<()> {
        if self.config.is_remote() {
            return Err(self.remote_only_error("shut down"));
        }
        let state = self.container_state().await?.ok_or(VmError::NotInstalled)?;
        if !state.running {
            self.publish_state(VmPhase::Stopped, None);
            return Ok(());
        }
        self.publish_state(VmPhase::Stopping, None);
        let grace = self.settings.stop_grace.as_secs();
        let spec = Self::docker_spec(
            [
                "stop".to_string(),
                "-t".to_string(),
                grace.to_string(),
                self.config.container_name.clone(),
            ],
            Duration::from_secs(grace + 60),
        );
        match self.docker(spec).await {
            Ok(_) => {
                self.publish_state(VmPhase::Stopped, None);
                Ok(())
            }
            Err(e) => {
                self.publish_state(VmPhase::Error, Some(e.to_string()));
                Err(e)
            }
        }
    }

    /// One resource-usage sample.
    #[tracing::instrument(skip(self))]
    pub async fn telemetry(&self) -> Result<VmTelemetry> {
        if self.config.is_remote() {
            return Err(self.remote_only_error("monitor resource usage of"));
        }
        let spec = Self::docker_spec(
            docker::stats_args(&self.config.container_name),
            DOCKER_TIMEOUT,
        );
        let out = self.docker(spec).await?;
        Ok(parse_stats(&out.stdout, chrono::Utc::now())?)
    }

    /// Publish `AppEvent::VmTelemetry` every `interval` until `cancel` fires.
    pub fn spawn_telemetry_poller(
        &self,
        interval: Duration,
        cancel: CancellationToken,
    ) -> JoinHandle<()> {
        let engine = self.clone();
        let period = interval.max(Duration::from_millis(1));
        if self.config.is_remote() {
            // `docker stats` has nothing to sample for a remote Mac.
            return tokio::spawn(async {});
        }
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(period);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => break,
                    _ = ticker.tick() => {}
                }
                let sample = tokio::select! {
                    biased;
                    () = cancel.cancelled() => break,
                    s = engine.telemetry() => s,
                };
                match sample {
                    Ok(t) => engine.bus.publish(AppEvent::VmTelemetry(t)),
                    Err(e) => tracing::warn!(%e, "vm telemetry sample failed"),
                }
            }
            tracing::debug!("vm telemetry poller stopped");
        })
    }

    /// Build the `ssh` command spec that runs `remote_command` inside macOS.
    pub fn ssh_spec(&self, remote_command: &str) -> CommandSpec {
        ssh::ssh_command(&self.config, remote_command)
    }

    /// Run a shell command inside macOS (via SSH) and capture output.
    ///
    /// A non-zero exit of the remote command is returned as-is in the output;
    /// SSH-level failures (exit 255) become [`VmError::Ssh`].
    #[tracing::instrument(skip(self))]
    pub async fn exec(&self, remote_command: &str) -> Result<CommandOutput> {
        let spec = self.ssh_spec(remote_command);
        let out = self.runner.run(&spec).await?;
        if out.code == Some(ssh::SSH_ERROR_EXIT) {
            let msg = out.stderr.trim();
            return Err(VmError::Ssh(if msg.is_empty() {
                "connection failed (exit 255)".into()
            } else {
                msg.to_string()
            }));
        }
        Ok(out)
    }

    /// Ensure the Windows shared folder (`VmConfig::shared_host_dir`) is mounted
    /// in macOS at `VmConfig::shared_guest_dir` (9p via `mount_9p`, see
    /// [`volume`]). Returns `false` when no shared folder is configured.
    ///
    /// Requires passwordless `sudo` for `mount_9p` in the guest.
    #[tracing::instrument(skip(self))]
    pub async fn mount_shared(&self) -> Result<bool> {
        if self.config.shared_host_dir.is_none() {
            return Ok(false);
        }
        let cmd = volume::mount_remote_command(&self.config.shared_guest_dir);
        let out = self.exec(&cmd).await?;
        if !out.success() {
            let detail = if out.stderr.trim().is_empty() {
                format!("exit code {:?}", out.code)
            } else {
                out.stderr.trim().to_string()
            };
            return Err(VmError::SharedFolder(detail));
        }
        tracing::info!(guest = %self.config.shared_guest_dir, "shared folder mounted");
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use winios_core::process::mock::MockCommandRunner;

    fn engine(mock: Arc<MockCommandRunner>) -> VmEngine {
        VmEngine::new(
            mock,
            VmConfig {
                mode: Some(winios_core::VmMode::Local),
                ..VmConfig::default()
            },
            EventBus::default(),
        )
        .with_boot_policy(BootPolicy::immediate(Duration::from_millis(50)))
    }

    #[tokio::test]
    async fn ssh_spec_uses_config() {
        let e = engine(MockCommandRunner::new().shared());
        let spec = e.ssh_spec("uname -a");
        assert_eq!(spec.program, "ssh");
        assert_eq!(spec.args.last().map(String::as_str), Some("uname -a"));
        assert!(spec.args.contains(&"user@127.0.0.1".to_string()));
    }

    #[tokio::test]
    async fn exec_maps_ssh_failure() {
        let mock = MockCommandRunner::new().shared();
        mock.on("ssh", &[], CommandOutput::failed(255, "Connection refused"));
        let err = engine(mock).exec("true").await.unwrap_err();
        assert!(matches!(err, VmError::Ssh(m) if m.contains("refused")));
    }

    #[tokio::test]
    async fn docker_missing_is_unavailable() {
        let mock = MockCommandRunner::new().shared();
        mock.not_found("docker");
        let err = engine(mock).status().await.unwrap_err();
        assert!(matches!(err, VmError::DockerUnavailable(_)), "{err:?}");
    }

    #[tokio::test]
    async fn recovery_dir_uses_shortname() {
        let e = engine(MockCommandRunner::new().shared());
        let dir = e
            .recovery_dir(&SetupOptions {
                cache_dir: Some(PathBuf::from("cache")),
                ..SetupOptions::default()
            })
            .unwrap();
        assert_eq!(dir, PathBuf::from("cache").join("sonoma"));
    }

    #[tokio::test]
    async fn unknown_version_is_rejected() {
        let cfg = VmConfig {
            macos_version: "leopard".into(),
            mode: Some(winios_core::VmMode::Local),
            ..VmConfig::default()
        };
        let e = VmEngine::new(MockCommandRunner::new().shared(), cfg, EventBus::default());
        assert!(matches!(
            e.recovery_dir(&SetupOptions::default()),
            Err(VmError::UnknownMacosVersion(_))
        ));
    }
}
