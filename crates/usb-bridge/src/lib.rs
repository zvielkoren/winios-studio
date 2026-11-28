//! # winios-usb-bridge
//!
//! Windows USB → WSL2 bridging with `usbipd-win`, and iOS device management with
//! `libimobiledevice` (`idevice_id`, `ideviceinfo`, `ideviceinstaller`).
//!
//! **Public API contract** (see `CLAUDE.md`): [`UsbBridge`], [`UsbipdDevice`].
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

use std::path::Path;
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use winios_core::{
    CoreError, DeviceInfo, EventBus, GeneralConfig, SharedRunner, UsbConfig, UsbLinkState,
};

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

/// usbipd-win + libimobiledevice facade. Cheap to clone.
#[derive(Debug, Clone)]
pub struct UsbBridge {
    runner: SharedRunner,
    config: UsbConfig,
    general: GeneralConfig,
    bus: EventBus,
}

impl UsbBridge {
    /// Create a bridge.
    pub fn new(runner: SharedRunner, config: UsbConfig, general: GeneralConfig, bus: EventBus) -> Self {
        Self {
            runner,
            config,
            general,
            bus,
        }
    }

    /// `usbipd list`.
    pub async fn list_usb_devices(&self) -> Result<Vec<UsbipdDevice>> {
        let _ = (&self.runner, &self.config, &self.general, &self.bus);
        Err(CoreError::NotImplemented("UsbBridge::list_usb_devices").into())
    }

    /// Bind + attach every Apple device to WSL2. Returns the attached devices.
    pub async fn attach_iphones(&self) -> Result<Vec<UsbipdDevice>> {
        Err(CoreError::NotImplemented("UsbBridge::attach_iphones").into())
    }

    /// Detach a device from WSL2.
    pub async fn detach(&self, busid: &str) -> Result<()> {
        let _ = busid;
        Err(CoreError::NotImplemented("UsbBridge::detach").into())
    }

    /// `idevice_id -l` + `ideviceinfo` for each device.
    pub async fn list_ios_devices(&self) -> Result<Vec<DeviceInfo>> {
        Err(CoreError::NotImplemented("UsbBridge::list_ios_devices").into())
    }

    /// `ideviceinfo -u <udid>`.
    pub async fn device_info(&self, udid: &str) -> Result<DeviceInfo> {
        let _ = udid;
        Err(CoreError::NotImplemented("UsbBridge::device_info").into())
    }

    /// Install an `.ipa` (`ideviceinstaller -i`). `udid = None` → first device.
    /// Publishes `AppEvent::DeployProgress`.
    pub async fn install_ipa(&self, udid: Option<&str>, ipa: &Path) -> Result<()> {
        let _ = (udid, ipa);
        Err(CoreError::NotImplemented("UsbBridge::install_ipa").into())
    }

    /// Uninstall an app by bundle id.
    pub async fn uninstall_app(&self, udid: Option<&str>, bundle_id: &str) -> Result<()> {
        let _ = (udid, bundle_id);
        Err(CoreError::NotImplemented("UsbBridge::uninstall_app").into())
    }

    /// List user-installed apps.
    pub async fn list_apps(&self, udid: Option<&str>) -> Result<Vec<InstalledApp>> {
        let _ = udid;
        Err(CoreError::NotImplemented("UsbBridge::list_apps").into())
    }

    /// Launch an app by bundle id (`idevicedebug run` or equivalent).
    pub async fn launch_app(&self, udid: Option<&str>, bundle_id: &str) -> Result<()> {
        let _ = (udid, bundle_id);
        Err(CoreError::NotImplemented("UsbBridge::launch_app").into())
    }

    /// Poll every `interval`, auto-attach if enabled, and publish
    /// `AppEvent::UsbLink` / `AppEvent::DeviceStatus` on changes until cancelled.
    pub fn spawn_watcher(&self, interval: Duration, cancel: CancellationToken) -> JoinHandle<()> {
        let _ = interval;
        tokio::spawn(async move { cancel.cancelled().await })
    }
}
