//! `winios doctor` — runs every environment check through the shared
//! [`winios_core::CommandRunner`] and turns parsed tool output into
//! [`DoctorCheck`] results.

use std::path::PathBuf;
use std::time::Duration;

use winios_core::{AppEvent, CheckStatus, CommandOutput, CommandSpec, CoreError, DoctorCheck};

use crate::checks::{self, ids, FeatureState, WslDistro};
use crate::Doctor;

/// Default timeout for quick version probes.
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
/// CIM / DISM queries can be slow on a cold PowerShell.
const POWERSHELL_TIMEOUT: Duration = Duration::from_secs(60);
/// `wsl -d <distro>` may have to boot the distro first.
const WSL_EXEC_TIMEOUT: Duration = Duration::from_secs(90);

/// PowerShell script for the `virtualization` check (key=value output, any socket).
pub const VIRTUALIZATION_SCRIPT: &str = "$p = @(Get-CimInstance Win32_Processor); \
$c = Get-CimInstance Win32_ComputerSystem; \
'VirtualizationFirmwareEnabled=' + [bool](@($p | Where-Object { $_.VirtualizationFirmwareEnabled }).Count); \
'HypervisorPresent=' + [bool]$c.HypervisorPresent";

/// PowerShell script for the `windows-features` check (`Name=State` or `Name=ERROR:msg`).
pub const FEATURES_SCRIPT: &str = "foreach ($f in @('VirtualMachinePlatform','Microsoft-Windows-Subsystem-Linux')) { \
try { $s = (Get-WindowsOptionalFeature -Online -FeatureName $f -ErrorAction Stop).State; $f + '=' + $s } \
catch { $f + '=ERROR:' + $_.Exception.Message } }";

/// Outcome of spawning one probe command.
#[derive(Debug)]
enum Probe {
    /// The binary does not exist.
    Missing,
    /// The process ran (any exit code).
    Ran(CommandOutput),
    /// Spawn / timeout / IO failure.
    Failed(String),
}

impl Probe {
    /// stdout + stderr of a finished process (empty otherwise).
    fn text(&self) -> String {
        match self {
            Probe::Ran(o) => format!("{}\n{}", o.stdout, o.stderr),
            _ => String::new(),
        }
    }
}

/// Human readable title for a check id.
pub fn check_name(id: &str) -> &'static str {
    match id {
        ids::WINDOWS_VERSION => "Windows version",
        ids::VIRTUALIZATION => "Hardware virtualization",
        ids::WINDOWS_FEATURES => "Windows optional features",
        ids::WSL2 => "WSL2",
        ids::WSL_KVM => "KVM in WSL2 (nested virtualization)",
        ids::DOCKER => "Docker engine",
        ids::USBIPD => "usbipd-win",
        ids::LIBIMOBILEDEVICE => "libimobiledevice",
        ids::ZSIGN => "zsign",
        ids::WINGET => "winget",
        _ => "Unknown check",
    }
}

fn check(
    id: &str,
    status: CheckStatus,
    detail: impl Into<String>,
    fix_hint: Option<String>,
    auto_fixable: bool,
) -> DoctorCheck {
    DoctorCheck {
        id: id.to_string(),
        name: check_name(id).to_string(),
        status,
        detail: detail.into(),
        fix_hint,
        auto_fixable,
    }
}

fn pass(id: &str, detail: impl Into<String>) -> DoctorCheck {
    check(id, CheckStatus::Pass, detail, None, false)
}

/// Checks that only matter for the local Docker-OSX VM.
fn local_vm_only(id: &str) -> bool {
    id == ids::DOCKER || id == ids::WSL_KVM
}

fn not_needed_for_remote_mac(id: &str) -> DoctorCheck {
    check(
        id,
        CheckStatus::Skipped,
        "not needed: macOS runs on a remote Mac",
        None,
        false,
    )
}

