//! # winios-usb-bridge
//!
//! Windows USB → WSL2 bridging with `usbipd-win`, and iOS device management with
//! `libimobiledevice` (`idevice_id`, `ideviceinfo`, `ideviceinstaller`,
//! `idevicepair`, `idevicedebug`).
//!
//! **Public API contract** (see `CLAUDE.md`): [`UsbBridge`], [`UsbipdDevice`].
//!
//! ## Where libimobiledevice runs
//!
//! The tools either run natively on Windows (Win32 builds in `general.bin_dir` or on
//! `PATH`, talking to Apple's usbmuxd service) or inside the configured WSL2 distro
//! (`wsl -d <distro> --exec idevice_id -l`) after the iPhone was attached with
//! `usbipd attach --wsl`. [`ToolLocation`] is auto-detected on first use (native
//! first, WSL fallback) or forced with [`UsbBridge::with_location`].
//!
//! ## iOS 17+ app launching
//!
//! [`UsbBridge::launch_app`] uses `idevicedebug run`, which needs the
//! `com.apple.debugserver` service. On iOS ≤ 16 that requires a mounted Developer
//! Disk Image; iOS 17+ replaced it with a CoreDevice/RemoteXPC tunnel that
//! libimobiledevice does not support yet, so launching fails there with
//! [`UsbError::LaunchFailed`] carrying [`idevice::IOS17_LAUNCH_HINT`].
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod idevice;
pub mod location;
pub mod snapshot;
pub mod usbipd;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use regex::Regex;
use tokio::sync::OnceCell;
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use winios_core::{
    AppEvent, CommandOutput, CommandRunner, CommandSpec, CoreError, DeployProgress,
    DeviceConnectionState, DeviceInfo, DeviceStatus, EventBus, GeneralConfig, SharedRunner,
    StreamLine, UsbConfig, UsbLinkState, UsbLinkStatus,
};

pub use idevice::{InstallerLine, LockdownError, PairStatus};
pub use location::{windows_to_wsl_path, ToolLocation};
pub use snapshot::{attach_candidates, diff_snapshots, DeviceSnapshot, IosDeviceState};

use idevice::{
    classify_launch_line, classify_lockdown_error, humanize_status, is_empty_device_list_error,
    parse_app_list, parse_idevice_id_list, parse_ideviceinfo, parse_installer_line,
    parse_pair_validate, APP_OP_TIMEOUT, IDEVICEDEBUG, IDEVICEINFO, IDEVICEINSTALLER, IDEVICEPAIR,
    IDEVICE_ID,
};
use location::{device_path_arg, tool_spec, wsl_probe_spec};
use snapshot::{is_vendor, link_status, usb_device_status};

/// Errors from the USB bridge.
#[derive(Debug, thiserror::Error)]
pub enum UsbError {
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error("no iOS device connected")]
    NoDevice,
    #[error("device {0} is not paired/trusted — unlock it and tap \"Trust\"")]
    NotPaired(String),
    #[error("usbipd operation failed: {0}")]
    Usbipd(String),
    #[error("app installation failed: {0}")]
    InstallFailed(String),
    /// `ideviceinstaller -U` failed.
    #[error("app uninstall failed: {0}")]
    UninstallFailed(String),
    /// `idevicedebug run` failed (see [`idevice::IOS17_LAUNCH_HINT`]).
    #[error("app launch failed: {0}")]
    LaunchFailed(String),
    /// libimobiledevice was found neither natively nor in the WSL distro.
    #[error(
        "libimobiledevice tools (idevice_id) were not found natively (bin_dir / PATH) or in WSL distro `{distro}`"
    )]
    ToolsNotFound {
        /// The WSL distro that was probed.
        distro: String,
    },
}

/// Result alias for this crate.
pub type Result<T, E = UsbError> = std::result::Result<T, E>;

/// A device row from `usbipd list`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsbipdDevice {
    pub busid: String,
    pub vid: String,
    pub pid: String,
    pub description: String,
    pub state: UsbLinkState,
}

impl UsbipdDevice {
    /// Whether this is an Apple device.
    pub fn is_apple(&self) -> bool {
        self.vid.eq_ignore_ascii_case("05ac")
    }
}

/// Installed app summary (`ideviceinstaller -l`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledApp {
    pub bundle_id: String,
    pub name: String,
    pub version: String,
}

/// Minimum watcher poll interval.
pub const MIN_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// How long [`UsbBridge::launch_app`] watches `idevicedebug` output for an early
/// failure before reporting success.
pub const LAUNCH_GRACE: Duration = Duration::from_secs(3);

const NATIVE_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const WSL_PROBE_TIMEOUT: Duration = Duration::from_secs(60);

