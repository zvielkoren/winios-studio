//! # winios-vm-engine
//!
//! Headless Docker-OSX / KVM macOS container lifecycle over WSL2.
//!
//! **Public API contract** (see `CLAUDE.md`): [`VmEngine`] with `new`, `status`,
//! `setup`, `start`, `stop`, `telemetry`, `spawn_telemetry_poller`, `exec`, `ssh_spec`.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

use std::path::PathBuf;
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use winios_core::{
    CommandOutput, CommandSpec, CoreError, EventBus, SharedRunner, VmConfig, VmState, VmTelemetry,
};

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

/// Docker-OSX container lifecycle manager. Cheap to clone.
#[derive(Debug, Clone)]
pub struct VmEngine {
    runner: SharedRunner,
    config: VmConfig,
    bus: EventBus,
}

impl VmEngine {
    /// Create an engine.
    pub fn new(runner: SharedRunner, config: VmConfig, bus: EventBus) -> Self {
        Self {
            runner,
            config,
            bus,
        }
    }

    /// Active configuration.
    pub fn config(&self) -> &VmConfig {
        &self.config
    }

    /// Query the current container state.
    pub async fn status(&self) -> Result<VmState> {
        let _ = (&self.runner, &self.bus);
        Err(CoreError::NotImplemented("VmEngine::status").into())
    }

    /// First-run setup: verify KVM, pull image, fetch the macOS recovery image
    /// from Apple's servers, create the container.
    pub async fn setup(&self, opts: SetupOptions) -> Result<()> {
        let _ = opts;
        Err(CoreError::NotImplemented("VmEngine::setup").into())
    }

    /// Start the container and wait until SSH is reachable.
    pub async fn start(&self) -> Result<()> {
        Err(CoreError::NotImplemented("VmEngine::start").into())
    }

    /// Gracefully stop the container.
    pub async fn stop(&self) -> Result<()> {
        Err(CoreError::NotImplemented("VmEngine::stop").into())
    }

    /// One resource-usage sample.
    pub async fn telemetry(&self) -> Result<VmTelemetry> {
        Err(CoreError::NotImplemented("VmEngine::telemetry").into())
    }

    /// Publish `AppEvent::VmTelemetry` every `interval` until `cancel` fires.
    pub fn spawn_telemetry_poller(
        &self,
        interval: Duration,
        cancel: CancellationToken,
    ) -> JoinHandle<()> {
        let _ = interval;
        tokio::spawn(async move { cancel.cancelled().await })
    }

    /// Build the `ssh` command spec that runs `remote_command` inside macOS.
    pub fn ssh_spec(&self, remote_command: &str) -> CommandSpec {
        CommandSpec::new("ssh").arg(remote_command)
    }

    /// Run a shell command inside macOS (via SSH) and capture output.
    pub async fn exec(&self, remote_command: &str) -> Result<CommandOutput> {
        let _ = remote_command;
        Err(CoreError::NotImplemented("VmEngine::exec").into())
    }
}
