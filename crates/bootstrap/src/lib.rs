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
//!
//! Additional public items:
//!
//! * [`checks`] — stable check ids ([`checks::ids`]) and pure parsers for every
//!   probed tool's output.
//! * [`manifest`] — data-driven winget packages and release downloads.
//! * [`Installer::plan`] / [`InstallAction`] — dry-run planning of fixes.
//! * [`download`] — streaming, checksum-verified downloads and safe zip extraction.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

use std::path::PathBuf;

use winios_core::{CoreError, DoctorCheck, EventBus, SharedRunner};

pub mod checks;
mod doctor;
pub mod download;
mod installer;
pub mod manifest;

pub use doctor::{check_name, FEATURES_SCRIPT, VIRTUALIZATION_SCRIPT};
pub use installer::{winget_codes, InstallAction, IS_ELEVATED_SCRIPT, WSL_INSTALL_COMMAND};
pub use manifest::{DownloadAsset, WingetPackage};

/// Errors from the bootstrap crate.
#[derive(Debug, thiserror::Error)]
pub enum BootstrapError {
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error("installation of {component} failed: {detail}")]
    InstallFailed { component: String, detail: String },
    #[error("this operation requires administrator privileges: {0}")]
    RequiresElevation(String),
    /// HTTP transport error while downloading a release archive.
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    /// Local filesystem error (bin directory, staging files).
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The server answered but the download could not be completed.
    #[error("download of {url} failed: {detail}")]
    Download { url: String, detail: String },
    /// The downloaded archive does not match the manifest's SHA-256.
    #[error("checksum mismatch for {url}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        url: String,
        expected: String,
        actual: String,
    },
    /// The archive is corrupt or unsafe to extract.
    #[error("invalid archive: {0}")]
    Archive(String),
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
    /// Preferred WSL distro for Linux-side checks (see [`Doctor::with_wsl_distro`]).
    wsl_distro: Option<String>,
    /// Whether macOS runs in the local Docker-OSX VM (see [`Doctor::with_local_vm`]).
    local_vm: bool,
    /// Whether SSH goes through a Cloudflare Tunnel (see [`Doctor::with_cloudflare_tunnel`]).
    cloudflare_tunnel: bool,
}

impl Doctor {
    /// Create a doctor. `bin_dir` is `%LOCALAPPDATA%\WinIOS-Studio\bin`.
    pub fn new(runner: SharedRunner, bin_dir: PathBuf, bus: Option<EventBus>) -> Self {
        Self {
            runner,
            bin_dir,
            bus,
            wsl_distro: None,
            local_vm: true,
            cloudflare_tunnel: false,
        }
    }

    /// Run every check (virtualization, WSL2, Docker, usbipd-win, libimobiledevice, ...).
    /// Never fails: problems are reported as [`winios_core::CheckStatus::Fail`] entries.
    /// Each result is also published as `AppEvent::DoctorCheck` when a bus is set.
    ///
    /// Results are returned in the order of [`checks::ids::ALL`]; independent
    /// checks run concurrently.
    #[tracing::instrument(skip(self))]
    pub async fn run_all(&self) -> Vec<DoctorCheck> {
        self.run_all_impl().await
    }
}

/// Installs missing dependencies via `winget` or official release downloads.
#[derive(Debug, Clone)]
pub struct Installer {
    runner: SharedRunner,
    bin_dir: PathBuf,
    bus: Option<EventBus>,
    /// Base URL release-archive paths are appended to.
    download_base: String,
    /// Download table (defaults to [`manifest::DOWNLOADS`]).
    downloads: Vec<DownloadAsset>,
    /// Optional preconfigured HTTP client.
    http: Option<reqwest::Client>,
}

impl Installer {
    /// Create an installer writing binaries into `bin_dir`.
    pub fn new(runner: SharedRunner, bin_dir: PathBuf, bus: Option<EventBus>) -> Self {
        Self {
            runner,
            bin_dir,
            bus,
            download_base: manifest::DEFAULT_DOWNLOAD_BASE.to_string(),
            downloads: manifest::DOWNLOADS.to_vec(),
            http: None,
        }
    }

    /// Attempt to fix every failing, `auto_fixable` check. Publishes
    /// `AppEvent::InstallProgress` events.
    ///
    /// Each attempted check yields one [`InstallOutcome`]; individual failures
    /// (including steps that need an elevated shell, reported as
    /// `installed: false, message: "run as administrator: …"`) are outcomes, not
    /// errors. Privileges are never escalated silently.
    #[tracing::instrument(skip(self, checks), fields(checks = checks.len()))]
    pub async fn install_missing(&self, checks: &[DoctorCheck]) -> Result<Vec<InstallOutcome>> {
        self.install_missing_impl(checks).await
    }
}
