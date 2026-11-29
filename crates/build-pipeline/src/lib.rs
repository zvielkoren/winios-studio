//! # winios-build-pipeline
//!
//! Remote build execution inside the macOS container (`flutter build ipa`,
//! `xcodebuild`), dependency cache persistence, hot reload and structured
//! progress parsing.
//!
//! **Public API contract** (see `CLAUDE.md`): [`BuildPipeline`], [`BuildRequest`],
//! [`BuildArtifact`], [`BuildKind`], [`BuildConfiguration`].
//!
//! This crate does **not** depend on `winios-vm-engine`; it builds SSH command
//! specs itself from [`winios_core::VmConfig`] (see [`remote`]).
//!
//! Modules:
//! * [`pipeline`] — the build flow (sync → deps → compile/archive/export → copy back).
//! * [`progress`] — pure `flutter` / `xcodebuild` output parser, stage tracker and
//!   [`BuildDiagnostic`]s.
//! * [`remote`] — ssh / scp / tar specs and remote script helpers.
//! * [`export_options`] — `ExportOptions.plist` generation.
//! * [`project`] — host project inspection (Xcode container, Podfile fingerprint).
//! * [`flutter_machine`] / [`dev_session`] — `flutter run --machine` hot reload.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

use std::path::PathBuf;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;
use winios_core::{BuildConfig, CoreError, EventBus, SharedRunner, VmConfig};

pub mod dev_session;
pub mod export_options;
pub mod flutter_machine;
pub mod pipeline;
pub mod progress;
pub mod project;
pub mod remote;

pub use dev_session::{DevSessionInfo, DevSessionOptions};
pub use export_options::{ExportOptions, SigningStyle};
pub use progress::{
    BuildDiagnostic, DiagnosticCollector, DiagnosticSeverity, ParsedLine, ProgressParser,
    ProgressTracker, ProgressUpdate,
};
pub use project::generate_build_id;

fn summarize(diagnostics: &[BuildDiagnostic]) -> String {
    let errors: Vec<&BuildDiagnostic> = diagnostics
        .iter()
        .filter(|d| d.severity == DiagnosticSeverity::Error)
        .collect();
    let first = errors
        .first()
        .map(|d| d.render())
        .unwrap_or_else(|| "unknown error".into());
    if errors.len() > 1 {
        format!("{} error(s); first: {first}", errors.len())
    } else {
        first
    }
}

/// Errors from the build pipeline.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error("no project directory configured (set build.projectDir or pass --project)")]
    NoProject,
    #[error("build failed at stage {stage}: {detail}")]
    Failed { stage: String, detail: String },
    #[error("build cancelled")]
    Cancelled,
    /// The project directory does not exist or is not a directory.
    #[error("project directory {0} does not exist")]
    ProjectNotFound(PathBuf),
    /// The build configuration / request is invalid.
    #[error("invalid build configuration: {0}")]
    InvalidConfig(String),
    /// A step failed and the compiler reported errors (all diagnostics, including
    /// warnings, are attached).
    #[error("build failed at stage {stage}: {}", summarize(.diagnostics))]
    Compilation {
        stage: String,
        diagnostics: Vec<BuildDiagnostic>,
    },
    /// Local filesystem error (staging / artifact directories).
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl BuildError {
    /// Diagnostics attached to this error (empty unless [`BuildError::Compilation`]).
    pub fn diagnostics(&self) -> &[BuildDiagnostic] {
        match self {
            BuildError::Compilation { diagnostics, .. } => diagnostics,
            _ => &[],
        }
    }
}

/// Result alias for this crate.
pub type Result<T, E = BuildError> = std::result::Result<T, E>;

/// Toolchain to use.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum BuildKind {
    /// `flutter build ipa`
    #[default]
    Flutter,
    /// `xcodebuild archive` + `-exportArchive`
    Xcode,
}

/// Debug / Release / Profile.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum BuildConfiguration {
    #[default]
    Debug,
    Profile,
    Release,
}

/// A build request.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildRequest {
    pub kind: BuildKind,
    pub configuration: BuildConfiguration,
    /// Host project dir; falls back to `BuildConfig::project_dir`.
    pub project_dir: Option<PathBuf>,
    /// Run `flutter clean` / `xcodebuild clean` first.
    pub clean: bool,
}

/// Output of a successful build.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildArtifact {
    pub build_id: String,
    /// `.ipa` copied back to the Windows host.
    pub ipa_path: PathBuf,
    pub bundle_id: Option<String>,
    pub duration_ms: u64,
}

/// Remote build engine.
///
/// Cheap to clone; clones share the build lock (builds are serialized because
/// they share one remote workspace) and the dev session.
#[derive(Debug, Clone)]
pub struct BuildPipeline {
    runner: SharedRunner,
    build: BuildConfig,
    vm: VmConfig,
    bus: EventBus,
    artifacts_dir: Option<PathBuf>,
    staging_dir: Option<PathBuf>,
    team_id: Option<String>,
    build_lock: Arc<tokio::sync::Mutex<()>>,
    dev: Arc<tokio::sync::Mutex<Option<Arc<dev_session::DevSession>>>>,
}

impl BuildPipeline {
    /// Create a pipeline.
    pub fn new(runner: SharedRunner, build: BuildConfig, vm: VmConfig, bus: EventBus) -> Self {
        Self {
            runner,
            build,
            vm,
            bus,
            artifacts_dir: None,
            staging_dir: None,
            team_id: None,
            build_lock: Arc::new(tokio::sync::Mutex::new(())),
            dev: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    /// Override the artifacts root (default `%LOCALAPPDATA%\WinIOS-Studio\artifacts`).
    pub fn with_artifacts_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.artifacts_dir = Some(dir.into());
        self
    }

    /// Override the local staging dir for source archives when no shared folder is
    /// configured (default `%LOCALAPPDATA%\WinIOS-Studio\cache\build-staging`).
    pub fn with_staging_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.staging_dir = Some(dir.into());
        self
    }

    /// Apple team id written into the generated `ExportOptions.plist` (Xcode builds).
    pub fn with_team_id(mut self, team_id: Option<String>) -> Self {
        self.team_id = team_id;
        self
    }

    /// Build configuration in use.
    pub fn build_config(&self) -> &BuildConfig {
        &self.build
    }

    /// Sync sources, build, export and copy the `.ipa` back. Publishes
    /// `AppEvent::BuildProgress` and `AppEvent::BuildLog`.
    pub async fn build(&self, request: BuildRequest) -> Result<BuildArtifact> {
        self.build_with_cancel(request, CancellationToken::new())
            .await
    }

    /// [`BuildPipeline::build`] that stops promptly (killing the remote build) when
    /// `cancel` is triggered, returning [`BuildError::Cancelled`].
    pub async fn build_with_cancel(
        &self,
        request: BuildRequest,
        cancel: CancellationToken,
    ) -> Result<BuildArtifact> {
        self.build_with_id(request, generate_build_id(), cancel)
            .await
    }

    /// Trigger a Flutter hot reload in the running `flutter run` session.
    pub async fn hot_reload(&self) -> Result<()> {
        self.dev_restart(false).await
    }

    /// Trigger a Flutter hot restart.
    pub async fn hot_restart(&self) -> Result<()> {
        self.dev_restart(true).await
    }
}