fn wsl_spec() -> CommandSpec {
    // WSL_UTF8=1 makes modern wsl.exe print UTF-8; older builds still emit UTF-16LE,
    // which the parsers strip.
    CommandSpec::new("wsl").env("WSL_UTF8", "1")
}

fn powershell(script: &str) -> CommandSpec {
    CommandSpec::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .timeout(POWERSHELL_TIMEOUT)
}

impl Doctor {
    /// Prefer this WSL distro (e.g. `AppConfig::general.wsl_distro`) for the
    /// `wsl-kvm` check when it exists as a WSL2 distro.
    pub fn with_wsl_distro(mut self, distro: impl Into<String>) -> Self {
        let d = distro.into();
        self.wsl_distro = (!d.trim().is_empty()).then_some(d);
        self
    }

    /// Whether macOS runs in the local Docker-OSX VM (default). With `false`
    /// (a remote Mac), the Docker and KVM checks are reported as skipped, so the
    /// installer never tries to install Docker Desktop.
    pub fn with_local_vm(mut self, local_vm: bool) -> Self {
        self.local_vm = local_vm;
        self
    }

    /// Also check for `cloudflared` (appended after [`checks::ids::ALL`]), needed
    /// when the remote Mac is reached through a Cloudflare Tunnel.
    pub fn with_cloudflare_tunnel(mut self, enabled: bool) -> Self {
        self.cloudflare_tunnel = enabled;
        self
    }

    /// Directory searched for downloaded tool binaries.
    pub fn bin_dir(&self) -> &std::path::Path {
        &self.bin_dir
    }

    pub(crate) async fn run_all_impl(&self) -> Vec<DoctorCheck> {
        let wsl_and_features = async {
            let ((wsl, distro), features) = tokio::join!(self.check_wsl2(), self.check_features());
            let features = refine_features(features, &wsl);
            self.emit(&wsl);
            self.emit(&features);
            let kvm = if self.local_vm {
                self.check_wsl_kvm(distro.as_deref()).await
            } else {
                not_needed_for_remote_mac(ids::WSL_KVM)
            };
            let kvm = self.emit_owned(kvm);
            (features, wsl, kvm)
        };
        let (win, virt, (features, wsl, kvm), docker, usbipd, imd, zsign, winget) = tokio::join!(
            async { self.emit_owned(self.check_windows_version().await) },
            async { self.emit_owned(self.check_virtualization().await) },
            wsl_and_features,
            async {
                self.emit_owned(if self.local_vm {
                    self.check_docker().await
                } else {
                    not_needed_for_remote_mac(ids::DOCKER)
                })
            },
            async { self.emit_owned(self.check_usbipd().await) },
            async { self.emit_owned(self.check_libimobiledevice().await) },
            async { self.emit_owned(self.check_zsign().await) },
            async { self.emit_owned(self.check_winget().await) },
        );
        let mut all = vec![
            win, virt, features, wsl, kvm, docker, usbipd, imd, zsign, winget,
        ];
        if self.cloudflare_tunnel {
            all.push(self.emit_owned(self.check_cloudflared().await));
        }
        all
    }

    /// Run a single check by its stable id (see [`checks::ids`]). Returns `None`
    /// for unknown ids. The result is published on the bus like in
    /// [`Doctor::run_all`].
    #[tracing::instrument(skip(self))]
    pub async fn run_check(&self, id: &str) -> Option<DoctorCheck> {
        if !self.local_vm && local_vm_only(id) {
            return Some(self.emit_owned(not_needed_for_remote_mac(id)));
        }
        let result = match id {
            ids::WINDOWS_VERSION => self.check_windows_version().await,
            ids::VIRTUALIZATION => self.check_virtualization().await,
            ids::WINDOWS_FEATURES => {
                let ((wsl, _), features) = tokio::join!(self.check_wsl2(), self.check_features());
                refine_features(features, &wsl)
            }
            ids::WSL2 => self.check_wsl2().await.0,
            ids::WSL_KVM => {
                let (_, distro) = self.check_wsl2().await;
                self.check_wsl_kvm(distro.as_deref()).await
            }
            ids::DOCKER => self.check_docker().await,
            ids::USBIPD => self.check_usbipd().await,
            ids::LIBIMOBILEDEVICE => self.check_libimobiledevice().await,
            ids::ZSIGN => self.check_zsign().await,
            ids::WINGET => self.check_winget().await,
            ids::CLOUDFLARED => self.check_cloudflared().await,
            _ => return None,
        };
        Some(self.emit_owned(result))
    }

