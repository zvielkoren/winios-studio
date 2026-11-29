//! Stable check ids and **pure** parsers for the output of every tool the doctor
//! probes. Nothing in this module spawns processes or touches the filesystem, so
//! every function is unit tested against realistic fixtures.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Stable machine ids of every doctor check (also used as `DoctorCheck::id`).
pub mod ids {
    /// Windows build number (`cmd /c ver`).
    pub const WINDOWS_VERSION: &str = "windows-version";
    /// CPU virtualization (VT-x / AMD-V) or a running hypervisor.
    pub const VIRTUALIZATION: &str = "virtualization";
    /// `VirtualMachinePlatform` + `Microsoft-Windows-Subsystem-Linux` optional features.
    pub const WINDOWS_FEATURES: &str = "windows-features";
    /// WSL2 default version and at least one WSL2 distro.
    pub const WSL2: &str = "wsl2";
    /// `/dev/kvm` inside the WSL2 distro (nested virtualization).
    pub const WSL_KVM: &str = "wsl-kvm";
    /// Docker CLI + reachable daemon.
    pub const DOCKER: &str = "docker";
    /// usbipd-win ≥ 4.0.
    pub const USBIPD: &str = "usbipd";
    /// libimobiledevice Win32 tools.
    pub const LIBIMOBILEDEVICE: &str = "libimobiledevice";
    /// zsign (local re-signing).
    pub const ZSIGN: &str = "zsign";
    /// winget (needed for auto-install).
    pub const WINGET: &str = "winget";

    /// `cloudflared` (SSH to a remote Mac through a Cloudflare Tunnel). Only run
    /// when enabled with [`crate::Doctor::with_cloudflare_tunnel`], after [`ALL`].
    pub const CLOUDFLARED: &str = "cloudflared";

    /// Every check id in the order [`crate::Doctor::run_all`] reports them.
    pub const ALL: [&str; 10] = [
        WINDOWS_VERSION,
        VIRTUALIZATION,
        WINDOWS_FEATURES,
        WSL2,
        WSL_KVM,
        DOCKER,
        USBIPD,
        LIBIMOBILEDEVICE,
        ZSIGN,
        WINGET,
    ];
}

/// Minimum supported Windows build (Windows 10 21H2).
pub const MIN_WINDOWS_BUILD: u32 = 19044;
/// First Windows 11 build; anything below is reported as a warning.
pub const WINDOWS_11_BUILD: u32 = 22000;
/// Minimum usbipd-win version (4.x changed the CLI to `bind`/`attach --wsl`).
pub const MIN_USBIPD_VERSION: ToolVersion = ToolVersion::new(4, 0, 0);

/// The libimobiledevice tools the doctor requires.
pub const LIBIMOBILEDEVICE_TOOLS: [&str; 4] = [
    "idevice_id",
    "ideviceinfo",
    "ideviceinstaller",
    "idevicesyslog",
];

// ---------------------------------------------------------------------------
// Generic version parsing
// ---------------------------------------------------------------------------

/// A `major.minor.patch` version extracted from free-form tool output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ToolVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl ToolVersion {
    /// Construct a version.
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }
}

impl fmt::Display for ToolVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Find the first run of dot-separated numbers with at least `min_parts` parts,
/// e.g. `"usbipd-win 4.3.0+44.Branch"` → `[4, 3, 0]`, `"v1.9.25200"` → `[1, 9, 25200]`.
pub fn find_dotted_numbers(text: &str, min_parts: usize) -> Option<Vec<u32>> {
    let mut run = String::new();
    let mut candidates = Vec::new();
    for c in text.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_digit() || c == '.' {
            run.push(c);
        } else if !run.is_empty() {
            candidates.push(std::mem::take(&mut run));
        }
    }
    candidates.into_iter().find_map(|cand| {
        let parts: Vec<u32> = cand
            .split('.')
            .filter(|p| !p.is_empty())
            .map(str::parse::<u32>)
            .collect::<Result<_, _>>()
            .ok()?;
        (parts.len() >= min_parts.max(1)).then_some(parts)
    })
}

