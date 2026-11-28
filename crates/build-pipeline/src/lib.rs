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
//! specs itself from [`winios_core::VmConfig`].
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

use std::path::PathBuf;

use winios_core::{BuildConfig, CoreError, EventBus, SharedRunner, VmConfig};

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
}

/// Result alias for this crate.
pub type Result<T, E = BuildError> = std::result::Result<T, E>;

/// Toolchain to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BuildKind {
    /// `flutter build ipa`
    #[default]
    Flutter,
    /// `xcodebuild archive` + `-exportArchive`
    Xcode,
}

/// Debug / Release / Profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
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
#[derive(Debug, Clone)]
pub struct BuildPipeline {
    runner: SharedRunner,
    build: BuildConfig,
    vm: VmConfig,
    bus: EventBus,
}

impl BuildPipeline {
    /// Create a pipeline.
    pub fn new(runner: SharedRunner, build: BuildConfig, vm: VmConfig, bus: EventBus) -> Self {
        Self {
            runner,
            build,
            vm,
            bus,
        }
    }

    /// Sync sources, build, export and copy the `.ipa` back. Publishes
    /// `AppEvent::BuildProgress` and `AppEvent::BuildLog`.
    pub async fn build(&self, request: BuildRequest) -> Result<BuildArtifact> {
        let _ = (&self.runner, &self.build, &self.vm, &self.bus, request);
        Err(CoreError::NotImplemented("BuildPipeline::build").into())
    }

    /// Trigger a Flutter hot reload in the running `flutter run` session.
    pub async fn hot_reload(&self) -> Result<()> {
        Err(CoreError::NotImplemented("BuildPipeline::hot_reload").into())
    }

    /// Trigger a Flutter hot restart.
    pub async fn hot_restart(&self) -> Result<()> {
        Err(CoreError::NotImplemented("BuildPipeline::hot_restart").into())
    }
}
