//! Persistent configuration (`%APPDATA%\WinIOS-Studio\config.toml`).
//!
//! All sections use `#[serde(default)]` so partial / older config files load
//! cleanly. **Secrets are never stored**: certificate passwords are referenced by
//! environment-variable name only.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::paths;

/// Current config schema version.
pub const CONFIG_VERSION: u32 = 1;

/// Root configuration document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AppConfig {
    pub version: u32,
    pub general: GeneralConfig,
    pub vm: VmConfig,
    pub build: BuildConfig,
    pub signing: SigningConfig,
    pub usb: UsbConfig,
    pub telemetry: TelemetryConfig,
    pub mirror: MirrorConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            general: GeneralConfig::default(),
            vm: VmConfig::default(),
            build: BuildConfig::default(),
            signing: SigningConfig::default(),
            usb: UsbConfig::default(),
            telemetry: TelemetryConfig::default(),
            mirror: MirrorConfig::default(),
        }
    }
}

/// General settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GeneralConfig {
    /// `tracing` env-filter directive, e.g. `"info"` or `"winios=debug"`.
    pub log_level: String,
    /// WSL2 distro used for usbipd attach and libimobiledevice when running Linux-side tools.
    pub wsl_distro: String,
    /// Override for the downloaded-binaries directory.
    pub bin_dir: Option<PathBuf>,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            log_level: "info".into(),
            wsl_distro: "Ubuntu".into(),
            bin_dir: None,
        }
    }
}

/// Docker-OSX / KVM VM settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct VmConfig {
    pub container_name: String,
    pub image: String,
    /// macOS release to fetch from Apple recovery servers (e.g. "sonoma", "ventura").
    pub macos_version: String,
    pub cpus: u32,
    pub ram_gb: u32,
    pub disk_gb: u32,
    pub ssh_host: String,
    pub ssh_port: u16,
    pub ssh_user: String,
    pub ssh_key_path: Option<PathBuf>,
    /// Windows directory shared into the guest.
    pub shared_host_dir: Option<PathBuf>,
    /// Mount point of the shared directory inside macOS.
    pub shared_guest_dir: String,
}

impl Default for VmConfig {
    fn default() -> Self {
        Self {
            container_name: "winios-macos".into(),
            image: "sickcodes/docker-osx:latest".into(),
            macos_version: "sonoma".into(),
            cpus: 4,
            ram_gb: 8,
            disk_gb: 128,
            ssh_host: "127.0.0.1".into(),
            ssh_port: 50922,
            ssh_user: "user".into(),
            ssh_key_path: None,
            shared_host_dir: None,
            shared_guest_dir: "/Users/user/winios-shared".into(),
        }
    }
}

/// Build settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BuildConfig {
    /// Flutter / Xcode project on the Windows host.
    pub project_dir: Option<PathBuf>,
    /// Workspace path inside macOS where sources are synced.
    pub remote_workspace: String,
    /// Xcode scheme (xcodebuild only).
    pub scheme: Option<String>,
    /// Flutter flavor.
    pub flutter_flavor: Option<String>,
    /// `ExportOptions.plist` method: development | ad-hoc | app-store | enterprise.
    pub export_method: String,
    /// Persist CocoaPods / SPM caches between builds.
    pub persist_dependency_caches: bool,
    pub extra_args: Vec<String>,
}

impl Default for BuildConfig {
    fn default() -> Self {
        Self {
            project_dir: None,
            remote_workspace: "/Users/user/winios-shared/workspace".into(),
            scheme: None,
            flutter_flavor: None,
            export_method: "development".into(),
            persist_dependency_caches: true,
            extra_args: Vec::new(),
        }
    }
}

/// Signing strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SigningMode {
    /// Re-sign locally on Windows with `zsign` using a cert + profile.
    #[default]
    Zsign,
    /// Delegate to AltServer / Sideloadly (free Apple ID).
    Sideloader,
    /// Inject Apple Developer cert + profile into the build container keychain.
    AppleDeveloper,
    /// Do not sign (simulator builds / already signed).
    None,
}