/// Parse the first `X.Y[.Z]` version in `text` (missing patch = 0).
pub fn parse_tool_version(text: &str) -> Option<ToolVersion> {
    let parts = find_dotted_numbers(text, 2)?;
    Some(ToolVersion::new(
        parts[0],
        parts[1],
        parts.get(2).copied().unwrap_or(0),
    ))
}

/// First non-empty trimmed line of `text`.
pub fn first_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
}

// ---------------------------------------------------------------------------
// windows-version
// ---------------------------------------------------------------------------

/// Windows version from `cmd /c ver`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowsVersion {
    pub major: u32,
    pub minor: u32,
    pub build: u32,
    pub revision: Option<u32>,
}

impl WindowsVersion {
    /// `true` for Windows 11 (build ≥ 22000).
    pub fn is_windows_11(&self) -> bool {
        self.build >= WINDOWS_11_BUILD
    }
}

impl fmt::Display for WindowsVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.build)?;
        if let Some(r) = self.revision {
            write!(f, ".{r}")?;
        }
        Ok(())
    }
}

/// Parse `Microsoft Windows [Version 10.0.22631.4460]` (any locale).
pub fn parse_windows_version(output: &str) -> Option<WindowsVersion> {
    let parts = find_dotted_numbers(output, 3)?;
    Some(WindowsVersion {
        major: parts[0],
        minor: parts[1],
        build: parts[2],
        revision: parts.get(3).copied(),
    })
}

// ---------------------------------------------------------------------------
// virtualization
// ---------------------------------------------------------------------------

/// Virtualization capability as reported by CIM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VirtualizationInfo {
    /// `Win32_Processor.VirtualizationFirmwareEnabled` (any socket).
    pub firmware_enabled: Option<bool>,
    /// `Win32_ComputerSystem.HypervisorPresent`.
    pub hypervisor_present: Option<bool>,
}

impl VirtualizationInfo {
    /// Hardware virtualization is usable (firmware switch on, or Hyper-V already
    /// running — in which case the firmware flag reads `False`).
    pub fn is_available(&self) -> bool {
        self.firmware_enabled == Some(true) || self.hypervisor_present == Some(true)
    }
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// Parse the virtualization probe output. Accepts both the `Key=True` form used by
/// [`crate::Doctor`] and the bare `True`/`False` lines of the plain CIM query
/// (one line per processor socket, then the hypervisor flag).
pub fn parse_virtualization(output: &str) -> VirtualizationInfo {
    let mut info = VirtualizationInfo::default();
    let mut bare = Vec::new();
    for line in output.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some((key, value)) = line.split_once('=') {
            let v = parse_bool(value);
            match key.trim().to_ascii_lowercase().as_str() {
                "virtualizationfirmwareenabled" => info.firmware_enabled = v,
                "hypervisorpresent" => info.hypervisor_present = v,
                _ => {}
            }
        } else if let Some(b) = parse_bool(line) {
            bare.push(b);
        }
    }
    if info.firmware_enabled.is_none() && info.hypervisor_present.is_none() && bare.len() >= 2 {
        let (hv, cpus) = bare
            .split_last()
            .map_or((None, &[][..]), |(h, c)| (Some(*h), c));
        info.hypervisor_present = hv;
        info.firmware_enabled = Some(cpus.iter().any(|b| *b));
    }
    info
}

// ---------------------------------------------------------------------------
// windows-features
// ---------------------------------------------------------------------------

/// Windows optional features required by WSL2.
pub const REQUIRED_FEATURES: [&str; 2] = [
    "VirtualMachinePlatform",
    "Microsoft-Windows-Subsystem-Linux",
];

/// State of one Windows optional feature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "detail", rename_all = "camelCase")]
pub enum FeatureState {
    Enabled,
    /// Enabled but a reboot is pending.
    EnablePending,
    Disabled,
    /// The query needs an elevated shell.
    RequiresElevation,
    /// The query failed for another reason.
    Error(String),
}

