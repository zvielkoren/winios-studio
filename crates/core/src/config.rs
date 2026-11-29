//! Persistent configuration (`%APPDATA%\WinIOS-Studio\config.toml`).
//!
//! All sections use `#[serde(default)]` so partial / older config files load
//! cleanly. **Secrets are never stored**: certificate passwords are referenced by
//! environment-variable name only.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::paths;

pub mod migrate;
mod validate;

pub use migrate::{migrate_document, MigrationFn, MigrationReport, MIGRATIONS};
pub use validate::{
    ConfigIssue, IssueSeverity, EXPORT_METHODS, KNOWN_MACOS_VERSIONS, MIRROR_FPS_RANGE,
    TELEMETRY_BUFFER_RANGE, UPDATE_INTERVAL_HOURS_RANGE, USB_POLL_MS_RANGE, VM_CPUS_RANGE,
    VM_DISK_GB_RANGE, VM_DISK_GB_RECOMMENDED, VM_RAM_GB_RANGE, VM_RAM_GB_RECOMMENDED,
};

/// Current config schema version.
pub const CONFIG_VERSION: u32 = 1;

impl AppConfig {
    /// Check semantic constraints (resource bounds, port ranges, URL shape,
    /// non-empty names, signing consistency, ...). An empty result means the
    /// config is fully valid; see [`AppConfig::has_errors`].
    ///
    /// ```
    /// use winios_core::AppConfig;
    /// let mut cfg = AppConfig::default();
    /// assert!(!AppConfig::has_errors(&cfg.validate()));
    /// cfg.vm.cpus = 0;
    /// assert!(cfg.validate().iter().any(|i| i.field == "vm.cpus" && i.is_error()));
    /// ```
    pub fn validate(&self) -> Vec<ConfigIssue> {
        validate::validate(self)
    }

    /// Whether any of `issues` is an error (warnings are ignored).
    pub fn has_errors(issues: &[ConfigIssue]) -> bool {
        issues.iter().any(ConfigIssue::is_error)
    }

    /// Serialize to pretty TOML (the on-disk format).
    pub fn to_toml_string(&self) -> Result<String> {
        toml::to_string_pretty(self).map_err(|e| CoreError::parse("config", e.to_string()))
    }

    /// Parse a TOML document, running schema migrations first. Missing keys and
    /// sections take their defaults.
    pub fn from_toml_str(text: &str) -> Result<Self> {
        Self::from_toml_str_with_report(text).map(|(cfg, _)| cfg)
    }

    /// Like [`AppConfig::from_toml_str`], also reporting which migrations ran.
    pub fn from_toml_str_with_report(text: &str) -> Result<(Self, MigrationReport)> {
        let mut doc: toml::Table =
            toml::from_str(text).map_err(|e| CoreError::parse("config", e.to_string()))?;
        let report = migrate_document(&mut doc)?;
        let cfg = if report.migrated() {
            toml::Value::Table(doc)
                .try_into::<AppConfig>()
                .map_err(|e| CoreError::parse("config", e.to_string()))?
        } else {
            // Re-parse from text for precise (line/column) error messages.
            toml::from_str::<AppConfig>(text)
                .map_err(|e| CoreError::parse("config", e.to_string()))?
        };
        Ok((cfg, report))
    }
}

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
    pub updates: UpdateConfig,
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
            updates: UpdateConfig::default(),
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

/// Where macOS runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VmMode {
    /// A Mac or macOS VM elsewhere (e.g. on a Proxmox server), reached over SSH at
    /// `ssh_host:ssh_port`. WinIOS does not start, stop or create it.
    #[default]
    Remote,
    /// The Docker-OSX container on this PC, managed by WinIOS.
    Local,
}

/// How WinIOS reaches a remote Mac's SSH server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SshTransport {
    /// Plain TCP to `ssh_host:ssh_port` (LAN, VPN or a forwarded port).
    #[default]
    Direct,
    /// SSH over HTTPS/WebSocket: `ssh_host` is a hostname that leads to the Mac's
    /// SSH, either a Cloudflare Tunnel public hostname of type SSH or a reverse proxy
    /// such as Nginx Proxy Manager in front of an SSH-over-WebSocket bridge
    /// (`deploy/ssh-bridge`). `cloudflared access ssh` carries the connection, so
    /// no SSH port is open. Requires `cloudflared` on this PC.
    CloudflareTunnel,
}

/// `ProxyCommand` used for [`SshTransport::CloudflareTunnel`].
pub const CLOUDFLARED_PROXY_COMMAND: &str = "cloudflared access ssh --hostname %h";