/// Compile a regex once; an invalid pattern is logged and treated as "no match"
/// instead of panicking.
pub(crate) fn cached_regex(
    cell: &'static OnceLock<Option<Regex>>,
    pattern: &str,
) -> Option<&'static Regex> {
    cell.get_or_init(|| match Regex::new(pattern) {
        Ok(re) => Some(re),
        Err(err) => {
            tracing::error!(%err, pattern, "invalid built-in regex");
            None
        }
    })
    .as_ref()
}

/// Resolved tool location plus the native binary directory (if any).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedTools {
    location: ToolLocation,
    native_dir: Option<PathBuf>,
}

fn output_text(out: &CommandOutput) -> String {
    format!("{}\n{}", out.stdout, out.stderr)
}

fn command_failed(spec: &CommandSpec, out: &CommandOutput) -> UsbError {
    let stderr = if out.stderr.trim().is_empty() {
        out.stdout.trim().to_string()
    } else {
        out.stderr.trim().to_string()
    };
    UsbError::Core(CoreError::CommandFailed {
        command: spec.display(),
        code: out.code,
        stderr,
    })
}

fn lockdown_to_error(kind: LockdownError, udid: &str) -> UsbError {
    match kind {
        LockdownError::NotPaired => UsbError::NotPaired(udid.to_string()),
        LockdownError::NoDevice => UsbError::NoDevice,
    }
}

/// Accumulates `ideviceinstaller` output and decides the final outcome.
#[derive(Debug, Default)]
struct InstallerTracker {
    completed: bool,
    error: Option<String>,
    lockdown: Option<LockdownError>,
}

impl InstallerTracker {
    fn feed(&mut self, line: &str) -> Option<InstallerLine> {
        let parsed = parse_installer_line(line)?;
        match &parsed {
            InstallerLine::Complete => self.completed = true,
            InstallerLine::Error(e) => {
                let lower = e.to_ascii_lowercase();
                if self.lockdown.is_none() && !lower.contains("install failed") {
                    self.lockdown = classify_lockdown_error(e);
                }
                if self.error.is_none() {
                    self.error = Some(e.clone());
                }
            }
            InstallerLine::Info(text) => {
                let lower = text.to_ascii_lowercase();
                if self.lockdown.is_none()
                    && (lower.contains("could not") || lower.contains("no device"))
                {
                    self.lockdown = classify_lockdown_error(text);
                }
            }
            InstallerLine::Progress { .. } => {}
        }
        Some(parsed)
    }

    fn finish(self, udid: &str, exit: Option<i32>, fail: fn(String) -> UsbError) -> Result<()> {
        if let Some(kind) = self.lockdown {
            return Err(lockdown_to_error(kind, udid));
        }
        if let Some(err) = self.error {
            return Err(fail(err));
        }
        if self.completed {
            return Ok(());
        }
        match exit {
            Some(0) => {
                warn!("ideviceinstaller exited successfully without a `Complete` line");
                Ok(())
            }
            code => Err(fail(format!(
                "ideviceinstaller exited with code {code:?} before completing"
            ))),
        }
    }
}

/// Logs each distinct watcher failure once instead of on every poll.
#[derive(Debug, Default)]
struct ErrorLatch {
    last: HashMap<&'static str, String>,
}

impl ErrorLatch {
    fn report(&mut self, source: &'static str, err: &UsbError) {
        let msg = err.to_string();
        if self.last.get(source) != Some(&msg) {
            warn!(source, error = %msg, "usb watcher poll failed");
            self.last.insert(source, msg);
        }
    }

    fn clear(&mut self, source: &'static str) {
        if self.last.remove(source).is_some() {
            info!(source, "usb watcher recovered");
        }
    }
}

async fn detect_tools(
    runner: &dyn CommandRunner,
    general: &GeneralConfig,
) -> Result<ResolvedTools> {
    let mut native_dirs: Vec<Option<PathBuf>> = Vec::with_capacity(2);
    if let Some(dir) = &general.bin_dir {
        native_dirs.push(Some(dir.clone()));
    }
    native_dirs.push(None);

    for dir in native_dirs {
        let spec = tool_spec(&ToolLocation::Native, dir.as_deref(), IDEVICE_ID, ["-l"])
            .timeout(NATIVE_PROBE_TIMEOUT);
        match runner.run(&spec).await {
            Ok(_) => {
                info!(dir = ?dir, "using native libimobiledevice");
                return Ok(ResolvedTools {
                    location: ToolLocation::Native,
                    native_dir: dir,
                });
            }
            Err(CoreError::BinaryNotFound(_)) => {}
            Err(err) => debug!(%err, "native libimobiledevice probe failed"),
        }
    }

    let distro = general.wsl_distro.clone();
    let probe = wsl_probe_spec(&distro, IDEVICE_ID, WSL_PROBE_TIMEOUT);
    match runner.run(&probe).await {
        Ok(out) if out.success() => {
            info!(%distro, "using libimobiledevice inside WSL");
            return Ok(ResolvedTools {
                location: ToolLocation::wsl(distro),
                native_dir: None,
            });
        }
        Ok(out) => debug!(code = ?out.code, "idevice_id not found in WSL distro"),
        Err(err) => debug!(%err, "WSL libimobiledevice probe failed"),
    }
    Err(UsbError::ToolsNotFound { distro })
}