/// Parse lines of the form `FeatureName=Enabled` / `FeatureName=ERROR:<message>`.
pub fn parse_windows_features(output: &str) -> Vec<(String, FeatureState)> {
    output
        .lines()
        .map(str::trim)
        .filter_map(|line| line.split_once('='))
        .map(|(name, value)| {
            let value = value.trim();
            let state = if let Some(err) = value.strip_prefix("ERROR:") {
                if is_elevation_error(err) {
                    FeatureState::RequiresElevation
                } else {
                    FeatureState::Error(err.trim().to_string())
                }
            } else {
                match value.to_ascii_lowercase().as_str() {
                    "enabled" => FeatureState::Enabled,
                    "enablepending" => FeatureState::EnablePending,
                    "disabled" | "disablepending" | "disabledwithpayloadremoved" => {
                        FeatureState::Disabled
                    }
                    other => FeatureState::Error(format!("unknown state `{other}`")),
                }
            };
            (name.trim().to_string(), state)
        })
        .collect()
}

/// Heuristic: does this error text mean "run me elevated"?
pub fn is_elevation_error(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    t.contains("elevation")
        || t.contains("administrator")
        || t.contains("access is denied")
        || t.contains("0x800702e4")
        || t.contains("0x80070005")
}

// ---------------------------------------------------------------------------
// wsl2
// ---------------------------------------------------------------------------

/// Decode `wsl.exe` output that was read as lossy UTF-8 while actually being
/// UTF-16LE: strips the interleaved NULs, BOMs, replacement chars and `\r`.
pub fn decode_wsl_output(raw: &str) -> String {
    raw.chars()
        .filter(|c| !matches!(c, '\0' | '\u{FEFF}' | '\u{FFFD}' | '\r'))
        .collect()
}

/// Decode raw `wsl.exe` bytes, detecting UTF-16LE (BOM or NUL-interleaved ASCII)
/// and falling back to UTF-8.
pub fn decode_wsl_bytes(bytes: &[u8]) -> String {
    let looks_utf16 = bytes.starts_with(&[0xFF, 0xFE])
        || (bytes.len() >= 2 && bytes.iter().skip(1).step_by(2).take(16).all(|b| *b == 0));
    if looks_utf16 {
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        decode_wsl_output(&String::from_utf16_lossy(&units))
    } else {
        decode_wsl_output(&String::from_utf8_lossy(bytes))
    }
}

/// Parsed `wsl --status`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WslStatus {
    pub default_distribution: Option<String>,
    pub default_version: Option<u8>,
}

/// Parse `wsl --status` (English labels; other locales yield `None` fields).
pub fn parse_wsl_status(output: &str) -> WslStatus {
    let text = decode_wsl_output(output);
    let mut status = WslStatus::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        if key == "default distribution" && !value.is_empty() {
            status.default_distribution = Some(value.to_string());
        } else if key == "default version" {
            status.default_version = value.parse().ok();
        }
    }
    status
}

/// One row of `wsl -l -v`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WslDistro {
    pub name: String,
    pub state: String,
    pub version: u8,
    pub is_default: bool,
}

impl WslDistro {
    /// Distros managed by Docker Desktop (not suitable as the user's Linux side).
    pub fn is_docker_internal(&self) -> bool {
        self.name.to_ascii_lowercase().starts_with("docker-desktop")
    }
}

/// Parse `wsl -l -v` (UTF-16 or UTF-8). The header row and any non-table lines
/// are skipped because their last column is not a version number.
pub fn parse_wsl_list(output: &str) -> Vec<WslDistro> {
    decode_wsl_output(output)
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            let (is_default, rest) = match trimmed.strip_prefix('*') {
                Some(r) => (true, r.trim_start()),
                None => (false, trimmed),
            };
            let tokens: Vec<&str> = rest.split_whitespace().collect();
            if tokens.len() < 3 {
                return None;
            }
            let version: u8 = tokens[tokens.len() - 1].parse().ok()?;
            if !(1..=2).contains(&version) {
                return None;
            }
            Some(WslDistro {
                name: tokens[..tokens.len() - 2].join(" "),
                state: tokens[tokens.len() - 2].to_string(),
                version,
                is_default,
            })
        })
        .collect()
}

/// Pick the distro used for Linux-side checks: an explicit preference if it is a
/// WSL2 distro, else the default WSL2 distro, else the first non-Docker WSL2
/// distro, else any WSL2 distro.
pub fn select_wsl_distro<'a>(
    distros: &'a [WslDistro],
    preferred: Option<&str>,
) -> Option<&'a WslDistro> {
    let v2 = || distros.iter().filter(|d| d.version == 2);
    if let Some(p) = preferred {
        if let Some(d) = v2().find(|d| d.name.eq_ignore_ascii_case(p)) {
            return Some(d);
        }
    }
    v2().find(|d| d.is_default && !d.is_docker_internal())
        .or_else(|| v2().find(|d| !d.is_docker_internal()))
        .or_else(|| v2().next())
}

