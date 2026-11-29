//! Shared IPC / event schema.
//!
//! Every type here is `Serialize + Deserialize` with `camelCase` field names so it
//! can be sent verbatim to the TypeScript UI (mirrored in `ui/src/types.ts`).
//! [`AppEvent`] is serialized adjacently tagged: `{ "type": "syslog", "payload": { ... } }`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Top-level event published on the [`crate::EventBus`] and forwarded to the UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "camelCase")]
pub enum AppEvent {
    /// A single environment check finished (`winios doctor`).
    DoctorCheck(DoctorCheck),
    /// Progress from the dependency installer.
    InstallProgress(InstallProgress),
    /// macOS VM / container lifecycle change.
    VmState(VmState),
    /// Periodic container resource sample.
    VmTelemetry(VmTelemetry),
    /// iOS device connection status change.
    DeviceStatus(DeviceStatus),
    /// usbipd-win USB link status change.
    UsbLink(UsbLinkStatus),
    /// Build pipeline progress.
    BuildProgress(BuildProgress),
    /// Raw build/tool log line (for the build console).
    BuildLog(BuildLogLine),
    /// Code signing progress.
    SignProgress(SignProgress),
    /// IPA deployment progress.
    DeployProgress(DeployProgress),
    /// A parsed device syslog entry.
    Syslog(SyslogEntry),
    /// A structured audio/DSP metric frame extracted from the syslog.
    AudioTelemetry(AudioTelemetryFrame),
    /// Screen mirror session status.
    MirrorStatus(MirrorStatus),
    /// User-facing notification / toast.
    Notification(Notification),
}

// ---------------------------------------------------------------------------
// Doctor / bootstrap
// ---------------------------------------------------------------------------

/// Outcome of a single environment check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
    Skipped,
}

/// Result of one `winios doctor` check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorCheck {
    /// Stable machine id, e.g. `"virtualization"`, `"wsl2"`, `"docker"`, `"usbipd"`, `"libimobiledevice"`.
    pub id: String,
    /// Human readable title.
    pub name: String,
    pub status: CheckStatus,
    /// What was detected (version string, error, ...).
    pub detail: String,
    /// How to fix it manually, if failing.
    pub fix_hint: Option<String>,
    /// Whether `winios setup` can fix this automatically.
    pub auto_fixable: bool,
}

/// Progress of an installer step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallProgress {
    pub component: String,
    pub message: String,
    /// 0.0..=100.0 when known.
    pub percent: Option<f32>,
    pub done: bool,
}

// ---------------------------------------------------------------------------
// VM
// ---------------------------------------------------------------------------

/// Lifecycle phase of the Docker-OSX container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VmPhase {
    NotInstalled,
    Downloading,
    Stopped,
    Starting,
    Booting,
    Running,
    Stopping,
    Error,
}

/// VM state snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VmState {
    pub phase: VmPhase,
    pub message: Option<String>,
}

/// Container resource usage sample (from `docker stats`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VmTelemetry {
    pub timestamp: DateTime<Utc>,
    pub cpu_percent: f64,
    pub mem_used_bytes: u64,
    pub mem_limit_bytes: u64,
    pub net_rx_bytes: u64,
    pub net_tx_bytes: u64,
    pub pids: u32,
}

// ---------------------------------------------------------------------------
// USB / Device
// ---------------------------------------------------------------------------

/// Static information about an iOS device (`ideviceinfo`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub udid: String,
    /// `DeviceName`, e.g. "Zvi's iPhone".
    pub name: String,
    /// `ProductType`, e.g. "iPhone15,2".
    pub product_type: String,
    /// `ProductVersion` (iOS version), e.g. "17.5.1".
    pub product_version: String,
    /// `BuildVersion`, e.g. "21F90".
    pub build_version: String,
    /// `DeviceClass`, e.g. "iPhone".
    pub device_class: String,
    pub serial_number: Option<String>,
}

/// Connection state of an iOS device through the Windows → WSL2 → libimobiledevice chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DeviceConnectionState {
    Disconnected,
    /// Seen by usbipd-win on the Windows host.
    UsbDetected,
    /// Attached to WSL2 via usbipd.
    AttachedToWsl,
    /// Visible to libimobiledevice but not yet trusted/paired.
    Unpaired,
    /// Paired and ready for install/syslog.
    Ready,
    Error,
}

/// Device status update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceStatus {
    pub udid: Option<String>,
    pub state: DeviceConnectionState,
    pub info: Option<DeviceInfo>,
    pub message: Option<String>,
}

/// usbipd-win link state of a USB device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UsbLinkState {
    NotShared,
    Shared,
    Attached,
    Detached,
}

/// USB link status (usbipd).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsbLinkStatus {
    /// usbipd bus id, e.g. "2-4".
    pub busid: String,
    /// "VID:PID", e.g. "05ac:12a8".
    pub vid_pid: String,
    pub description: String,
    pub state: UsbLinkState,
}

// ---------------------------------------------------------------------------
// Build / sign / deploy
// ---------------------------------------------------------------------------

/// Stage of the build → sign → deploy pipeline. See [`BuildStage::can_transition_to`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BuildStage {
    Queued,
    SyncingSources,
    ResolvingDependencies,
    Compiling,
    Linking,
    Archiving,
    Exporting,
    Signing,
    Deploying,
    Completed,
    Failed,
    Cancelled,
}