/// usbipd-win + libimobiledevice facade. Cheap to clone.
#[derive(Debug, Clone)]
pub struct UsbBridge {
    runner: SharedRunner,
    config: UsbConfig,
    general: GeneralConfig,
    bus: EventBus,
    tools: Arc<OnceCell<ResolvedTools>>,
}

impl UsbBridge {
    /// Create a bridge. The libimobiledevice [`ToolLocation`] is auto-detected on
    /// first use (native first, then WSL `general.wsl_distro`).
    pub fn new(
        runner: SharedRunner,
        config: UsbConfig,
        general: GeneralConfig,
        bus: EventBus,
    ) -> Self {
        Self {
            runner,
            config,
            general,
            bus,
            tools: Arc::new(OnceCell::new()),
        }
    }

    /// Force where libimobiledevice runs instead of auto-detecting it. Native tools
    /// are taken from `general.bin_dir` when set, otherwise from `PATH`.
    pub fn with_location(mut self, location: ToolLocation) -> Self {
        let native_dir = match location {
            ToolLocation::Native => self.general.bin_dir.clone(),
            ToolLocation::Wsl { .. } => None,
        };
        self.tools = Arc::new(OnceCell::new_with(Some(ResolvedTools {
            location,
            native_dir,
        })));
        self
    }

    /// The (possibly auto-detected) libimobiledevice location. Detection results are
    /// cached; a failed detection is retried on the next call.
    #[tracing::instrument(skip(self))]
    pub async fn tool_location(&self) -> Result<ToolLocation> {
        Ok(self.resolve_tools().await?.location)
    }

    async fn resolve_tools(&self) -> Result<ResolvedTools> {
        self.tools
            .get_or_try_init(|| detect_tools(self.runner.as_ref(), &self.general))
            .await
            .cloned()
    }

    async fn idevice_spec(
        &self,
        tool: &str,
        args: Vec<String>,
        timeout: Option<Duration>,
    ) -> Result<CommandSpec> {
        let tools = self.resolve_tools().await?;
        let spec = tool_spec(&tools.location, tools.native_dir.as_deref(), tool, args);
        Ok(match timeout {
            Some(t) => spec.timeout(t),
            None => spec,
        })
    }

    async fn resolve_udid(&self, udid: Option<&str>) -> Result<String> {
        match udid.map(str::trim).filter(|u| !u.is_empty()) {
            Some(u) => Ok(u.to_string()),
            None => self
                .list_udids()
                .await?
                .into_iter()
                .next()
                .ok_or(UsbError::NoDevice),
        }
    }

    // ------------------------------------------------------------------
    // usbipd
    // ------------------------------------------------------------------

    /// List USB devices known to usbipd-win: `usbipd state` (JSON) when supported,
    /// falling back to parsing `usbipd list`.
    #[tracing::instrument(skip(self))]
    pub async fn list_usb_devices(&self) -> Result<Vec<UsbipdDevice>> {
        let spec = usbipd::state_spec();
        match self.runner.run(&spec).await {
            Ok(out) if out.success() => match usbipd::parse_usbipd_state(&out.stdout) {
                Ok(devices) => return Ok(devices),
                Err(err) => {
                    debug!(%err, "unparseable `usbipd state`, falling back to `usbipd list`")
                }
            },
            Ok(out) => {
                debug!(code = ?out.code, "`usbipd state` unsupported, falling back to `usbipd list`")
            }
            Err(err @ CoreError::BinaryNotFound(_)) => return Err(err.into()),
            Err(err) => debug!(%err, "`usbipd state` failed, falling back to `usbipd list`"),
        }
        let spec = usbipd::list_spec();
        let out = self.runner.run(&spec).await?;
        if !out.success() {
            return Err(UsbError::Usbipd(format!(
                "usbipd list failed: {}",
                usbipd::usbipd_error_message(&out)
            )));
        }
        Ok(usbipd::parse_usbipd_list(&out.stdout))
    }