/// macOS host settings: a remote Mac, or the local Docker-OSX / KVM VM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct VmConfig {
    /// Where macOS runs. New configs default to [`VmMode::Remote`]; configs written
    /// before this field existed have no value and keep using the local VM (see
    /// [`VmConfig::mode`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<VmMode>,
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
    /// How a remote Mac is reached (ignored for the local VM).
    pub ssh_transport: SshTransport,
    /// Windows directory shared into the guest.
    pub shared_host_dir: Option<PathBuf>,
    /// Mount point of the shared directory inside macOS.
    pub shared_guest_dir: String,
}

impl Default for VmConfig {
    fn default() -> Self {
        Self {
            mode: Some(VmMode::Remote),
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
            ssh_transport: SshTransport::Direct,
            shared_host_dir: None,
            shared_guest_dir: "/Users/user/winios-shared".into(),
        }
    }
}

impl VmConfig {
    /// Effective mode: an unset `mode` (config from before remote Macs were
    /// supported) means the local VM.
    pub fn mode(&self) -> VmMode {
        self.mode.unwrap_or(VmMode::Local)
    }

    /// Whether macOS is a remote Mac that WinIOS only reaches over SSH.
    pub fn is_remote(&self) -> bool {
        self.mode() == VmMode::Remote
    }

    /// Whether a remote Mac's address still needs to be entered (empty or the
    /// local loopback default).
    pub fn remote_host_missing(&self) -> bool {
        let host = self.ssh_host.trim();
        self.is_remote()
            && (host.is_empty()
                || host.eq_ignore_ascii_case("localhost")
                || host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback()))
    }

    /// Whether SSH goes through a Cloudflare Tunnel (remote Mac only).
    pub fn uses_cloudflare_tunnel(&self) -> bool {
        self.is_remote() && self.ssh_transport == SshTransport::CloudflareTunnel
    }

    /// Extra `ssh` / `scp` options for the transport, e.g.
    /// `-o ProxyCommand=cloudflared access ssh --hostname %h`. Empty for direct SSH.
    pub fn ssh_transport_options(&self) -> Vec<String> {
        if self.uses_cloudflare_tunnel() {
            vec![
                "-o".into(),
                format!("ProxyCommand={CLOUDFLARED_PROXY_COMMAND}"),
            ]
        } else {
            Vec::new()
        }
    }

    /// Host directory shared into macOS over 9p. Only the local VM can mount it;
    /// a remote Mac gets sources over `scp` instead.
    pub fn active_shared_host_dir(&self) -> Option<&std::path::Path> {
        if self.is_remote() {
            None
        } else {
            self.shared_host_dir.as_deref()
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
    /// AirPlay receiver (`uxplay`), smooth H.264 video over Wi-Fi.
    UxPlay,
    QuickTimeUsb,
    /// Poll WebDriverAgent screenshots (slow fallback, always available).
    WdaScreenshot,
    /// Poll `idevicescreenshot` over USB (libimobiledevice). Nothing extra to
    /// install, a few frames per second; needs the developer disk image mounted.
    #[default]
    UsbScreenshot,
}

/// Screen mirror settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MirrorConfig {
    pub backend: VideoBackend,
    /// WebDriverAgent base URL (forwarded via iproxy).
    pub wda_url: String,
    /// Local port where the capture helper publishes frames
    /// (UDP RTP for UxPlay, TCP Annex-B for QuickTime USB; unused by the
    /// screenshot backends).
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

/// Release channel used by the update check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UpdateChannel {
    /// Only published, non-prerelease GitHub releases.
    #[default]
    Stable,
    /// Also consider prereleases (`-beta.1`, `-rc.2`, ...).
    Prerelease,
}

/// Update-check settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct UpdateConfig {
    /// Check for a new release when the desktop app starts.
    pub check_on_startup: bool,
    /// Minimum hours between automatic checks.
    pub check_interval_hours: u32,
    pub channel: UpdateChannel,
    /// GitHub repository publishing releases, as `owner/name`.
    pub repository: String,
    /// GitHub REST API base URL (override for GitHub Enterprise or tests).
    pub api_base_url: String,
    /// A version the user chose to skip (no automatic prompt for it).
    pub skipped_version: Option<String>,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            check_on_startup: true,
            check_interval_hours: 24,
            channel: UpdateChannel::default(),
            repository: "zvielkoren/winios-studio".into(),
            api_base_url: "https://api.github.com".into(),
            skipped_version: None,
        }
    }
}

/// Thread-safe handle to a config file on disk.
///
/// Clones share the same in-memory config. All methods are synchronous and do
/// small blocking file IO; from async code call them at startup or wrap them in
/// `tokio::task::spawn_blocking` if they sit on a hot path.
#[derive(Debug, Clone)]
pub struct ConfigManager {
    path: PathBuf,
    inner: Arc<RwLock<AppConfig>>,
    /// Serializes writes to the file across clones.
    save_lock: Arc<Mutex<()>>,
}