impl BuildStage {
    /// Linear order of non-terminal stages.
    pub const ORDER: [BuildStage; 9] = [
        BuildStage::Queued,
        BuildStage::SyncingSources,
        BuildStage::ResolvingDependencies,
        BuildStage::Compiling,
        BuildStage::Linking,
        BuildStage::Archiving,
        BuildStage::Exporting,
        BuildStage::Signing,
        BuildStage::Deploying,
    ];

    /// Whether this stage ends the pipeline.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            BuildStage::Completed | BuildStage::Failed | BuildStage::Cancelled
        )
    }

    fn rank(self) -> Option<usize> {
        Self::ORDER.iter().position(|s| *s == self)
    }

    /// State-machine rule: stages only move forward (skipping is allowed),
    /// any non-terminal stage may move to `Failed`/`Cancelled`/`Completed`,
    /// and terminal stages never transition.
    pub fn can_transition_to(self, next: BuildStage) -> bool {
        if self.is_terminal() {
            return false;
        }
        if next.is_terminal() {
            return true;
        }
        match (self.rank(), next.rank()) {
            (Some(a), Some(b)) => b >= a,
            _ => false,
        }
    }
}

/// Build progress update.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildProgress {
    pub build_id: String,
    pub stage: BuildStage,
    /// 0.0..=100.0 when known.
    pub percent: Option<f32>,
    pub message: String,
    pub timestamp: DateTime<Utc>,
}

/// Raw log line from a build/sign/deploy tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildLogLine {
    pub build_id: String,
    pub line: String,
    pub is_stderr: bool,
}

/// Code signing progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignProgress {
    pub stage: String,
    pub message: String,
}

/// IPA deploy progress.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployProgress {
    pub udid: String,
    pub message: String,
    pub percent: Option<f32>,
}

// ---------------------------------------------------------------------------
// Syslog & audio telemetry
// ---------------------------------------------------------------------------

/// Severity of a syslog entry (ordered from least to most severe).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LogLevel {
    Debug,
    Info,
    Notice,
    Warning,
    Error,
    Fault,
}

impl LogLevel {
    /// Parse an `idevicesyslog` level tag such as `Notice`, `<Error>`, `Warning`, `Critical`.
    pub fn from_tag(tag: &str) -> Option<Self> {
        let t = tag.trim().trim_start_matches('<').trim_end_matches('>');
        match t.to_ascii_lowercase().as_str() {
            "debug" => Some(Self::Debug),
            "info" => Some(Self::Info),
            "notice" | "default" => Some(Self::Notice),
            "warning" | "warn" => Some(Self::Warning),
            "error" | "err" => Some(Self::Error),
            "fault" | "critical" | "crit" | "alert" | "emergency" => Some(Self::Fault),
            _ => None,
        }
    }
}

/// A parsed device syslog line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyslogEntry {
    /// Monotonic sequence number assigned by the streamer.
    pub seq: u64,
    pub timestamp: DateTime<Utc>,
    pub device_name: String,
    pub process: String,
    /// Optional `(Subsystem)` part after the process name.
    pub subsystem: Option<String>,
    pub pid: Option<u32>,
    pub level: LogLevel,
    pub message: String,
}

/// A transient (onset / click) detection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransientEvent {
    pub label: String,
    pub magnitude_db: Option<f32>,
}

/// A named counter value emitted by the app's DSP code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioCounter {
    pub name: String,
    pub value: i64,
}

/// One structured audio/DSP telemetry frame for the live waveform view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioTelemetryFrame {
    pub seq: u64,
    pub timestamp: DateTime<Utc>,
    pub peak_db: Option<f32>,
    pub rms_db: Option<f32>,
    pub noise_floor_db: Option<f32>,
    pub threshold_db: Option<f32>,
    pub transient: Option<TransientEvent>,
    pub counter: Option<AudioCounter>,
    /// Process that emitted the metric.
    pub source: String,
}

// ---------------------------------------------------------------------------
// Mirror
// ---------------------------------------------------------------------------

/// Screen mirror session state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MirrorState {
    Idle,
    Connecting,
    Streaming,
    Error,
}

/// Screen mirror status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorStatus {
    pub state: MirrorState,
    pub fps: f32,
    pub width: u32,
    pub height: u32,
    pub latency_ms: Option<f32>,
    pub message: Option<String>,
}

/// Hardware buttons / device actions available in the mirror panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HardwareButton {
    Home,
    Lock,
    VolumeUp,
    VolumeDown,
    Rotate,
}

/// Touch gesture sent from the desktop canvas, in **device points**
/// (already scaled from canvas pixels by the UI).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum TouchGesture {
    Tap {
        x: f64,
        y: f64,
    },
    LongPress {
        x: f64,
        y: f64,
        duration_ms: u64,
    },
    Swipe {
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        duration_ms: u64,
    },
}

// ---------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------

/// Notification severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NotificationLevel {
    Info,
    Success,
    Warning,
    Error,
}

/// User-facing notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Notification {
    pub level: NotificationLevel,
    pub title: String,
    pub message: String,
}

mod helpers;