    /// Bind + attach every Apple device (`usb.apple_vendor_id`) to WSL2. Returns the
    /// attached devices (already-attached ones included). Fails only when every
    /// Apple device failed; individual failures are logged.
    #[tracing::instrument(skip(self))]
    pub async fn attach_iphones(&self) -> Result<Vec<UsbipdDevice>> {
        let apple: Vec<UsbipdDevice> = self
            .list_usb_devices()
            .await?
            .into_iter()
            .filter(|d| is_vendor(d, &self.config.apple_vendor_id))
            .collect();
        if apple.is_empty() {
            info!("no Apple USB devices found");
            return Ok(Vec::new());
        }
        let mut attached = Vec::with_capacity(apple.len());
        let mut first_err = None;
        for dev in apple {
            let busid = dev.busid.clone();
            match self.attach_device(dev).await {
                Ok(d) => attached.push(d),
                Err(err) => {
                    warn!(%busid, %err, "failed to attach Apple device");
                    first_err.get_or_insert(err);
                }
            }
        }
        match (attached.is_empty(), first_err) {
            (true, Some(err)) => Err(err),
            _ => Ok(attached),
        }
    }

    /// Share every not-yet-shared Apple device with WSL through **one Windows
    /// administrator (UAC) prompt per device**, then attach them all.
    #[tracing::instrument(skip(self))]
    pub async fn share_iphones_elevated(&self) -> Result<Vec<UsbipdDevice>> {
        let devices = self.list_usb_devices().await?;
        for dev in devices.iter().filter(|d| {
            is_vendor(d, &self.config.apple_vendor_id) && d.state == UsbLinkState::NotShared
        }) {
            let spec = usbipd::bind_elevated_spec(&dev.busid).ok_or_else(|| {
                UsbError::Usbipd(format!("unexpected USB bus id `{}`", dev.busid))
            })?;
            info!(busid = %dev.busid, "asking for administrator rights to share the device");
            let out = self.runner.run(&spec).await?;
            if !out.success() {
                let text = format!("{}{}", out.stdout, out.stderr).to_ascii_lowercase();
                return Err(UsbError::Usbipd(
                    if text.contains("canceled by the user")
                        || text.contains("cancelled by the user")
                    {
                        "administrator permission was declined — the iPhone stays unshared".into()
                    } else {
                        format!(
                        "sharing {} failed (exit {:?}); try in an admin terminal: usbipd bind --busid {}",
                        dev.busid, out.code, dev.busid
                    )
                    },
                ));
            }
            self.bus
                .publish(AppEvent::UsbLink(link_status(dev, UsbLinkState::Shared)));
        }
        self.attach_iphones().await
    }

    /// Bind (if needed) and attach one device, publishing `UsbLink` / `DeviceStatus`.
    async fn attach_device(&self, mut dev: UsbipdDevice) -> Result<UsbipdDevice> {
        if dev.state == UsbLinkState::Attached {
            return Ok(dev);
        }
        if dev.state == UsbLinkState::NotShared {
            let spec = usbipd::bind_spec(&dev.busid);
            let out = self.runner.run(&spec).await?;
            if !out.success() && !usbipd::is_already_shared(&out) {
                if usbipd::is_access_denied(&out) {
                    return Err(UsbError::Usbipd(format!(
                        "run once as administrator: usbipd bind --busid {}",
                        dev.busid
                    )));
                }
                return Err(UsbError::Usbipd(format!(
                    "bind {} failed: {}",
                    dev.busid,
                    usbipd::usbipd_error_message(&out)
                )));
            }
            info!(busid = %dev.busid, "bound USB device");
            dev.state = UsbLinkState::Shared;
            self.bus
                .publish(AppEvent::UsbLink(link_status(&dev, UsbLinkState::Shared)));
        }

        let spec = usbipd::attach_spec(&dev.busid);
        let out = self.runner.run(&spec).await?;
        if !out.success() && !usbipd::is_already_attached(&out) {
            return Err(UsbError::Usbipd(format!(
                "attach {} to WSL failed: {}",
                dev.busid,
                usbipd::usbipd_error_message(&out)
            )));
        }
        info!(busid = %dev.busid, "attached USB device to WSL2");
        dev.state = UsbLinkState::Attached;
        self.bus
            .publish(AppEvent::UsbLink(link_status(&dev, UsbLinkState::Attached)));
        if is_vendor(&dev, &self.config.apple_vendor_id) {
            self.bus.publish(AppEvent::DeviceStatus(usb_device_status(
                &dev,
                DeviceConnectionState::AttachedToWsl,
            )));
        }
        Ok(dev)
    }