fn config_err(path: &Path, err: impl std::fmt::Display) -> CoreError {
    CoreError::Config {
        path: path.to_path_buf(),
        detail: err.to_string(),
    }
}

/// Read + migrate + parse a config file. Returns `None` if it does not exist.
fn read_config_file(path: &Path) -> Result<Option<(AppConfig, MigrationReport)>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(config_err(path, e)),
    };
    // Tolerate a UTF-8 BOM written by Notepad.
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    AppConfig::from_toml_str_with_report(text)
        .map(Some)
        .map_err(|e| match e {
            CoreError::Parse { detail, .. } => config_err(path, detail),
            other => other,
        })
}

/// Atomically write `text` to `path`: write a uniquely named sibling temp file,
/// flush it to disk, then rename it over the target.
fn write_atomic(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;

    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| config_err(path, e))?;
    }
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "config.toml".into());
    let tmp = path.with_file_name(format!(
        ".{file_name}.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let result = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(config_err(path, e));
    }
    Ok(())
}

impl ConfigManager {
    fn from_parts(path: PathBuf, config: AppConfig) -> Self {
        Self {
            path,
            inner: Arc::new(RwLock::new(config)),
            save_lock: Arc::new(Mutex::new(())),
        }
    }

    /// An in-memory manager for `config` that will save to `path` (nothing is
    /// read or written until [`ConfigManager::save`]).
    pub fn with_config(path: impl Into<PathBuf>, config: AppConfig) -> Self {
        Self::from_parts(path.into(), config)
    }

    /// Load from the default location, using defaults if the file is missing
    /// (nothing is written; see [`ConfigManager::load_or_init`]).
    pub fn load_default() -> Result<Self> {
        Self::load_from(paths::config_file()?)
    }

    /// Load from `path`, using defaults if the file does not exist. Older schema
    /// versions are migrated in memory (not written back).
    pub fn load_from(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let config = read_config_file(&path)?
            .map(|(cfg, _)| cfg)
            .unwrap_or_default();
        Ok(Self::from_parts(path, config))
    }

    /// Load from the default location (`%APPDATA%\WinIOS-Studio\config.toml`),
    /// writing defaults on first run. See [`ConfigManager::load_or_init_at`].
    #[tracing::instrument(level = "debug")]
    pub fn load_or_init() -> Result<Self> {
        Self::load_or_init_at(paths::config_file()?)
    }

    /// Load from `path`; if it does not exist, write the defaults there first.
    /// If the file used an older schema, it is migrated and rewritten, keeping
    /// the original as `<stem>.v<old>.bak` (e.g. `config.v1.bak`) next to it.
    pub fn load_or_init_at(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        match read_config_file(&path)? {
            None => {
                tracing::info!(path = %path.display(), "writing default configuration");
                let mgr = Self::from_parts(path, AppConfig::default());
                mgr.save()?;
                Ok(mgr)
            }
            Some((cfg, report)) => {
                let mgr = Self::from_parts(path, cfg);
                if report.migrated() {
                    let backup = mgr.path.with_extension(format!("v{}.bak", report.from));
                    std::fs::copy(&mgr.path, &backup).map_err(|e| config_err(&backup, e))?;
                    tracing::info!(
                        from = report.from,
                        to = report.to,
                        backup = %backup.display(),
                        "rewriting migrated configuration"
                    );
                    mgr.save()?;
                }
                Ok(mgr)
            }
        }
    }

    /// Re-read the file from disk, replacing the in-memory config (defaults if
    /// the file has been deleted).
    pub fn reload(&self) -> Result<AppConfig> {
        let cfg = read_config_file(&self.path)?
            .map(|(cfg, _)| cfg)
            .unwrap_or_default();
        {
            let mut g = match self.inner.write() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            *g = cfg.clone();
        }
        Ok(cfg)
    }

    /// Validate the current config (see [`AppConfig::validate`]).
    pub fn validate(&self) -> Vec<ConfigIssue> {
        self.get().validate()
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

    /// Mutate the config in place and persist it. The closure runs under the
    /// write lock, so concurrent updates never lose each other's changes.
    pub fn update<F: FnOnce(&mut AppConfig)>(&self, f: F) -> Result<()> {
        {
            let mut g = match self.inner.write() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            f(&mut g);
        }
        self.save()
    }

    /// Atomically write the config to disk (unique temp file + fsync + rename),
    /// serialized across clones of this manager.
    pub fn save(&self) -> Result<()> {
        let _guard = match self.save_lock.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        // Snapshot under the save lock so the newest config always wins.
        let cfg = self.get();
        let text = cfg
            .to_toml_string()
            .map_err(|e| config_err(&self.path, e))?;
        write_atomic(&self.path, &text)?;
        tracing::debug!(path = %self.path.display(), "configuration saved");
        Ok(())
    }
}
