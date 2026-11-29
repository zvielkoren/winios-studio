//! Semantic validation of [`AppConfig`].

use std::fmt;

use serde::{Deserialize, Serialize};

use super::{AppConfig, SigningMode, VideoBackend, CONFIG_VERSION};

/// Minimum / maximum vCPUs for the macOS guest.
pub const VM_CPUS_RANGE: (u32, u32) = (1, 64);
/// Minimum / maximum guest RAM in GiB.
pub const VM_RAM_GB_RANGE: (u32, u32) = (2, 512);
/// Minimum / maximum guest disk size in GiB.
pub const VM_DISK_GB_RANGE: (u32, u32) = (32, 8192);
/// Recommended minimum RAM (GiB) for Xcode builds.
pub const VM_RAM_GB_RECOMMENDED: u32 = 8;
/// Recommended minimum disk (GiB) for macOS + Xcode.
pub const VM_DISK_GB_RECOMMENDED: u32 = 80;
/// Allowed `usb.pollIntervalMs` range.
pub const USB_POLL_MS_RANGE: (u64, u64) = (250, 60_000);
/// Allowed `updates.checkIntervalHours` range (1 hour .. 30 days).
pub const UPDATE_INTERVAL_HOURS_RANGE: (u32, u32) = (1, 720);

/// Allowed `mirror.targetFps` range.
pub const MIRROR_FPS_RANGE: (u32, u32) = (1, 240);
/// Allowed `telemetry.maxBufferedEntries` range.
pub const TELEMETRY_BUFFER_RANGE: (usize, usize) = (100, 10_000_000);

/// `ExportOptions.plist` methods accepted by `xcodebuild -exportArchive`.
pub const EXPORT_METHODS: &[&str] = &[
    "development",
    "ad-hoc",
    "app-store",
    "app-store-connect",
    "enterprise",
    "release-testing",
    "debugging",
    "validation",
];

/// macOS releases known to Docker-OSX / Apple recovery servers.
pub const KNOWN_MACOS_VERSIONS: &[&str] = &[
    "high-sierra",
    "mojave",
    "catalina",
    "big-sur",
    "monterey",
    "ventura",
    "sonoma",
    "sequoia",
    "tahoe",
];

/// How serious a [`ConfigIssue`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IssueSeverity {
    /// Works, but probably not what the user wants.
    Warning,
    /// The setting cannot work; the dependent feature will fail.
    Error,
}

/// One problem found by [`AppConfig::validate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigIssue {
    /// Severity.
    pub severity: IssueSeverity,
    /// Dotted path of the offending key as it appears in `config.toml`,
    /// e.g. `"vm.ramGb"`.
    pub field: String,
    /// Human readable explanation, including the accepted range when relevant.
    pub message: String,
}

impl ConfigIssue {
    /// An error-level issue.
    pub fn error(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: IssueSeverity::Error,
            field: field.into(),
            message: message.into(),
        }
    }

    /// A warning-level issue.
    pub fn warning(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: IssueSeverity::Warning,
            field: field.into(),
            message: message.into(),
        }
    }

    /// Whether this issue is an error.
    pub fn is_error(&self) -> bool {
        self.severity == IssueSeverity::Error
    }
}

impl fmt::Display for ConfigIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sev = match self.severity {
            IssueSeverity::Warning => "warning",
            IssueSeverity::Error => "error",
        };
        write!(f, "{sev}: {}: {}", self.field, self.message)
    }
}

#[derive(Default)]
struct Issues(Vec<ConfigIssue>);

impl Issues {
    fn error(&mut self, field: &str, message: impl Into<String>) {
        self.0.push(ConfigIssue::error(field, message));
    }

    fn warn(&mut self, field: &str, message: impl Into<String>) {
        self.0.push(ConfigIssue::warning(field, message));
    }

    fn non_empty(&mut self, field: &str, value: &str) -> bool {
        if value.trim().is_empty() {
            self.error(field, "must not be empty");
            false
        } else {
            true
        }
    }

