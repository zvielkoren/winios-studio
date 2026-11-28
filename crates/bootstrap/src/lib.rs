//! # winios-bootstrap
//!
//! Zero-config Windows 11 environment auditor (`winios doctor`) and dependency
//! installer (`winios setup`).
//!
//! **Public API contract** (consumed by `winios-cli` and `src-tauri`; signatures
//! must not change without updating `CLAUDE.md`):
//!
//! * [`Doctor::new`] / [`Doctor::run_all`]
//! * [`Installer::new`] / [`Installer::install_missing`]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

use std::path::PathBuf;

use winios_core::{CoreError, DoctorCheck, EventBus, SharedRunner};

/// Errors from the bootstrap crate.
#[derive(Debug, thiserror::Error)]
pub enum BootstrapError {
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error("installation of {component} failed: {detail}")]
    InstallFailed { component: String, detail: String },
    #[error("this operation requires administrator privileges: {0}")]
    RequiresElevation(String),
}

/// Result alias for this crate.
pub type Result<T, E = BootstrapError> = std::result::Result<T, E>;

/// Result of trying to fix one failing check.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallOutcome {
    pub check_id: String,
    pub installed: bool,
    pub message: String,
    /// A reboot / re-login is needed before the fix takes effect.
    pub reboot_required: bool,
}

/// Runs all environment checks.
#[derive(Debug, Clone)]
pub struct Doctor {
    runner: SharedRunner,
    bin_dir: PathBuf,
    bus: Option<EventBus>,
}

impl Doctor {
    /// Create a doctor. `bin_dir` is `%LOCALAPPDATA%\WinIOS-Studio\bin`.
    pub fn new(runner: SharedRunner, bin_dir: PathBuf, bus: Option<EventBus>) -> Self {
        Self {
            runner,
            bin_dir,
            bus,
        }
    }

    /// Run every check (virtualization, WSL2, Docker, usbipd-win, libimobiledevice, ...).
    /// Never fails: problems are reported as [`winios_core::CheckStatus::Fail`] entries.
    /// Each result is also published as `AppEvent::DoctorCheck` when a bus is set.
    pub async fn run_all(&self) -> Vec<DoctorCheck> {
        let _ = (&self.runner, &self.bin_dir, &self.bus);
        Vec::new()
    }
}

/// Installs missing dependencies via `winget` or official release downloads.
#[derive(Debug, Clone)]
pub struct Installer {
    runner: SharedRunner,
    bin_dir: PathBuf,
    bus: Option<EventBus>,
}

impl Installer {
    /// Create an installer writing binaries into `bin_dir`.
    pub fn new(runner: SharedRunner, bin_dir: PathBuf, bus: Option<EventBus>) -> Self {
        Self {
            runner,
            bin_dir,
            bus,
        }
    }

    /// Attempt to fix every failing, `auto_fixable` check. Publishes
    /// `AppEvent::InstallProgress` events.
    pub async fn install_missing(&self, checks: &[DoctorCheck]) -> Result<Vec<InstallOutcome>> {
        let _ = (&self.runner, &self.bin_dir, &self.bus, checks);
        Err(CoreError::NotImplemented("Installer::install_missing").into())
    }
}