    fn emit(&self, c: &DoctorCheck) {
        tracing::info!(id = %c.id, status = ?c.status, detail = %c.detail, "doctor check");
        if let Some(bus) = &self.bus {
            bus.publish(AppEvent::DoctorCheck(c.clone()));
        }
    }

    fn emit_owned(&self, c: DoctorCheck) -> DoctorCheck {
        self.emit(&c);
        c
    }

    async fn probe(&self, spec: CommandSpec) -> Probe {
        let spec = if spec.timeout.is_none() {
            spec.timeout(PROBE_TIMEOUT)
        } else {
            spec
        };
        match self.runner.run(&spec).await {
            Ok(o) => Probe::Ran(o),
            Err(CoreError::BinaryNotFound(_)) => Probe::Missing,
            Err(e) => {
                tracing::debug!(cmd = %spec, error = %e, "probe failed");
                Probe::Failed(e.to_string())
            }
        }
    }

    /// Prefer a copy of `program` in `bin_dir` (downloaded by the installer).
    async fn resolve(&self, program: &str) -> String {
        let candidates: [PathBuf; 2] = [
            self.bin_dir.join(format!("{program}.exe")),
            self.bin_dir.join(program),
        ];
        for c in candidates {
            if matches!(tokio::fs::metadata(&c).await, Ok(m) if m.is_file()) {
                return c.to_string_lossy().into_owned();
            }
        }
        program.to_string()
    }

    async fn check_windows_version(&self) -> DoctorCheck {
        let id = ids::WINDOWS_VERSION;
        let probe = self
            .probe(CommandSpec::new("cmd").args(["/c", "ver"]))
            .await;
        let Probe::Ran(out) = probe else {
            return check(
                id,
                CheckStatus::Fail,
                "could not run `cmd /c ver` (not running on Windows?)",
                Some("WinIOS Studio requires Windows 10 21H2 (build 19044) or Windows 11".into()),
                false,
            );
        };
        let Some(v) = checks::parse_windows_version(&out.stdout) else {
            return check(
                id,
                CheckStatus::Warn,
                format!(
                    "unrecognized `ver` output: {}",
                    checks::first_line(&out.stdout)
                ),
                None,
                false,
            );
        };
        if v.build < checks::MIN_WINDOWS_BUILD {
            check(
                id,
                CheckStatus::Fail,
                format!("Windows build {v} is too old"),
                Some(format!(
                    "Update to Windows 10 21H2 (build {}) or later; Windows 11 is recommended",
                    checks::MIN_WINDOWS_BUILD
                )),
                false,
            )
        } else if !v.is_windows_11() {
            check(
                id,
                CheckStatus::Warn,
                format!("Windows 10 (build {v}); nested virtualization in WSL2 needs Windows 11"),
                Some("Upgrade to Windows 11 for KVM support inside WSL2".into()),
                false,
            )
        } else {
            pass(id, format!("Windows 11 (build {v})"))
        }
    }

