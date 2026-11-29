//! `winios setup` — fixes failing, auto-fixable doctor checks via `winget`,
//! `wsl --install` and official release downloads. Never escalates privileges
//! on its own: steps that need an elevated shell are reported back to the user.

use std::time::Duration;

use winios_core::{
    AppEvent, CheckStatus, CommandOutput, CommandSpec, CoreError, DoctorCheck, InstallProgress,
};

use crate::checks::{self, ids};
use crate::download;
use crate::manifest::{self, DownloadAsset, WingetPackage};
use crate::{BootstrapError, InstallOutcome, Installer, Result};

/// winget / wsl installs can legitimately take a long time.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const ELEVATION_TIMEOUT: Duration = Duration::from_secs(30);

/// PowerShell snippet printing `True` when the current process is elevated.
pub const IS_ELEVATED_SCRIPT: &str = "([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)";

/// The command used to install WSL / enable its Windows features.
pub const WSL_INSTALL_COMMAND: &str = "wsl --install --no-distribution";

/// winget result codes (HRESULTs as returned in the process exit code).
pub mod winget_codes {
    /// `APPINSTALLER_CLI_ERROR_UPDATE_NOT_APPLICABLE` — already at the latest version.
    pub const UPDATE_NOT_APPLICABLE: i32 = 0x8A15_002B_u32 as i32;
    /// `APPINSTALLER_CLI_ERROR_PACKAGE_ALREADY_INSTALLED`.
    pub const PACKAGE_ALREADY_INSTALLED: i32 = 0x8A15_0061_u32 as i32;
    /// `APPINSTALLER_CLI_ERROR_INSTALL_REBOOT_REQUIRED_TO_FINISH`.
    pub const REBOOT_REQUIRED_TO_FINISH: i32 = 0x8A15_0109_u32 as i32;
    /// `APPINSTALLER_CLI_ERROR_INSTALL_REBOOT_REQUIRED_FOR_INSTALL`.
    pub const REBOOT_REQUIRED_FOR_INSTALL: i32 = 0x8A15_010A_u32 as i32;
    /// MSI `ERROR_SUCCESS_REBOOT_REQUIRED`.
    pub const MSI_SUCCESS_REBOOT_REQUIRED: i32 = 3010;
}

/// One planned fix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallAction {
    /// `wsl --install --no-distribution` (needs elevation; fixes every listed check).
    EnableWsl { check_ids: Vec<String> },
    /// `winget install --id <package.id> -e ...`.
    Winget {
        check_id: String,
        package: WingetPackage,
    },
    /// Download + extract a release archive into `bin_dir`.
    Download {
        check_id: String,
        asset: DownloadAsset,
    },
    /// The check claims to be auto-fixable but no installer step is known.
    Unsupported { check_id: String },
}

impl InstallAction {
    /// Check ids this action addresses.
    pub fn check_ids(&self) -> Vec<String> {
        match self {
            InstallAction::EnableWsl { check_ids } => check_ids.clone(),
            InstallAction::Winget { check_id, .. }
            | InstallAction::Download { check_id, .. }
            | InstallAction::Unsupported { check_id } => vec![check_id.clone()],
        }
    }

    /// Short description (for `winios setup --dry-run` style output).
    pub fn describe(&self) -> String {
        match self {
            InstallAction::EnableWsl { .. } => WSL_INSTALL_COMMAND.to_string(),
            InstallAction::Winget { package, .. } => {
                format!("winget install --id {} -e", package.id)
            }
            InstallAction::Download { asset, .. } => {
                format!("download {} {}", asset.component, asset.version)
            }
            InstallAction::Unsupported { check_id } => {
                format!("no automatic fix for `{check_id}`")
            }
        }
    }
}

fn outcome(
    check_id: &str,
    installed: bool,
    message: impl Into<String>,
    reboot: bool,
) -> InstallOutcome {
    InstallOutcome {
        check_id: check_id.to_string(),
        installed,
        message: message.into(),
        reboot_required: reboot,
    }
}

fn last_meaningful_line(out: &CommandOutput) -> String {
    let text = checks::decode_wsl_output(&format!("{}\n{}", out.stdout, out.stderr));
    text.lines()
        .map(str::trim)
        .rev()
        .find(|l| !l.is_empty() && l.chars().any(char::is_alphanumeric))
        .unwrap_or("")
        .to_string()
}