    /// Detach a device from WSL2 (`usbipd detach --busid`). Detaching a device that
    /// is not attached succeeds.
    #[tracing::instrument(skip(self))]
    pub async fn detach(&self, busid: &str) -> Result<()> {
        let spec = usbipd::detach_spec(busid);
        let out = self.runner.run(&spec).await?;
        if !out.success() {
            let lower = output_text(&out).to_ascii_lowercase();
            if !lower.contains("not attached") {
                return Err(UsbError::Usbipd(format!(
                    "detach {busid} failed: {}",
                    usbipd::usbipd_error_message(&out)
                )));
            }
        }
        info!(%busid, "detached USB device from WSL2");
        // Best effort: report the post-detach state with full device details.
        let found = match self.list_usb_devices().await {
            Ok(list) => list.into_iter().find(|d| d.busid == busid),
            Err(err) => {
                debug!(%err, "could not refresh usbipd list after detach");
                None
            }
        };
        match found {
            Some(dev) => {
                self.bus
                    .publish(AppEvent::UsbLink(link_status(&dev, dev.state)));
                if is_vendor(&dev, &self.config.apple_vendor_id) {
                    self.bus.publish(AppEvent::DeviceStatus(usb_device_status(
                        &dev,
                        DeviceConnectionState::UsbDetected,
                    )));
                }
            }
            None => self.bus.publish(AppEvent::UsbLink(UsbLinkStatus {
                busid: busid.to_string(),
                vid_pid: String::new(),
                description: String::new(),
                state: UsbLinkState::Detached,
            })),
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // libimobiledevice
    // ------------------------------------------------------------------

    /// UDIDs of connected iOS devices (`idevice_id -l`). An empty list is returned
    /// when no device / usbmuxd is available.
    #[tracing::instrument(skip(self))]
    pub async fn list_udids(&self) -> Result<Vec<String>> {
        let spec = self
            .idevice_spec(IDEVICE_ID, vec!["-l".into()], Some(idevice::QUERY_TIMEOUT))
            .await?;
        let out = self.runner.run(&spec).await?;
        if out.success() {
            return Ok(parse_idevice_id_list(&out.stdout));
        }
        if is_empty_device_list_error(&output_text(&out)) {
            return Ok(Vec::new());
        }
        Err(command_failed(&spec, &out))
    }

    /// `idevice_id -l` + `ideviceinfo` for each device. Unpaired devices are
    /// included with the (partial) info readable without pairing; devices that
    /// cannot be queried at all are skipped with a warning.
    #[tracing::instrument(skip(self))]
    pub async fn list_ios_devices(&self) -> Result<Vec<DeviceInfo>> {
        let mut devices = Vec::new();
        for udid in self.list_udids().await? {
            match self.probe_device(&udid).await {
                IosDeviceState::Ready(info) | IosDeviceState::Unpaired(info) => devices.push(info),
                IosDeviceState::Error(err) => warn!(%udid, %err, "skipping unreadable iOS device"),
            }
        }
        Ok(devices)
    }

    /// `ideviceinfo -u <udid>`. Lockdown/pairing failures map to
    /// [`UsbError::NotPaired`], unknown devices to [`UsbError::NoDevice`].
    #[tracing::instrument(skip(self))]
    pub async fn device_info(&self, udid: &str) -> Result<DeviceInfo> {
        self.ideviceinfo(udid, false).await
    }

    async fn ideviceinfo(&self, udid: &str, simple: bool) -> Result<DeviceInfo> {
        let mut args = vec!["-u".to_string(), udid.to_string()];
        if simple {
            args.push("-s".into());
        }
        let spec = self
            .idevice_spec(IDEVICEINFO, args, Some(idevice::QUERY_TIMEOUT))
            .await?;
        let out = self.runner.run(&spec).await?;
        if out.success() {
            match parse_ideviceinfo(udid, &out.stdout) {
                Ok(info) => return Ok(info),
                Err(err) => {
                    if let Some(kind) = classify_lockdown_error(&output_text(&out)) {
                        return Err(lockdown_to_error(kind, udid));
                    }
                    return Err(err.into());
                }
            }
        }
        if let Some(kind) = classify_lockdown_error(&output_text(&out)) {
            return Err(lockdown_to_error(kind, udid));
        }
        Err(command_failed(&spec, &out))
    }

    async fn probe_device(&self, udid: &str) -> IosDeviceState {
        match self.device_info(udid).await {
            Ok(info) => IosDeviceState::Ready(info),
            Err(UsbError::NotPaired(_)) => {
                let partial = match self.ideviceinfo(udid, true).await {
                    Ok(info) => info,
                    Err(err) => {
                        debug!(%udid, %err, "simple-mode ideviceinfo failed");
                        DeviceInfo {
                            udid: udid.to_string(),
                            ..DeviceInfo::default()
                        }
                    }
                };
                IosDeviceState::Unpaired(partial)
            }
            Err(err) => IosDeviceState::Error(err.to_string()),
        }
    }

    /// Pairing state via `idevicepair -u <udid> validate`.
    #[tracing::instrument(skip(self))]
    pub async fn pair_status(&self, udid: &str) -> Result<PairStatus> {
        let spec = self
            .idevice_spec(
                IDEVICEPAIR,
                vec!["-u".into(), udid.into(), "validate".into()],
                Some(idevice::QUERY_TIMEOUT),
            )
            .await?;
        let out = self.runner.run(&spec).await?;
        let text = output_text(&out);
        if classify_lockdown_error(&text) == Some(LockdownError::NoDevice) {
            return Err(UsbError::NoDevice);
        }
        parse_pair_validate(out.success(), &text).ok_or_else(|| command_failed(&spec, &out))
    }

    /// Install an `.ipa` (`ideviceinstaller -u <udid> -i <path>`). `udid = None` →
    /// first device. Output is streamed and published as `AppEvent::DeployProgress`.
    /// When tools run in WSL the path is converted to `/mnt/<drive>/...`.
    #[tracing::instrument(skip(self, ipa), fields(ipa = %ipa.display()))]
    pub async fn install_ipa(&self, udid: Option<&str>, ipa: &Path) -> Result<()> {
        let meta = tokio::fs::metadata(ipa)
            .await
            .map_err(|e| UsbError::InstallFailed(format!("cannot read {}: {e}", ipa.display())))?;
        if !meta.is_file() {
            return Err(UsbError::InstallFailed(format!(
                "{} is not a file",
                ipa.display()
            )));
        }
        let abs = std::path::absolute(ipa).map_err(CoreError::Io)?;
        let udid = self.resolve_udid(udid).await?;
        let tools = self.resolve_tools().await?;
        let path_arg = device_path_arg(&tools.location, &abs).ok_or_else(|| {
            UsbError::InstallFailed(format!(
                "{} cannot be accessed from {} (copy it to a local drive)",
                abs.display(),
                tools.location
            ))
        })?;
        let spec = tool_spec(
            &tools.location,
            tools.native_dir.as_deref(),
            IDEVICEINSTALLER,
            ["-u", udid.as_str(), "-i", path_arg.as_str()],
        );

        let file_name = abs
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path_arg.clone());
        self.publish_deploy(&udid, format!("Uploading {file_name} to device"), Some(0.0));

        let mut stream = self.runner.stream(&spec).await?;
        let mut tracker = InstallerTracker::default();
        let mut exit = None;
        while let Some(item) = stream.next_line().await {
            match item {
                StreamLine::Stdout(line) | StreamLine::Stderr(line) => {
                    debug!(%line, "ideviceinstaller");
                    if let Some(parsed) = tracker.feed(&line) {
                        self.publish_installer_line(&udid, &parsed);
                    }
                }
                StreamLine::Exit(code) => {
                    exit = code;
                    break;
                }
            }
        }
        let result = tracker.finish(&udid, exit, UsbError::InstallFailed);
        match &result {
            Ok(()) => {
                info!(%udid, "installed {file_name}");
                self.publish_deploy(&udid, format!("Installed {file_name}"), Some(100.0));
            }
            Err(err) => {
                warn!(%udid, %err, "install failed");
                self.publish_deploy(&udid, format!("Install failed: {err}"), None);
            }
        }
        result
    }

    fn publish_deploy(&self, udid: &str, message: String, percent: Option<f32>) {
        self.bus.publish(AppEvent::DeployProgress(DeployProgress {
            udid: udid.to_string(),
            message,
            percent,
        }));
    }

    fn publish_installer_line(&self, udid: &str, line: &InstallerLine) {
        match line {
            InstallerLine::Progress { status, percent } => {
                self.publish_deploy(udid, humanize_status(status), *percent);
            }
            InstallerLine::Info(text) => self.publish_deploy(udid, text.clone(), None),
            // Completion / failure are reported once by the caller.
            InstallerLine::Complete | InstallerLine::Error(_) => {}
        }
    }

    /// Uninstall an app by bundle id (`ideviceinstaller -u <udid> -U <bundle_id>`).
    #[tracing::instrument(skip(self))]
    pub async fn uninstall_app(&self, udid: Option<&str>, bundle_id: &str) -> Result<()> {
        let udid = self.resolve_udid(udid).await?;
        let spec = self
            .idevice_spec(
                IDEVICEINSTALLER,
                vec!["-u".into(), udid.clone(), "-U".into(), bundle_id.into()],
                Some(APP_OP_TIMEOUT),
            )
            .await?;
        let out = self.runner.run(&spec).await?;
        let mut tracker = InstallerTracker::default();
        for line in output_text(&out).lines() {
            tracker.feed(line);
        }
        tracker.finish(&udid, out.code, UsbError::UninstallFailed)?;
        info!(%udid, %bundle_id, "uninstalled app");
        Ok(())
    }

    /// List user-installed apps (`ideviceinstaller -u <udid> -l`).
    #[tracing::instrument(skip(self))]
    pub async fn list_apps(&self, udid: Option<&str>) -> Result<Vec<InstalledApp>> {
        let udid = self.resolve_udid(udid).await?;
        let spec = self
            .idevice_spec(
                IDEVICEINSTALLER,
                vec!["-u".into(), udid.clone(), "-l".into()],
                Some(APP_OP_TIMEOUT),
            )
            .await?;
        let out = self.runner.run(&spec).await?;
        let text = output_text(&out);
        let lower = text.to_ascii_lowercase();
        if !out.success()
            || lower.contains("could not connect")
            || lower.contains("no device found")
        {
            if let Some(kind) = classify_lockdown_error(&text) {
                return Err(lockdown_to_error(kind, &udid));
            }
        }
        if !out.success() {
            return Err(command_failed(&spec, &out));
        }
        Ok(parse_app_list(&out.stdout))
    }

    /// Launch an app by bundle id with `idevicedebug -u <udid> run <bundle_id>`.
    ///
    /// Output is watched for [`LAUNCH_GRACE`]; early failures (missing
    /// debugserver / Developer Disk Image, app not installed, pairing) are returned
    /// as errors. After that the app is considered running and `idevicedebug` keeps
    /// running in a background task (it relays the app's stdout to `tracing` and
    /// exits with the app). **iOS 17+**: libimobiledevice cannot reach the new
    /// CoreDevice debug tunnel, so this typically fails with
    /// [`UsbError::LaunchFailed`] on those devices.
    #[tracing::instrument(skip(self))]
    pub async fn launch_app(&self, udid: Option<&str>, bundle_id: &str) -> Result<()> {
        let udid = self.resolve_udid(udid).await?;
        let spec = self
            .idevice_spec(
                IDEVICEDEBUG,
                vec!["-u".into(), udid.clone(), "run".into(), bundle_id.into()],
                None,
            )
            .await?;
        let mut stream = self.runner.stream(&spec).await?;
        let grace = tokio::time::sleep(LAUNCH_GRACE);
        tokio::pin!(grace);
        loop {
            tokio::select! {
                item = stream.next_line() => match item {
                    Some(StreamLine::Stdout(line) | StreamLine::Stderr(line)) => {
                        let lower = line.to_ascii_lowercase();
                        if lower.contains("no device found") {
                            return Err(UsbError::NoDevice);
                        }
                        if lower.contains("lockdownd") {
                            return Err(UsbError::NotPaired(udid));
                        }
                        if let Some(err) = classify_launch_line(&line) {
                            return Err(UsbError::LaunchFailed(err));
                        }
                        debug!(%line, "idevicedebug");
                    }
                    Some(StreamLine::Exit(Some(0))) | None => {
                        info!(%udid, %bundle_id, "app launched and exited");
                        return Ok(());
                    }
                    Some(StreamLine::Exit(code)) => {
                        return Err(UsbError::LaunchFailed(format!(
                            "idevicedebug exited with code {code:?}"
                        )));
                    }
                },
                () = &mut grace => {
                    info!(%udid, %bundle_id, "app launched");
                    tokio::spawn(async move {
                        while let Some(item) = stream.next_line().await {
                            match item {
                                StreamLine::Stdout(line) | StreamLine::Stderr(line) => {
                                    debug!(target: "winios_usb_bridge::app", "{line}");
                                }
                                StreamLine::Exit(code) => {
                                    info!(?code, "idevicedebug exited");
                                    break;
                                }
                            }
                        }
                    });
                    return Ok(());
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Watcher
    // ------------------------------------------------------------------

    /// Take one snapshot, reusing `prev` for sources that fail and for iOS devices
    /// that were already `Ready` (no re-query).
    async fn poll_once(&self, prev: &DeviceSnapshot, latch: &mut ErrorLatch) -> DeviceSnapshot {
        let vid = self.config.apple_vendor_id.as_str();
        let mut cur = DeviceSnapshot {
            usb: prev.usb.clone(),
            ios: BTreeMap::new(),
        };
        let usb_ok = match self.list_usb_devices().await {
            Ok(list) => {
                latch.clear("usbipd");
                cur.usb = list.into_iter().map(|d| (d.busid.clone(), d)).collect();
                true
            }
            Err(err) => {
                latch.report("usbipd", &err);
                false
            }
        };
        let apple_present = cur.usb.values().any(|d| is_vendor(d, vid));
        let apple_attached = cur
            .usb
            .values()
            .any(|d| is_vendor(d, vid) && d.state == UsbLinkState::Attached);
        let known_wsl = self.tools.get().map(|t| t.location.is_wsl());
        // Avoid booting WSL / spawning tools when no iPhone can possibly be visible.
        let probe_ios = if !usb_ok {
            true
        } else if !apple_present {
            false
        } else if known_wsl == Some(true) {
            apple_attached
        } else {
            true
        };
        if probe_ios {
            match self.list_udids().await {
                Ok(udids) => {
                    latch.clear("libimobiledevice");
                    for udid in udids {
                        let state = match prev.ios.get(&udid) {
                            Some(s @ IosDeviceState::Ready(_)) => s.clone(),
                            _ => self.probe_device(&udid).await,
                        };
                        cur.ios.insert(udid, state);
                    }
                }
                Err(err) => {
                    latch.report("libimobiledevice", &err);
                    cur.ios = prev.ios.clone();
                }
            }
        }
        cur
    }

    async fn auto_attach(&self, prev: &DeviceSnapshot, cur: &mut DeviceSnapshot) {
        let candidates = attach_candidates(prev, cur, &self.config.apple_vendor_id);
        if candidates.is_empty() {
            return;
        }
        // Attaching to WSL hides the iPhone from native (Windows) libimobiledevice.
        if let Ok(tools) = self.resolve_tools().await {
            if tools.location == ToolLocation::Native {
                debug!("native libimobiledevice in use; not auto-attaching to WSL");
                return;
            }
        }
        for busid in candidates {
            let Some(dev) = cur.usb.get(&busid).cloned() else {
                continue;
            };
            match self.attach_device(dev).await {
                Ok(updated) => {
                    cur.usb.insert(busid, updated);
                }
                Err(err) => {
                    warn!(%busid, %err, "auto-attach failed");
                    self.bus.publish(AppEvent::DeviceStatus(DeviceStatus {
                        udid: None,
                        state: DeviceConnectionState::Error,
                        info: None,
                        message: Some(err.to_string()),
                    }));
                }
            }
        }
    }

    async fn watch_loop(self, interval: Duration, cancel: CancellationToken) {
        let mut prev = DeviceSnapshot::default();
        let mut latch = ErrorLatch::default();
        let mut ticker = tokio::time::interval(interval.max(MIN_POLL_INTERVAL));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        info!(
            ?interval,
            auto_attach = self.config.auto_attach,
            "usb watcher started"
        );
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                _ = ticker.tick() => {}
            }
            let step = async {
                let mut cur = self.poll_once(&prev, &mut latch).await;
                for event in diff_snapshots(&prev, &cur, &self.config.apple_vendor_id) {
                    self.bus.publish(event);
                }
                if self.config.auto_attach {
                    self.auto_attach(&prev, &mut cur).await;
                }
                cur
            };
            let next = tokio::select! {
                biased;
                () = cancel.cancelled() => None,
                cur = step => Some(cur),
            };
            match next {
                Some(cur) => prev = cur,
                None => break,
            }
        }
        info!("usb watcher stopped");
    }

    /// Poll every `interval`, auto-attach if enabled, and publish
    /// `AppEvent::UsbLink` / `AppEvent::DeviceStatus` on changes until cancelled.
    ///
    /// Auto-attach only happens when libimobiledevice runs in WSL (or could not be
    /// located): attaching hides the device from native Windows tools. Each Apple
    /// device is attached once when it appears or changes state, so a failing bind
    /// (e.g. missing admin rights) is reported once instead of on every poll.
    pub fn spawn_watcher(&self, interval: Duration, cancel: CancellationToken) -> JoinHandle<()> {
        let bridge = self.clone();
        tokio::spawn(bridge.watch_loop(interval, cancel))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_outcomes() {
        let mut t = InstallerTracker::default();
        t.feed("Install: CreatingStagingDirectory (5%)");
        t.feed("Install: Complete");
        assert!(t.finish("u", Some(0), UsbError::InstallFailed).is_ok());

        let mut t = InstallerTracker::default();
        t.feed("ERROR: Install failed. Got error \"X\"");
        assert!(matches!(
            t.finish("u", Some(0), UsbError::InstallFailed),
            Err(UsbError::InstallFailed(m)) if m.contains("Got error")
        ));

        let mut t = InstallerTracker::default();
        t.feed("Could not connect to lockdownd. Exiting.");
        assert!(
            matches!(t.finish("u", Some(1), UsbError::InstallFailed), Err(UsbError::NotPaired(u)) if u == "u")
        );

        let mut t = InstallerTracker::default();
        t.feed("No device found with udid u, is it plugged in?");
        assert!(matches!(
            t.finish("u", Some(1), UsbError::InstallFailed),
            Err(UsbError::NoDevice)
        ));

        let t = InstallerTracker::default();
        assert!(matches!(
            t.finish("u", Some(3), UsbError::UninstallFailed),
            Err(UsbError::UninstallFailed(_))
        ));
        assert!(InstallerTracker::default()
            .finish("u", Some(0), UsbError::InstallFailed)
            .is_ok());

        // Paths that merely contain lockdown-ish words do not trigger NotPaired.
        let mut t = InstallerTracker::default();
        t.feed("Copying 'C:\\pairing\\app.ipa' to device... DONE.");
        t.feed("Install: Complete");
        assert!(t.finish("u", Some(0), UsbError::InstallFailed).is_ok());
    }
}