/// Heuristic: output of `wsl.exe` saying WSL itself is not installed.
pub fn wsl_not_installed(output: &str) -> bool {
    let t = decode_wsl_output(output).to_ascii_lowercase();
    t.contains("is not installed")
        || t.contains("wsl --install")
        || t.contains("optional component is not enabled")
        || t.contains("0x8007019e")
}

// ---------------------------------------------------------------------------
// docker
// ---------------------------------------------------------------------------

/// Parsed `docker version --format "{{json .}}"`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerVersionInfo {
    pub client_version: Option<String>,
    /// `None` when the daemon is unreachable (`"Server": null`).
    pub server_version: Option<String>,
    /// Server `Os` (e.g. `linux`).
    pub server_os: Option<String>,
}

/// Parse the JSON document printed by `docker version --format "{{json .}}"`.
/// Leading/trailing noise is tolerated; returns `None` if no JSON object is found.
pub fn parse_docker_version(output: &str) -> Option<DockerVersionInfo> {
    let start = output.find('{')?;
    let end = output.rfind('}')?;
    if end < start {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(&output[start..=end]).ok()?;
    let str_at = |v: &serde_json::Value, key: &str| {
        v.get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    };
    let client = value.get("Client").filter(|v| v.is_object());
    let server = value.get("Server").filter(|v| v.is_object());
    Some(DockerVersionInfo {
        client_version: client.and_then(|c| str_at(c, "Version")),
        server_version: server.and_then(|s| str_at(s, "Version")),
        server_os: server.and_then(|s| str_at(s, "Os")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16le(s: &str, bom: bool) -> Vec<u8> {
        let mut out = if bom { vec![0xFF, 0xFE] } else { Vec::new() };
        for u in s.encode_utf16() {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out
    }

    const WSL_LIST: &str = "  NAME                   STATE           VERSION\r\n\
* Ubuntu-22.04           Running         2\r\n  \
docker-desktop         Stopped         2\r\n  \
Legacy                 Stopped         1\r\n";

    #[test]
    fn versions() {
        assert_eq!(
            parse_tool_version("4.3.0+44.Branch.master.Sha.abc"),
            Some(ToolVersion::new(4, 3, 0))
        );
        assert_eq!(
            parse_tool_version("usbipd-win 2.4.1"),
            Some(ToolVersion::new(2, 4, 1))
        );
        assert_eq!(
            parse_tool_version("v1.9.25200"),
            Some(ToolVersion::new(1, 9, 25200))
        );
        assert_eq!(
            parse_tool_version("zsign version: 1.1"),
            Some(ToolVersion::new(1, 1, 0))
        );
        assert_eq!(parse_tool_version("no version"), None);
        assert!(ToolVersion::new(4, 0, 0) > ToolVersion::new(3, 99, 9));
    }

    #[test]
    fn windows_version() {
        let v =
            parse_windows_version("\r\nMicrosoft Windows [Version 10.0.22631.4460]\r\n").unwrap();
        assert_eq!(v.build, 22631);
        assert_eq!(v.revision, Some(4460));
        assert!(v.is_windows_11());
        assert_eq!(v.to_string(), "10.0.22631.4460");
        let v = parse_windows_version("Microsoft Windows [Versión 10.0.19045.3803]").unwrap();
        assert_eq!(v.build, 19045);
        assert!(!v.is_windows_11());
        assert!(parse_windows_version("garbage").is_none());
    }

    #[test]
    fn virtualization() {
        let i = parse_virtualization(
            "VirtualizationFirmwareEnabled=True\r\nHypervisorPresent=False\r\n",
        );
        assert_eq!(i.firmware_enabled, Some(true));
        assert!(i.is_available());
        let i = parse_virtualization("VirtualizationFirmwareEnabled=False\nHypervisorPresent=True");
        assert!(i.is_available());
        let i =
            parse_virtualization("VirtualizationFirmwareEnabled=False\nHypervisorPresent=False");
        assert!(!i.is_available());
        // Bare CIM output: two sockets then hypervisor flag.
        let i = parse_virtualization("False\r\nTrue\r\nFalse\r\n");
        assert_eq!(i.firmware_enabled, Some(true));
        assert_eq!(i.hypervisor_present, Some(false));
        assert!(!parse_virtualization("").is_available());
    }

    #[test]
    fn features() {
        let f = parse_windows_features(
            "VirtualMachinePlatform=Enabled\r\nMicrosoft-Windows-Subsystem-Linux=Disabled\r\n",
        );
        assert_eq!(
            f[0],
            ("VirtualMachinePlatform".into(), FeatureState::Enabled)
        );
        assert_eq!(f[1].1, FeatureState::Disabled);
        let f = parse_windows_features(
            "VirtualMachinePlatform=ERROR:The requested operation requires elevation.\nMicrosoft-Windows-Subsystem-Linux=EnablePending",
        );
        assert_eq!(f[0].1, FeatureState::RequiresElevation);
        assert_eq!(f[1].1, FeatureState::EnablePending);
    }

    #[test]
    fn wsl_utf16_list_decodes_and_parses() {
        // Simulate what a lossy UTF-8 read of UTF-16LE output looks like.
        let bytes = utf16le(WSL_LIST, true);
        let lossy = String::from_utf8_lossy(&bytes).into_owned();
        assert!(lossy.contains('\0'));
        let distros = parse_wsl_list(&lossy);
        assert_eq!(distros.len(), 3);
        assert_eq!(distros[0].name, "Ubuntu-22.04");
        assert!(distros[0].is_default);
        assert_eq!(distros[0].state, "Running");
        assert_eq!(distros[2].version, 1);
        assert!(distros[1].is_docker_internal());
        // Proper byte-level decode gives the same table.
        assert_eq!(parse_wsl_list(&decode_wsl_bytes(&bytes)), distros);
        assert_eq!(decode_wsl_bytes(b"plain utf8"), "plain utf8");
    }

    #[test]
    fn wsl_distro_selection() {
        let distros = parse_wsl_list(WSL_LIST);
        assert_eq!(
            select_wsl_distro(&distros, None).unwrap().name,
            "Ubuntu-22.04"
        );
        assert_eq!(
            select_wsl_distro(&distros, Some("docker-desktop"))
                .unwrap()
                .name,
            "docker-desktop"
        );
        // A v1 preference is ignored.
        assert_eq!(
            select_wsl_distro(&distros, Some("Legacy")).unwrap().name,
            "Ubuntu-22.04"
        );
        let only_docker = parse_wsl_list("* docker-desktop Running 2");
        assert_eq!(
            select_wsl_distro(&only_docker, None).unwrap().name,
            "docker-desktop"
        );
        assert!(select_wsl_distro(&[], None).is_none());
    }

    #[test]
    fn wsl_status() {
        let bytes = utf16le(
            "Default Distribution: Ubuntu\r\nDefault Version: 2\r\n",
            false,
        );
        let s = parse_wsl_status(&String::from_utf8_lossy(&bytes));
        assert_eq!(s.default_distribution.as_deref(), Some("Ubuntu"));
        assert_eq!(s.default_version, Some(2));
        assert!(wsl_not_installed(
            "The Windows Subsystem for Linux is not installed. You can install by running 'wsl.exe --install'."
        ));
        assert!(!wsl_not_installed("Default Version: 2"));
    }

    #[test]
    fn docker_running_and_down() {
        let up = r#"{"Client":{"Version":"27.3.1","Os":"windows"},"Server":{"Version":"27.3.1","Os":"linux","Components":[]}}"#;
        let i = parse_docker_version(up).unwrap();
        assert_eq!(i.client_version.as_deref(), Some("27.3.1"));
        assert_eq!(i.server_version.as_deref(), Some("27.3.1"));
        assert_eq!(i.server_os.as_deref(), Some("linux"));
        let down = "{\"Client\":{\"Version\":\"27.3.1\"},\"Server\":null}\n";
        let i = parse_docker_version(down).unwrap();
        assert_eq!(i.server_version, None);
        assert!(parse_docker_version("error during connect").is_none());
    }
}