impl Installer {
    /// Download release archives from `base` instead of
    /// [`manifest::DEFAULT_DOWNLOAD_BASE`] (mirrors, tests).
    pub fn with_download_base(mut self, base: impl Into<String>) -> Self {
        self.download_base = base.into();
        self
    }

    /// Replace the download table (defaults to [`manifest::DOWNLOADS`]).
    pub fn with_downloads(mut self, downloads: Vec<DownloadAsset>) -> Self {
        self.downloads = downloads;
        self
    }

    /// Use a preconfigured HTTP client (proxy settings, custom TLS roots, ...).
    pub fn with_http_client(mut self, client: reqwest::Client) -> Self {
        self.http = Some(client);
        self
    }

    /// Directory binaries are extracted into.
    pub fn bin_dir(&self) -> &std::path::Path {
        &self.bin_dir
    }

    /// Plan the fixes for every failing (or warning), `auto_fixable` check —
    /// without executing anything. WSL steps come first, then winget packages,
    /// then downloads.
    pub fn plan(&self, checks: &[DoctorCheck]) -> Vec<InstallAction> {
        let mut wsl = Vec::new();
        let mut winget = Vec::new();
        let mut downloads = Vec::new();
        let mut unsupported = Vec::new();
        for c in checks
            .iter()
            .filter(|c| c.auto_fixable && matches!(c.status, CheckStatus::Fail | CheckStatus::Warn))
        {
            let id = c.id.as_str();
            if id == ids::WSL2 || id == ids::WINDOWS_FEATURES {
                if !wsl.iter().any(|w: &String| w == id) {
                    wsl.push(id.to_string());
                }
            } else if let Some(package) = manifest::winget_for(id) {
                winget.push(InstallAction::Winget {
                    check_id: id.to_string(),
                    package: *package,
                });
            } else if let Some(asset) = self.downloads.iter().find(|d| d.check_id == id) {
                downloads.push(InstallAction::Download {
                    check_id: id.to_string(),
                    asset: *asset,
                });
            } else {
                unsupported.push(InstallAction::Unsupported {
                    check_id: id.to_string(),
                });
            }
        }
        let mut plan = Vec::new();
        if !wsl.is_empty() {
            plan.push(InstallAction::EnableWsl { check_ids: wsl });
        }
        plan.extend(winget);
        plan.extend(downloads);
        plan.extend(unsupported);
        plan
    }

    pub(crate) async fn install_missing_impl(
        &self,
        checks: &[DoctorCheck],
    ) -> Result<Vec<InstallOutcome>> {
        let plan = self.plan(checks);
        if plan.is_empty() {
            tracing::info!("nothing to install");
            return Ok(Vec::new());
        }
        let mut outcomes = Vec::new();
        for action in plan {
            tracing::info!(action = %action.describe(), "install step");
            let result = match &action {
                InstallAction::EnableWsl { check_ids } => self.install_wsl(check_ids).await,
                InstallAction::Winget { check_id, package } => {
                    vec![self.install_winget(check_id, package).await]
                }
                InstallAction::Download { check_id, asset } => {
                    vec![self.install_download(check_id, asset).await]
                }
                InstallAction::Unsupported { check_id } => vec![outcome(
                    check_id,
                    false,
                    "no automatic fix is available; follow the doctor's fix hint",
                    false,
                )],
            };
            for o in &result {
                if o.installed {
                    tracing::info!(check = %o.check_id, message = %o.message, "installed");
                } else {
                    tracing::warn!(check = %o.check_id, message = %o.message, "not installed");
                }
            }
            outcomes.extend(result);
        }
        Ok(outcomes)
    }

    fn progress(
        &self,
        component: &str,
        message: impl Into<String>,
        percent: Option<f32>,
        done: bool,
    ) {
        if let Some(bus) = &self.bus {
            bus.publish(AppEvent::InstallProgress(InstallProgress {
                component: component.to_string(),
                message: message.into(),
                percent,
                done,
            }));
        }
    }