    async fn check_virtualization(&self) -> DoctorCheck {
        let id = ids::VIRTUALIZATION;
        let hint =
            Some("Enable Intel VT-x / AMD-V (SVM) in your BIOS/UEFI firmware settings".to_string());
        match self.probe(powershell(VIRTUALIZATION_SCRIPT)).await {
            Probe::Ran(out) => {
                let info = checks::parse_virtualization(&out.stdout);
                if info.firmware_enabled.is_none() && info.hypervisor_present.is_none() {
                    return check(
                        id,
                        CheckStatus::Warn,
                        format!(
                            "could not query virtualization state: {}",
                            checks::first_line(&format!("{}\n{}", out.stderr, out.stdout))
                        ),
                        hint,
                        false,
                    );
                }
                if info.is_available() {
                    let mut parts = Vec::new();
                    if info.firmware_enabled == Some(true) {
                        parts.push("firmware virtualization enabled");
                    }
                    if info.hypervisor_present == Some(true) {
                        parts.push("hypervisor present");
                    }
                    pass(id, parts.join(", "))
                } else {
                    check(
                        id,
                        CheckStatus::Fail,
                        "virtualization is disabled in firmware and no hypervisor is running",
                        hint,
                        false,
                    )
                }
            }
            Probe::Missing => check(id, CheckStatus::Warn, "powershell not found", hint, false),
            Probe::Failed(e) => check(id, CheckStatus::Warn, e, hint, false),
        }
    }

    async fn check_features(&self) -> DoctorCheck {
        let id = ids::WINDOWS_FEATURES;
        let out = match self.probe(powershell(FEATURES_SCRIPT)).await {
            Probe::Ran(out) => out,
            Probe::Missing => {
                return check(id, CheckStatus::Warn, "powershell not found", None, false)
            }
            Probe::Failed(e) => return check(id, CheckStatus::Warn, e, None, false),
        };
        evaluate_features(&checks::parse_windows_features(&out.stdout))
    }