/// Code signing settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SigningConfig {
    pub mode: SigningMode,
    /// `.p12` certificate path.
    pub certificate_path: Option<PathBuf>,
    /// Name of the environment variable holding the `.p12` password (never the password itself).
    pub certificate_password_env: Option<String>,
    /// `.mobileprovision` path.
    pub provisioning_profile: Option<PathBuf>,
    pub team_id: Option<String>,
    pub bundle_id_override: Option<String>,
}

impl Default for SigningConfig {
    fn default() -> Self {
        Self {
            mode: SigningMode::default(),
            certificate_path: None,
            certificate_password_env: Some("WINIOS_P12_PASSWORD".into()),
            provisioning_profile: None,
            team_id: None,
            bundle_id_override: None,
        }
    }
}

/// USB settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct UsbConfig {
    /// Automatically bind + attach Apple devices to WSL2.
    pub auto_attach: bool,
    pub poll_interval_ms: u64,
    /// Apple USB vendor id.
    pub apple_vendor_id: String,
}

impl Default for UsbConfig {
    fn default() -> Self {
        Self {
            auto_attach: true,
            poll_interval_ms: 2000,
            apple_vendor_id: "05ac".into(),
        }
    }
}

/// Syslog / audio telemetry settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TelemetryConfig {
    /// Only keep syslog lines from this process (e.g. "Runner").
    pub process_filter: Option<String>,
    pub default_threshold_db: f32,
    /// Ring-buffer size for retained syslog entries.
    pub max_buffered_entries: usize,
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            process_filter: Some("Runner".into()),
            default_threshold_db: -30.0,
            max_buffered_entries: 50_000,
        }
    }
}

/// Video capture backend for the mirror.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VideoBackend {
    #[default]
    UxPlay,
    QuickTimeUsb,
    /// Poll WebDriverAgent screenshots (slow fallback, always available).
    WdaScreenshot,
}

/// Screen mirror settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MirrorConfig {
    pub backend: VideoBackend,
    /// WebDriverAgent base URL (forwarded via iproxy).
    pub wda_url: String,
    /// Local TCP port where the capture helper publishes frames.
    pub video_port: u16,
    pub target_fps: u32,
}

impl Default for MirrorConfig {
    fn default() -> Self {
        Self {
            backend: VideoBackend::default(),
            wda_url: "http://127.0.0.1:8100".into(),
            video_port: 7100,
            target_fps: 60,
        }
    }
}

/// Thread-safe handle to a config file on disk.
#[derive(Debug, Clone)]
pub struct ConfigManager {
    path: PathBuf,
    inner: Arc<RwLock<AppConfig>>,
}

impl ConfigManager {
    /// Load from the default location, creating defaults if the file is missing.
    pub fn load_default() -> Result<Self> {
        Self::load_from(paths::config_file()?)
    }

    /// Load from `path`, using defaults if the file does not exist.
    pub fn load_from(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let config = if path.exists() {
            let text = std::fs::read_to_string(&path)?;
            toml::from_str::<AppConfig>(&text).map_err(|e| CoreError::Config {
                path: path.clone(),
                detail: e.to_string(),
            })?
        } else {
            AppConfig::default()
        };
        Ok(Self {
            path,
            inner: Arc::new(RwLock::new(config)),
        })
    }

    /// Path of the backing file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Snapshot of the current config.
    pub fn get(&self) -> AppConfig {
        match self.inner.read() {
            Ok(g) => g.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Replace the whole config and persist it.
    pub fn set(&self, config: AppConfig) -> Result<()> {
        {
            let mut g = match self.inner.write() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            *g = config;
        }
        self.save()
    }

    /// Mutate the config in place and persist it.
    pub fn update<F: FnOnce(&mut AppConfig)>(&self, f: F) -> Result<()> {
        let mut cfg = self.get();
        f(&mut cfg);
        self.set(cfg)
    }

    /// Atomically write the config to disk (write temp file, then rename).
    pub fn save(&self) -> Result<()> {
        let cfg = self.get();
        let text = toml::to_string_pretty(&cfg).map_err(|e| CoreError::Config {
            path: self.path.clone(),
            detail: e.to_string(),
        })?;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = self.path.with_extension("toml.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}