    /// Whether this process runs elevated (unknown = not elevated).
    async fn is_elevated(&self) -> bool {
        let spec = CommandSpec::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                IS_ELEVATED_SCRIPT,
            ])
            .timeout(ELEVATION_TIMEOUT);
        match self.runner.run(&spec).await {
            Ok(o) if o.success() => o.stdout.trim().eq_ignore_ascii_case("true"),
            Ok(_) => false,
            Err(e) => {
                tracing::debug!(error = %e, "could not determine elevation");
                false
            }
        }
    }

    async fn install_wsl(&self, check_ids: &[String]) -> Vec<InstallOutcome> {
        let component = "WSL";
        let all = |installed: bool, msg: &str, reboot: bool| {
            check_ids
                .iter()
                .map(|id| outcome(id, installed, msg, reboot))
                .collect::<Vec<_>>()
        };
        if !self.is_elevated().await {
            let msg = format!("run as administrator: {WSL_INSTALL_COMMAND}");
            self.progress(component, msg.clone(), None, true);
            return all(false, &msg, false);
        }
        self.progress(
            component,
            format!("running {WSL_INSTALL_COMMAND}"),
            None,
            false,
        );
        let spec = CommandSpec::new("wsl")
            .env("WSL_UTF8", "1")
            .args(["--install", "--no-distribution"])
            .timeout(INSTALL_TIMEOUT);
        let (installed, msg, reboot) = match self.runner.run(&spec).await {
            Ok(o) if o.success() || o.code == Some(winget_codes::MSI_SUCCESS_REBOOT_REQUIRED) => (
                true,
                "WSL installed; reboot Windows to finish enabling it".to_string(),
                true,
            ),
            Ok(o) => (
                false,
                format!(
                    "{WSL_INSTALL_COMMAND} failed (exit {:?}): {}",
                    o.code,
                    last_meaningful_line(&o)
                ),
                false,
            ),
            Err(CoreError::BinaryNotFound(_)) => (
                false,
                "wsl.exe not found; update Windows or enable the WSL optional features manually"
                    .to_string(),
                false,
            ),
            Err(e) => (false, format!("{WSL_INSTALL_COMMAND} failed: {e}"), false),
        };
        self.progress(component, msg.clone(), installed.then_some(100.0), true);
        all(installed, &msg, reboot)
    }

    fn winget_spec(verb: &str, package: &WingetPackage) -> CommandSpec {
        CommandSpec::new("winget")
            .args([verb, "--id", package.id, "-e"])
            .args([
                "--accept-source-agreements",
                "--accept-package-agreements",
                "--silent",
            ])
            .timeout(INSTALL_TIMEOUT)
    }

    /// Install one winget package on demand (e.g. [`crate::manifest::VNC_VIEWER`]).
    #[tracing::instrument(skip(self))]
    pub async fn install_package(&self, package: &WingetPackage) -> InstallOutcome {
        self.install_winget(package.check_id, package).await
    }

    async fn install_winget(&self, check_id: &str, package: &WingetPackage) -> InstallOutcome {
        use winget_codes as wc;
        let component = package.component;
        self.progress(
            component,
            format!("winget install {}", package.id),
            None,
            false,
        );
        let mut verb = "install";
        let mut result = self.runner.run(&Self::winget_spec(verb, package)).await;
        if matches!(&result, Ok(o) if o.code == Some(wc::PACKAGE_ALREADY_INSTALLED)) {
            verb = "upgrade";
            self.progress(
                component,
                format!("winget upgrade {}", package.id),
                None,
                false,
            );
            result = self.runner.run(&Self::winget_spec(verb, package)).await;
        }
        let o = match result {
            Ok(o) => o,
            Err(CoreError::BinaryNotFound(_)) => {
                let msg =
                    "winget is not available; install \"App Installer\" from the Microsoft Store";
                self.progress(component, msg, None, true);
                return outcome(check_id, false, msg, false);
            }
            Err(e) => {
                let msg = format!("winget {verb} {} failed: {e}", package.id);
                self.progress(component, msg.clone(), None, true);
                return outcome(check_id, false, msg, false);
            }
        };
        let reboot_codes = [
            wc::REBOOT_REQUIRED_TO_FINISH,
            wc::REBOOT_REQUIRED_FOR_INSTALL,
            wc::MSI_SUCCESS_REBOOT_REQUIRED,
        ];
        let result = match o.code {
            Some(0) => outcome(
                check_id,
                true,
                if package.reboot_required {
                    format!("{component} installed; sign out and back in (or reboot) before using it")
                } else {
                    format!("{component} installed")
                },
                package.reboot_required,
            ),
            Some(code) if code == wc::UPDATE_NOT_APPLICABLE => outcome(
                check_id,
                true,
                format!("{component} is already installed and up to date; open a new terminal so PATH changes apply"),
                false,
            ),
            Some(code) if reboot_codes.contains(&code) => outcome(
                check_id,
                true,
                format!("{component} installed; reboot Windows to finish"),
                true,
            ),
            code => {
                let line = last_meaningful_line(&o);
                let msg = if checks::is_elevation_error(&line) {
                    format!(
                        "run as administrator: winget {verb} --id {} -e",
                        package.id
                    )
                } else {
                    format!(
                        "winget {verb} {} failed (exit {}): {line}",
                        package.id,
                        code.map_or_else(|| "none".to_string(), |c| format!("0x{:08X}", c as u32))
                    )
                };
                outcome(check_id, false, msg, false)
            }
        };
        self.progress(
            component,
            result.message.clone(),
            result.installed.then_some(100.0),
            true,
        );
        result
    }

    async fn install_download(&self, check_id: &str, asset: &DownloadAsset) -> InstallOutcome {
        let component = asset.component;
        match self.download_and_extract(asset).await {
            Ok(missing) if missing.is_empty() => {
                let msg = format!(
                    "{component} {} installed into {}",
                    asset.version,
                    self.bin_dir.display()
                );
                self.progress(component, msg.clone(), Some(100.0), true);
                outcome(check_id, true, msg, false)
            }
            Ok(missing) => {
                let msg = format!(
                    "{component} archive extracted but is missing: {}",
                    missing.join(", ")
                );
                self.progress(component, msg.clone(), None, true);
                outcome(check_id, false, msg, false)
            }
            Err(e) => {
                let msg = format!("{component} installation failed: {e}");
                self.progress(component, msg.clone(), None, true);
                outcome(check_id, false, msg, false)
            }
        }
    }

    /// Download, verify and extract `asset`; returns the `provides` entries that
    /// are still missing afterwards.
    async fn download_and_extract(&self, asset: &DownloadAsset) -> Result<Vec<String>> {
        let component = asset.component;
        let client = match &self.http {
            Some(c) => c.clone(),
            None => reqwest::Client::builder()
                .user_agent(concat!(
                    "winios-studio-bootstrap/",
                    env!("CARGO_PKG_VERSION")
                ))
                .build()?,
        };
        let url = asset.url(&self.download_base);
        let staging = self.bin_dir.join(".downloads");
        let archive = staging.join(format!("{}.part", asset.file_name()));
        self.progress(component, format!("downloading {url}"), Some(0.0), false);

        let mut last_reported: Option<u32> = None;
        download::download_to_file(&client, &url, &archive, asset.sha256, |done, total| {
            let Some(total) = total.filter(|t| *t > 0) else {
                return;
            };
            let pct = ((done.saturating_mul(100)) / total).min(100) as u32;
            if last_reported != Some(pct) {
                last_reported = Some(pct);
                // Downloads account for 0..=90 %; extraction finishes the bar.
                self.progress(
                    component,
                    format!("downloading ({done} / {total} bytes)"),
                    Some(pct as f32 * 0.9),
                    false,
                );
            }
        })
        .await?;

        self.progress(component, "extracting", Some(90.0), false);
        let bin_dir = self.bin_dir.clone();
        let archive_path = archive.clone();
        let extracted = tokio::task::spawn_blocking(move || {
            download::extract_zip_flat(&archive_path, &bin_dir)
        })
        .await
        .map_err(|e| BootstrapError::InstallFailed {
            component: component.to_string(),
            detail: format!("extraction task failed: {e}"),
        });
        let _ = tokio::fs::remove_file(&archive).await;
        let extracted = extracted??;
        tracing::debug!(files = extracted.len(), "archive extracted");

        let mut missing = Vec::new();
        for exe in asset.provides {
            let with_ext = self.bin_dir.join(format!("{exe}.exe"));
            let bare = self.bin_dir.join(exe);
            let present = tokio::fs::try_exists(&with_ext).await.unwrap_or(false)
                || tokio::fs::try_exists(&bare).await.unwrap_or(false);
            if !present {
                missing.push((*exe).to_string());
            }
        }
        Ok(missing)
    }
}