    fn range<T: PartialOrd + fmt::Display + Copy>(
        &mut self,
        field: &str,
        value: T,
        (lo, hi): (T, T),
    ) -> bool {
        if value < lo || value > hi {
            self.error(
                field,
                format!("{value} is out of range (allowed {lo}..={hi})"),
            );
            false
        } else {
            true
        }
    }

    fn port(&mut self, field: &str, port: u16) {
        if port == 0 {
            self.error(field, "port must be in 1..=65535");
        }
    }

    fn unix_abs(&mut self, field: &str, value: &str) {
        if self.non_empty(field, value) && !value.starts_with('/') {
            self.error(
                field,
                format!("`{value}` must be an absolute macOS path (starting with `/`)"),
            );
        }
    }

    fn opt_non_empty(&mut self, field: &str, value: Option<&str>) {
        if let Some(v) = value {
            self.non_empty(field, v);
        }
    }
}

/// Docker container names: `[a-zA-Z0-9][a-zA-Z0-9_.-]*`.
fn is_valid_container_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// Environment variable names: `[A-Za-z_][A-Za-z0-9_]*`.
pub(crate) fn is_valid_env_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Reverse-DNS bundle identifier: at least two dot-separated, non-empty
/// segments of `[A-Za-z0-9-]`.
fn is_valid_bundle_id(id: &str) -> bool {
    let segs: Vec<&str> = id.split('.').collect();
    segs.len() >= 2
        && segs
            .iter()
            .all(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
}

/// Apple team id: exactly 10 upper-case alphanumerics.
fn is_valid_team_id(id: &str) -> bool {
    id.len() == 10
        && id
            .chars()
            .all(|c| c.is_ascii_digit() || c.is_ascii_uppercase())
}

/// `owner/name` with GitHub's allowed characters.
fn is_valid_github_repo(repo: &str) -> bool {
    let ok = |s: &str| {
        !s.is_empty()
            && s.len() <= 100
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    matches!(repo.split_once('/'), Some((o, n)) if ok(o) && ok(n) && !n.contains('/'))
}

/// Validate an `http(s)://host[:port][/path]` URL; returns the effective port.
fn check_http_url(issues: &mut Issues, field: &str, value: &str) -> Option<u16> {
    if !issues.non_empty(field, value) {
        return None;
    }
    match url::Url::parse(value) {
        Ok(u) => {
            if !matches!(u.scheme(), "http" | "https") {
                issues.error(field, format!("`{value}` must use http:// or https://"));
                return None;
            }
            if u.host_str().map_or(true, str::is_empty) {
                issues.error(field, format!("`{value}` has no host"));
                return None;
            }
            if u.query().is_some() || u.fragment().is_some() {
                issues.warn(field, "query strings and fragments are ignored");
            }
            u.port_or_known_default()
        }
        Err(e) => {
            issues.error(field, format!("`{value}` is not a valid URL: {e}"));
            None
        }
    }
}

pub(super) fn validate(cfg: &AppConfig) -> Vec<ConfigIssue> {
    let mut is = Issues::default();

    if cfg.version > CONFIG_VERSION {
        is.warn(
            "version",
            format!(
                "config schema version {} is newer than this build supports ({CONFIG_VERSION}); unknown settings are ignored",
                cfg.version
            ),
        );
    }

    // general
    is.non_empty("general.logLevel", &cfg.general.log_level);
    if is.non_empty("general.wslDistro", &cfg.general.wsl_distro)
        && cfg.general.wsl_distro.contains(['\\', '/', ' '])
    {
        is.error(
            "general.wslDistro",
            "distro name must not contain spaces or path separators",
        );
    }

    // vm
    let vm = &cfg.vm;
    if is.non_empty("vm.containerName", &vm.container_name)
        && !is_valid_container_name(&vm.container_name)
    {
        is.error(
            "vm.containerName",
            format!(
                "`{}` is not a valid Docker container name ([a-zA-Z0-9][a-zA-Z0-9_.-]*)",
                vm.container_name
            ),
        );
    }
    if is.non_empty("vm.image", &vm.image) && vm.image.chars().any(char::is_whitespace) {
        is.error("vm.image", "image reference must not contain whitespace");
    }
    if is.non_empty("vm.macosVersion", &vm.macos_version)
        && !KNOWN_MACOS_VERSIONS.contains(&vm.macos_version.to_ascii_lowercase().as_str())
    {
        is.warn(
            "vm.macosVersion",
            format!(
                "unknown macOS release `{}` (known: {})",
                vm.macos_version,
                KNOWN_MACOS_VERSIONS.join(", ")
            ),
        );
    }
    if is.range("vm.cpus", vm.cpus, VM_CPUS_RANGE) {
        if let Ok(host) = std::thread::available_parallelism() {
            let host = u32::try_from(host.get()).unwrap_or(u32::MAX);
            if vm.cpus > host {
                is.warn(
                    "vm.cpus",
                    format!("{} vCPUs requested but the host only has {host}", vm.cpus),
                );
            }
        }
    }
    if is.range("vm.ramGb", vm.ram_gb, VM_RAM_GB_RANGE) && vm.ram_gb < VM_RAM_GB_RECOMMENDED {
        is.warn(
            "vm.ramGb",
            format!(
                "{} GiB is below the recommended {VM_RAM_GB_RECOMMENDED} GiB for Xcode builds",
                vm.ram_gb
            ),
        );
    }
    if is.range("vm.diskGb", vm.disk_gb, VM_DISK_GB_RANGE) && vm.disk_gb < VM_DISK_GB_RECOMMENDED {
        is.warn(
            "vm.diskGb",
            format!(
                "{} GiB is below the recommended {VM_DISK_GB_RECOMMENDED} GiB for macOS + Xcode",
                vm.disk_gb
            ),
        );
    }
    is.non_empty("vm.sshHost", &vm.ssh_host);
    is.port("vm.sshPort", vm.ssh_port);
    if is.non_empty("vm.sshUser", &vm.ssh_user) && vm.ssh_user.contains(char::is_whitespace) {
        is.error("vm.sshUser", "user name must not contain whitespace");
    }
    is.unix_abs("vm.sharedGuestDir", &vm.shared_guest_dir);

    // build
    let b = &cfg.build;
    is.unix_abs("build.remoteWorkspace", &b.remote_workspace);
    if !EXPORT_METHODS.contains(&b.export_method.as_str()) {
        is.error(
            "build.exportMethod",
            format!(
                "`{}` is not one of: {}",
                b.export_method,
                EXPORT_METHODS.join(", ")
            ),
        );
    }
    is.opt_non_empty("build.scheme", b.scheme.as_deref());
    is.opt_non_empty("build.flutterFlavor", b.flutter_flavor.as_deref());

    // signing
    let s = &cfg.signing;
    if let Some(env) = &s.certificate_password_env {
        if !is_valid_env_var_name(env) {
            is.error(
                "signing.certificatePasswordEnv",
                "must be the NAME of an environment variable ([A-Za-z_][A-Za-z0-9_]*), never the password itself",
            );
        }
    }
    if let Some(team) = &s.team_id {
        if !is_valid_team_id(team) {
            is.error(
                "signing.teamId",
                format!("`{team}` is not a 10-character Apple team id"),
            );
        }
    }
    if let Some(bid) = &s.bundle_id_override {
        if !is_valid_bundle_id(bid) {
            is.error(
                "signing.bundleIdOverride",
                format!("`{bid}` is not a reverse-DNS bundle id"),
            );
        }
    }
    match s.mode {
        SigningMode::Zsign | SigningMode::AppleDeveloper => {
            if s.certificate_path.is_none() {
                is.warn(
                    "signing.certificatePath",
                    "a .p12 certificate is required for this signing mode",
                );
            }
            if s.provisioning_profile.is_none() {
                is.warn(
                    "signing.provisioningProfile",
                    "a .mobileprovision profile is required for this signing mode",
                );
            }
            if s.mode == SigningMode::AppleDeveloper && s.team_id.is_none() {
                is.warn("signing.teamId", "Apple Developer signing needs a team id");
            }
        }
        SigningMode::Sideloader | SigningMode::None => {}
    }

    // usb
    let u = &cfg.usb;
    is.range("usb.pollIntervalMs", u.poll_interval_ms, USB_POLL_MS_RANGE);
    if !(u.apple_vendor_id.len() == 4 && u.apple_vendor_id.chars().all(|c| c.is_ascii_hexdigit())) {
        is.error(
            "usb.appleVendorId",
            format!("`{}` must be 4 hex digits (e.g. 05ac)", u.apple_vendor_id),
        );
    }

    // telemetry
    let t = &cfg.telemetry;
    is.opt_non_empty("telemetry.processFilter", t.process_filter.as_deref());
    if !t.default_threshold_db.is_finite() || !(-200.0..=0.0).contains(&t.default_threshold_db) {
        is.error(
            "telemetry.defaultThresholdDb",
            format!(
                "{} dBFS is out of range (allowed -200..=0)",
                t.default_threshold_db
            ),
        );
    }
    is.range(
        "telemetry.maxBufferedEntries",
        t.max_buffered_entries,
        TELEMETRY_BUFFER_RANGE,
    );

    // mirror
    let m = &cfg.mirror;
    let wda_port = check_http_url(&mut is, "mirror.wdaUrl", &m.wda_url);
    is.port("mirror.videoPort", m.video_port);
    is.range("mirror.targetFps", m.target_fps, MIRROR_FPS_RANGE);
    if m.video_port != 0 {
        if m.video_port == vm.ssh_port {
            is.error(
                "mirror.videoPort",
                format!("port {} is already used by vm.sshPort", m.video_port),
            );
        }
        if wda_port == Some(m.video_port)
            && !matches!(
                m.backend,
                VideoBackend::WdaScreenshot | VideoBackend::UsbScreenshot
            )
        {
            is.error(
                "mirror.videoPort",
                format!("port {} is already used by mirror.wdaUrl", m.video_port),
            );
        }
    }

    // updates
    let u = &cfg.updates;
    is.range(
        "updates.checkIntervalHours",
        u.check_interval_hours,
        UPDATE_INTERVAL_HOURS_RANGE,
    );
    if !is_valid_github_repo(&u.repository) {
        is.error(
            "updates.repository",
            format!("`{}` must look like `owner/name`", u.repository),
        );
    }
    check_http_url(&mut is, "updates.apiBaseUrl", &u.api_base_url);

    is.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert!(is_valid_container_name("winios-macos"));
        assert!(!is_valid_container_name("-x"));
        assert!(!is_valid_container_name("a b"));
        assert!(is_valid_env_var_name("WINIOS_P12_PASSWORD"));
        assert!(!is_valid_env_var_name("1ABC"));
        assert!(!is_valid_env_var_name("hunter 2"));
        assert!(is_valid_bundle_id("com.example.app-1"));
        assert!(!is_valid_bundle_id("com"));
        assert!(!is_valid_bundle_id("com..x"));
        assert!(is_valid_team_id("ABCDE12345"));
        assert!(is_valid_github_repo("winios-studio/winios-studio"));
        assert!(!is_valid_github_repo("winios-studio"));
        assert!(!is_valid_github_repo("a/b/c"));
        assert!(!is_valid_github_repo("a b/c"));
        assert!(!is_valid_team_id("abcde12345"));
    }

    #[test]
    fn issue_display() {
        assert_eq!(
            ConfigIssue::error("vm.cpus", "bad").to_string(),
            "error: vm.cpus: bad"
        );
    }
}