    /// Returns the check plus the WSL2 distro selected for Linux-side checks.
    async fn check_wsl2(&self) -> (DoctorCheck, Option<String>) {
        let id = ids::WSL2;
        let install_hint =
            Some("run as administrator: wsl --install --no-distribution".to_string());
        let (status, list) = tokio::join!(
            self.probe(wsl_spec().arg("--status")),
            self.probe(wsl_spec().args(["-l", "-v"])),
        );
        if matches!(list, Probe::Missing) {
            return (
                check(
                    id,
                    CheckStatus::Fail,
                    "wsl.exe not found",
                    install_hint,
                    true,
                ),
                None,
            );
        }
        let status_info = match &status {
            Probe::Ran(o) if o.success() => checks::parse_wsl_status(&o.stdout),
            _ => checks::WslStatus::default(),
        };
        let distros: Vec<WslDistro> = match &list {
            Probe::Ran(o) if o.success() => checks::parse_wsl_list(&o.stdout),
            Probe::Ran(_) => {
                let text = format!("{}\n{}", list.text(), status.text());
                if checks::wsl_not_installed(&text) {
                    return (
                        check(
                            id,
                            CheckStatus::Fail,
                            "the Windows Subsystem for Linux is not installed",
                            install_hint,
                            true,
                        ),
                        None,
                    );
                }
                // Typically "has no installed distributions".
                Vec::new()
            }
            Probe::Failed(e) => {
                return (check(id, CheckStatus::Fail, e.clone(), None, false), None);
            }
            Probe::Missing => Vec::new(),
        };

        let v2: Vec<&WslDistro> = distros.iter().filter(|d| d.version == 2).collect();
        if v2.is_empty() {
            let (detail, hint) = if distros.is_empty() {
                (
                    "WSL is installed but has no distributions".to_string(),
                    "Install a distro: wsl --install -d Ubuntu".to_string(),
                )
            } else {
                let names: Vec<&str> = distros.iter().map(|d| d.name.as_str()).collect();
                (
                    format!("only WSL1 distributions found: {}", names.join(", ")),
                    format!("Convert a distro to WSL2: wsl --set-version {} 2", names[0]),
                )
            };
            return (
                check(id, CheckStatus::Fail, detail, Some(hint), false),
                None,
            );
        }

        let selected =
            checks::select_wsl_distro(&distros, self.wsl_distro.as_deref()).map(|d| d.name.clone());
        let listing = v2
            .iter()
            .map(|d| {
                if d.is_default {
                    format!("{} (default)", d.name)
                } else {
                    d.name.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let result = if status_info.default_version == Some(1) {
            check(
                id,
                CheckStatus::Warn,
                format!("default WSL version is 1; WSL2 distros: {listing}"),
                Some("wsl --set-default-version 2".into()),
                false,
            )
        } else {
            pass(id, format!("default version 2; WSL2 distros: {listing}"))
        };
        (result, selected)
    }

    async fn check_wsl_kvm(&self, distro: Option<&str>) -> DoctorCheck {
        let id = ids::WSL_KVM;
        let Some(distro) = distro else {
            return check(
                id,
                CheckStatus::Skipped,
                "no WSL2 distribution available",
                None,
                false,
            );
        };
        let spec = wsl_spec()
            .args(["-d", distro, "--", "test", "-e", "/dev/kvm"])
            .timeout(WSL_EXEC_TIMEOUT);
        let hint = Some(
            "Enable nested virtualization: add `nestedVirtualization=true` under [wsl2] in \
             %USERPROFILE%\\.wslconfig, then run `wsl --shutdown` (requires Windows 11 and VT-x/AMD-V)"
                .to_string(),
        );
        match self.probe(spec).await {
            Probe::Ran(o) if o.success() => pass(id, format!("/dev/kvm present in {distro}")),
            Probe::Ran(o) if o.code == Some(1) => check(
                id,
                CheckStatus::Fail,
                format!("/dev/kvm not found in {distro}"),
                hint,
                false,
            ),
            Probe::Ran(o) => check(
                id,
                CheckStatus::Warn,
                format!(
                    "could not check /dev/kvm in {distro} (exit {:?}): {}",
                    o.code,
                    checks::first_line(&checks::decode_wsl_output(&format!(
                        "{}\n{}",
                        o.stderr, o.stdout
                    )))
                ),
                hint,
                false,
            ),
            Probe::Missing => check(id, CheckStatus::Skipped, "wsl.exe not found", None, false),
            Probe::Failed(e) => check(id, CheckStatus::Warn, e, hint, false),
        }
    }

    async fn check_docker(&self) -> DoctorCheck {
        let id = ids::DOCKER;
        let spec = CommandSpec::new("docker").args(["version", "--format", "{{json .}}"]);
        let start_hint = Some(
            "Start Docker Desktop (WSL2 backend) and wait until the engine is running".to_string(),
        );
        match self.probe(spec).await {
            Probe::Missing => check(
                id,
                CheckStatus::Fail,
                "docker CLI not found",
                Some("winget install --id Docker.DockerDesktop -e".into()),
                true,
            ),
            Probe::Failed(e) => check(
                id,
                CheckStatus::Fail,
                format!("Docker daemon did not respond: {e}"),
                start_hint,
                false,
            ),
            Probe::Ran(o) => {
                let info = checks::parse_docker_version(&o.stdout).unwrap_or_default();
                match &info.server_version {
                    Some(server) if info.server_os.as_deref() == Some("windows") => check(
                        id,
                        CheckStatus::Warn,
                        format!("Docker {server} is in Windows-containers mode"),
                        Some("Switch Docker Desktop to Linux containers".into()),
                        false,
                    ),
                    Some(server) => pass(
                        id,
                        format!(
                            "client {}, server {server} ({})",
                            info.client_version.as_deref().unwrap_or("unknown"),
                            info.server_os.as_deref().unwrap_or("linux")
                        ),
                    ),
                    None => {
                        let reason = checks::first_line(&o.stderr);
                        let detail = if reason.is_empty() {
                            "Docker daemon is not reachable (client only) — start Docker Desktop"
                                .to_string()
                        } else {
                            format!(
                                "Docker daemon is not reachable — start Docker Desktop ({reason})"
                            )
                        };
                        check(id, CheckStatus::Fail, detail, start_hint, false)
                    }
                }
            }
        }
    }

    async fn check_usbipd(&self) -> DoctorCheck {
        let id = ids::USBIPD;
        let winget_hint = Some("winget install --id dorssel.usbipd-win -e".to_string());
        match self
            .probe(CommandSpec::new("usbipd").arg("--version"))
            .await
        {
            Probe::Missing => check(
                id,
                CheckStatus::Fail,
                "usbipd-win not found",
                winget_hint,
                true,
            ),
            Probe::Failed(e) => check(id, CheckStatus::Warn, e, None, false),
            Probe::Ran(o) => {
                let text = format!("{}\n{}", o.stdout, o.stderr);
                match checks::parse_tool_version(&text) {
                    Some(v) if v >= checks::MIN_USBIPD_VERSION => {
                        pass(id, format!("usbipd-win {v}"))
                    }
                    Some(v) => check(
                        id,
                        CheckStatus::Fail,
                        format!(
                            "usbipd-win {v} is too old (need ≥ {})",
                            checks::MIN_USBIPD_VERSION
                        ),
                        Some("winget upgrade --id dorssel.usbipd-win -e".into()),
                        true,
                    ),
                    None => check(
                        id,
                        CheckStatus::Warn,
                        format!(
                            "usbipd found but version is unrecognized: {}",
                            checks::first_line(&text)
                        ),
                        None,
                        false,
                    ),
                }
            }
        }
    }

    async fn check_libimobiledevice(&self) -> DoctorCheck {
        let id = ids::LIBIMOBILEDEVICE;
        let mut found = Vec::new();
        let mut missing = Vec::new();
        for tool in checks::LIBIMOBILEDEVICE_TOOLS {
            let program = self.resolve(tool).await;
            match self.probe(CommandSpec::new(program).arg("--version")).await {
                Probe::Missing => missing.push(tool),
                Probe::Ran(o) => {
                    let text = format!("{}\n{}", o.stdout, o.stderr);
                    match checks::parse_tool_version(&text) {
                        Some(v) => found.push(format!("{tool} {v}")),
                        None => found.push(tool.to_string()),
                    }
                }
                Probe::Failed(_) => found.push(tool.to_string()),
            }
        }
        if missing.is_empty() {
            pass(id, found.join(", "))
        } else {
            check(
                id,
                CheckStatus::Fail,
                format!("missing: {}", missing.join(", ")),
                Some(format!(
                    "run `winios setup` to download the libimobiledevice Win32 build into {}",
                    self.bin_dir.display()
                )),
                true,
            )
        }
    }

    async fn check_zsign(&self) -> DoctorCheck {
        let id = ids::ZSIGN;
        let program = self.resolve("zsign").await;
        match self.probe(CommandSpec::new(program).arg("-v")).await {
            Probe::Missing => check(
                id,
                CheckStatus::Warn,
                "zsign not found (only needed for local re-signing)",
                Some(format!(
                    "run `winios setup` to download zsign into {}",
                    self.bin_dir.display()
                )),
                true,
            ),
            Probe::Ran(o) => {
                let text = format!("{}\n{}", o.stdout, o.stderr);
                match checks::parse_tool_version(&text) {
                    Some(v) => pass(id, format!("zsign {v}")),
                    None => pass(id, "zsign found"),
                }
            }
            Probe::Failed(_) => pass(id, "zsign found"),
        }
    }

    async fn check_cloudflared(&self) -> DoctorCheck {
        let id = ids::CLOUDFLARED;
        match self
            .probe(CommandSpec::new("cloudflared").arg("--version"))
            .await
        {
            Probe::Missing => check(
                id,
                CheckStatus::Fail,
                "cloudflared not found (needed to reach the Mac through a Cloudflare Tunnel)",
                Some(
                    "run `winios setup`, or: winget install --id Cloudflare.cloudflared -e                      (then restart WinIOS Studio so it sees the new PATH)"
                        .into(),
                ),
                true,
            ),
            Probe::Failed(e) => check(id, CheckStatus::Warn, e, None, false),
            Probe::Ran(o) => match checks::parse_tool_version(&format!("{}
{}", o.stdout, o.stderr)) {
                Some(v) => pass(id, format!("cloudflared {v}")),
                None => pass(id, "cloudflared found"),
            },
        }
    }

    async fn check_winget(&self) -> DoctorCheck {
        let id = ids::WINGET;
        match self
            .probe(CommandSpec::new("winget").arg("--version"))
            .await
        {
            Probe::Missing => check(
                id,
                CheckStatus::Fail,
                "winget not found (needed for automatic installs)",
                Some("Install \"App Installer\" from the Microsoft Store".into()),
                false,
            ),
            Probe::Failed(e) => check(id, CheckStatus::Warn, e, None, false),
            Probe::Ran(o) => match checks::parse_tool_version(&o.stdout) {
                Some(v) => pass(id, format!("winget {v}")),
                None => pass(id, format!("winget {}", checks::first_line(&o.stdout))),
            },
        }
    }
}

/// Fold the per-feature states into one check.
fn evaluate_features(states: &[(String, FeatureState)]) -> DoctorCheck {
    let id = ids::WINDOWS_FEATURES;
    let state_of = |name: &str| {
        states
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, s)| s.clone())
    };
    let mut disabled = Vec::new();
    let mut pending = Vec::new();
    let mut elevation = false;
    let mut errors = Vec::new();
    for name in checks::REQUIRED_FEATURES {
        match state_of(name) {
            Some(FeatureState::Enabled) => {}
            Some(FeatureState::Disabled) => disabled.push(name),
            Some(FeatureState::EnablePending) => pending.push(name),
            Some(FeatureState::RequiresElevation) => elevation = true,
            Some(FeatureState::Error(e)) => errors.push(format!("{name}: {e}")),
            None => errors.push(format!("{name}: no result")),
        }
    }
    if !disabled.is_empty() {
        check(
            id,
            CheckStatus::Fail,
            format!("disabled: {}", disabled.join(", ")),
            Some("run as administrator: wsl --install --no-distribution (then reboot)".into()),
            true,
        )
    } else if !pending.is_empty() {
        check(
            id,
            CheckStatus::Warn,
            format!("enabled, reboot pending: {}", pending.join(", ")),
            Some("Reboot Windows to finish enabling the features".into()),
            false,
        )
    } else if elevation {
        check(
            id,
            CheckStatus::Warn,
            "querying optional features requires administrator privileges",
            Some("Re-run `winios doctor` from an elevated terminal".into()),
            false,
        )
    } else if !errors.is_empty() {
        check(id, CheckStatus::Warn, errors.join("; "), None, false)
    } else {
        pass(
            id,
            format!("enabled: {}", checks::REQUIRED_FEATURES.join(", ")),
        )
    }
}

/// When the features could not be queried (no elevation) but WSL2 demonstrably
/// works, the features must be enabled — report Pass instead of a scary Warn.
fn refine_features(features: DoctorCheck, wsl: &DoctorCheck) -> DoctorCheck {
    let unknown_state = features.status == CheckStatus::Warn && !features.auto_fixable;
    let pending = features.detail.contains("reboot pending");
    if unknown_state && !pending && wsl.status == CheckStatus::Pass {
        pass(
            ids::WINDOWS_FEATURES,
            "WSL2 is working, so VirtualMachinePlatform and Microsoft-Windows-Subsystem-Linux are enabled",
        )
    } else {
        features
    }
}
