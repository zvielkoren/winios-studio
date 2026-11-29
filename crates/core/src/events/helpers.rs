//! Constructors, conversions and `Display` / `FromStr` implementations for the
//! event schema types. Kept separate from the schema definitions so that
//! `events.rs` stays a readable mirror of `ui/src/types.ts`.

use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};

use super::*;
use crate::error::CoreError;

/// Clamp a percentage into `0.0..=100.0`, mapping NaN to `None`.
fn clamp_percent(percent: f32) -> Option<f32> {
    if percent.is_nan() {
        None
    } else {
        Some(percent.clamp(0.0, 100.0))
    }
}

impl AppEvent {
    /// Every serialized `type` tag, in declaration order.
    pub const KINDS: [&'static str; 14] = [
        "doctorCheck",
        "installProgress",
        "vmState",
        "vmTelemetry",
        "deviceStatus",
        "usbLink",
        "buildProgress",
        "buildLog",
        "signProgress",
        "deployProgress",
        "syslog",
        "audioTelemetry",
        "mirrorStatus",
        "notification",
    ];

    /// Build an [`AppEvent::Notification`] event.
    ///
    /// ```
    /// use winios_core::{AppEvent, NotificationLevel};
    /// let ev = AppEvent::notify(NotificationLevel::Success, "Build", "IPA ready");
    /// assert_eq!(ev.kind(), "notification");
    /// ```
    pub fn notify(
        level: NotificationLevel,
        title: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self::Notification(Notification::new(level, title, message))
    }

    /// The serialized `type` tag of this event (e.g. `"syslog"`), useful for
    /// routing and logging without serializing the payload.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::DoctorCheck(_) => "doctorCheck",
            Self::InstallProgress(_) => "installProgress",
            Self::VmState(_) => "vmState",
            Self::VmTelemetry(_) => "vmTelemetry",
            Self::DeviceStatus(_) => "deviceStatus",
            Self::UsbLink(_) => "usbLink",
            Self::BuildProgress(_) => "buildProgress",
            Self::BuildLog(_) => "buildLog",
            Self::SignProgress(_) => "signProgress",
            Self::DeployProgress(_) => "deployProgress",
            Self::Syslog(_) => "syslog",
            Self::AudioTelemetry(_) => "audioTelemetry",
            Self::MirrorStatus(_) => "mirrorStatus",
            Self::Notification(_) => "notification",
        }
    }

    /// Whether this is a high-rate event (syslog, audio, VM telemetry, build log
    /// lines) that UIs typically batch or sample rather than render one by one.
    pub fn is_high_rate(&self) -> bool {
        matches!(
            self,
            Self::Syslog(_) | Self::AudioTelemetry(_) | Self::VmTelemetry(_) | Self::BuildLog(_)
        )
    }
}

macro_rules! impl_from_payload {
    ($($payload:ty => $variant:ident),* $(,)?) => {
        $(
            impl From<$payload> for AppEvent {
                fn from(payload: $payload) -> Self {
                    AppEvent::$variant(payload)
                }
            }
        )*
    };
}

impl_from_payload! {
    DoctorCheck => DoctorCheck,
    InstallProgress => InstallProgress,
    VmState => VmState,
    VmTelemetry => VmTelemetry,
    DeviceStatus => DeviceStatus,
    UsbLinkStatus => UsbLink,
    BuildProgress => BuildProgress,
    BuildLogLine => BuildLog,
    SignProgress => SignProgress,
    DeployProgress => DeployProgress,
    SyslogEntry => Syslog,
    AudioTelemetryFrame => AudioTelemetry,
    MirrorStatus => MirrorStatus,
    Notification => Notification,
}

/// Implements `ALL`, `as_str`, `Display` and `FromStr` for a unit enum using its
/// serde (camelCase) names, so log messages and transition errors use exactly the
/// strings the UI sees.
macro_rules! impl_enum_names {
    ($ty:ident { $($variant:ident => $name:literal),* $(,)? }) => {
        impl $ty {
            /// All variants in declaration order.
            pub const ALL: &'static [$ty] = &[$($ty::$variant),*];

            /// The serialized (camelCase) name of this variant.
            pub fn as_str(self) -> &'static str {
                match self {
                    $($ty::$variant => $name),*
                }
            }
        }

        impl fmt::Display for $ty {
            /// Writes the serialized (camelCase) name.
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $ty {
            type Err = CoreError;

            /// Parses the serialized name case-insensitively; `-`, `_` and spaces
            /// are ignored (`"not-installed"`, `"NOT_INSTALLED"` and
            /// `"notInstalled"` are equivalent).
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                let wanted = normalize_name(s);
                $ty::ALL
                    .iter()
                    .copied()
                    .find(|v| v.as_str().eq_ignore_ascii_case(&wanted))
                    .ok_or_else(|| {
                        CoreError::parse(stringify!($ty), format!("unknown value `{s}`"))
                    })
            }
        }
    };
}

fn normalize_name(s: &str) -> String {
    s.trim()
        .chars()
        .filter(|c| !matches!(c, '-' | '_' | ' '))
        .collect()
}

impl_enum_names!(CheckStatus {
    Pass => "pass",
    Warn => "warn",
    Fail => "fail",
    Skipped => "skipped",
});

impl_enum_names!(VmPhase {
    NotInstalled => "notInstalled",
    Downloading => "downloading",
    Stopped => "stopped",
    Starting => "starting",
    Booting => "booting",
    Running => "running",
    Stopping => "stopping",
    Error => "error",
});

impl_enum_names!(DeviceConnectionState {
    Disconnected => "disconnected",
    UsbDetected => "usbDetected",
    AttachedToWsl => "attachedToWsl",
    Unpaired => "unpaired",
    Ready => "ready",
    Error => "error",
});

impl_enum_names!(UsbLinkState {
    NotShared => "notShared",
    Shared => "shared",
    Attached => "attached",
    Detached => "detached",
});

impl_enum_names!(BuildStage {
    Queued => "queued",
    SyncingSources => "syncingSources",
    ResolvingDependencies => "resolvingDependencies",
    Compiling => "compiling",
    Linking => "linking",
    Archiving => "archiving",
    Exporting => "exporting",
    Signing => "signing",
    Deploying => "deploying",
    Completed => "completed",
    Failed => "failed",
    Cancelled => "cancelled",
});

impl_enum_names!(MirrorState {
    Idle => "idle",
    Connecting => "connecting",
    Streaming => "streaming",
    Error => "error",
});

impl_enum_names!(HardwareButton {
    Home => "home",
    Lock => "lock",
    VolumeUp => "volumeUp",
    VolumeDown => "volumeDown",
    Rotate => "rotate",
});

impl_enum_names!(NotificationLevel {
    Info => "info",
    Success => "success",
    Warning => "warning",
    Error => "error",
});

// ---------------------------------------------------------------------------
// Doctor / install
// ---------------------------------------------------------------------------

impl CheckStatus {
    /// `true` for [`CheckStatus::Pass`] and [`CheckStatus::Warn`]: the checked
    /// component is usable.
    pub fn is_ok(self) -> bool {
        matches!(self, Self::Pass | Self::Warn)
    }
}

impl DoctorCheck {
    fn with_status(
        status: CheckStatus,
        id: impl Into<String>,
        name: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            status,
            detail: detail.into(),
            fix_hint: None,
            auto_fixable: false,
        }
    }

    /// A passing check.
    ///
    /// ```
    /// use winios_core::{CheckStatus, DoctorCheck};
    /// let c = DoctorCheck::fail("wsl2", "WSL 2", "wsl.exe not found")
    ///     .with_fix_hint("Run `wsl --install`")
    ///     .with_auto_fixable(true);
    /// assert_eq!(c.status, CheckStatus::Fail);
    /// assert!(c.auto_fixable);
    /// ```
    pub fn pass(id: impl Into<String>, name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::with_status(CheckStatus::Pass, id, name, detail)
    }

    /// A check that passed with a warning.
    pub fn warn(id: impl Into<String>, name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::with_status(CheckStatus::Warn, id, name, detail)
    }

    /// A failing check.
    pub fn fail(id: impl Into<String>, name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::with_status(CheckStatus::Fail, id, name, detail)
    }

    /// A check that was not run (e.g. because a prerequisite failed).
    pub fn skipped(
        id: impl Into<String>,
        name: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self::with_status(CheckStatus::Skipped, id, name, detail)
    }

    /// Attach a manual fix hint.
    pub fn with_fix_hint(mut self, hint: impl Into<String>) -> Self {
        self.fix_hint = Some(hint.into());
        self
    }

    /// Mark whether `winios setup` can fix this automatically.
    pub fn with_auto_fixable(mut self, auto_fixable: bool) -> Self {
        self.auto_fixable = auto_fixable;
        self
    }
}

impl InstallProgress {
    /// An in-progress installer step without a percentage.
    pub fn new(component: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            component: component.into(),
            message: message.into(),
            percent: None,
            done: false,
        }
    }

    /// A finished installer step (`percent = 100`, `done = true`).
    pub fn finished(component: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            component: component.into(),
            message: message.into(),
            percent: Some(100.0),
            done: true,
        }
    }

    /// Set the percentage (clamped to `0..=100`; NaN clears it).
    pub fn with_percent(mut self, percent: f32) -> Self {
        self.percent = clamp_percent(percent);
        self
    }
}

// ---------------------------------------------------------------------------
// VM / device
// ---------------------------------------------------------------------------

impl VmState {
    /// VM state without a message.
    pub fn new(phase: VmPhase) -> Self {
        Self {
            phase,
            message: None,
        }
    }

    /// Attach a human readable message.
    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }
}

impl VmTelemetry {
    /// Memory usage in percent of the limit (`None` when the limit is unknown / 0).
    pub fn mem_percent(&self) -> Option<f64> {
        if self.mem_limit_bytes == 0 {
            None
        } else {
            Some(self.mem_used_bytes as f64 * 100.0 / self.mem_limit_bytes as f64)
        }
    }
}

impl DeviceStatus {
    /// Status update for `state` without device details.
    pub fn new(state: DeviceConnectionState) -> Self {
        Self {
            udid: None,
            state,
            info: None,
            message: None,
        }
    }

    /// Set the UDID.
    pub fn with_udid(mut self, udid: impl Into<String>) -> Self {
        self.udid = Some(udid.into());
        self
    }

    /// Attach static device info (also fills `udid` when it is unset).
    pub fn with_info(mut self, info: DeviceInfo) -> Self {
        if self.udid.is_none() && !info.udid.is_empty() {
            self.udid = Some(info.udid.clone());
        }
        self.info = Some(info);
        self
    }

    /// Attach a human readable message.
    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }
}

// ---------------------------------------------------------------------------
// Build / sign / deploy
// ---------------------------------------------------------------------------

impl BuildProgress {
    /// Progress update timestamped now, without a percentage.
    pub fn new(build_id: impl Into<String>, stage: BuildStage, message: impl Into<String>) -> Self {
        Self {
            build_id: build_id.into(),
            stage,
            percent: None,
            message: message.into(),
            timestamp: Utc::now(),
        }
    }

    /// Set the percentage (clamped to `0..=100`; NaN clears it).
    pub fn with_percent(mut self, percent: f32) -> Self {
        self.percent = clamp_percent(percent);
        self
    }

    /// Override the timestamp (useful for deterministic tests).
    pub fn at(mut self, timestamp: DateTime<Utc>) -> Self {
        self.timestamp = timestamp;
        self
    }
}

impl BuildLogLine {
    /// A stdout log line.
    pub fn stdout(build_id: impl Into<String>, line: impl Into<String>) -> Self {
        Self {
            build_id: build_id.into(),
            line: line.into(),
            is_stderr: false,
        }
    }

    /// A stderr log line.
    pub fn stderr(build_id: impl Into<String>, line: impl Into<String>) -> Self {
        Self {
            build_id: build_id.into(),
            line: line.into(),
            is_stderr: true,
        }
    }
}

impl SignProgress {
    /// Signing progress for `stage`.
    pub fn new(stage: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            stage: stage.into(),
            message: message.into(),
        }
    }
}

impl DeployProgress {
    /// Deploy progress without a percentage.
    pub fn new(udid: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            udid: udid.into(),
            message: message.into(),
            percent: None,
        }
    }

    /// Set the percentage (clamped to `0..=100`; NaN clears it).
    pub fn with_percent(mut self, percent: f32) -> Self {
        self.percent = clamp_percent(percent);
        self
    }
}

// ---------------------------------------------------------------------------
// Syslog / audio
// ---------------------------------------------------------------------------

impl LogLevel {
    /// All levels from least to most severe.
    pub const ALL: [LogLevel; 6] = [
        LogLevel::Debug,
        LogLevel::Info,
        LogLevel::Notice,
        LogLevel::Warning,
        LogLevel::Error,
        LogLevel::Fault,
    ];

    /// The serialized (camelCase) name, e.g. `"notice"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Notice => "notice",
            Self::Warning => "warning",
            Self::Error => "error",
            Self::Fault => "fault",
        }
    }

    /// The `idevicesyslog`-style tag, e.g. `"Notice"` (rendered as `<Notice>`).
    pub fn tag(self) -> &'static str {
        match self {
            Self::Debug => "Debug",
            Self::Info => "Info",
            Self::Notice => "Notice",
            Self::Warning => "Warning",
            Self::Error => "Error",
            Self::Fault => "Fault",
        }
    }
}

impl fmt::Display for LogLevel {
    /// Writes the `idevicesyslog` tag (`Notice`, `Error`, ...). Use
    /// [`LogLevel::as_str`] for the serialized name.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.tag())
    }
}

impl FromStr for LogLevel {
    type Err = CoreError;

    /// Accepts serialized names, `idevicesyslog` tags (with or without `<>`) and
    /// common aliases (`warn`, `err`, `critical`, `default`, ...), case-insensitively.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_tag(s)
            .ok_or_else(|| CoreError::parse("log level", format!("unknown level `{s}`")))
    }
}

impl fmt::Display for SyslogEntry {
    /// `2026-11-28 10:00:00.000 iPhone Runner(CoreAudio)[412] <Notice>: message`
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {} {}",
            self.timestamp.format("%Y-%m-%d %H:%M:%S%.3f"),
            self.device_name,
            self.process
        )?;
        if let Some(sub) = &self.subsystem {
            write!(f, "({sub})")?;
        }
        if let Some(pid) = self.pid {
            write!(f, "[{pid}]")?;
        }
        write!(f, " <{}>: {}", self.level, self.message)
    }
}

impl AudioTelemetryFrame {
    /// Empty frame (every metric `None`) timestamped now.
    pub fn new(seq: u64, source: impl Into<String>) -> Self {
        Self {
            seq,
            timestamp: Utc::now(),
            peak_db: None,
            rms_db: None,
            noise_floor_db: None,
            threshold_db: None,
            transient: None,
            counter: None,
            source: source.into(),
        }
    }

    /// Whether the frame carries no metric at all.
    pub fn is_empty(&self) -> bool {
        self.peak_db.is_none()
            && self.rms_db.is_none()
            && self.noise_floor_db.is_none()
            && self.threshold_db.is_none()
            && self.transient.is_none()
            && self.counter.is_none()
    }
}

// ---------------------------------------------------------------------------
// Mirror
// ---------------------------------------------------------------------------

impl MirrorStatus {
    /// Idle mirror (no session, zeroed metrics).
    pub fn idle() -> Self {
        Self {
            state: MirrorState::Idle,
            fps: 0.0,
            width: 0,
            height: 0,
            latency_ms: None,
            message: None,
        }
    }

    /// Status in `state` with zeroed metrics.
    pub fn new(state: MirrorState) -> Self {
        Self {
            state,
            ..Self::idle()
        }
    }

    /// Attach a human readable message.
    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }
}

impl Default for MirrorStatus {
    fn default() -> Self {
        Self::idle()
    }
}

impl TouchGesture {
    /// Scale every coordinate by `factor` (durations are unchanged), e.g. to
    /// convert canvas pixels into device points.
    pub fn scaled(self, factor: f64) -> Self {
        match self {
            Self::Tap { x, y } => Self::Tap {
                x: x * factor,
                y: y * factor,
            },
            Self::LongPress { x, y, duration_ms } => Self::LongPress {
                x: x * factor,
                y: y * factor,
                duration_ms,
            },
            Self::Swipe {
                from_x,
                from_y,
                to_x,
                to_y,
                duration_ms,
            } => Self::Swipe {
                from_x: from_x * factor,
                from_y: from_y * factor,
                to_x: to_x * factor,
                to_y: to_y * factor,
                duration_ms,
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------

impl Notification {
    /// Notification with an explicit level.
    pub fn new(
        level: NotificationLevel,
        title: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            level,
            title: title.into(),
            message: message.into(),
        }
    }

    /// Informational notification.
    pub fn info(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(NotificationLevel::Info, title, message)
    }

    /// Success notification.
    pub fn success(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(NotificationLevel::Success, title, message)
    }

    /// Warning notification.
    pub fn warning(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(NotificationLevel::Warning, title, message)
    }

    /// Error notification.
    pub fn error(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(NotificationLevel::Error, title, message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enum_names_match_serde() {
        fn check<T: serde::Serialize + fmt::Display + FromStr + PartialEq + fmt::Debug + Copy>(
            all: &[T],
        ) where
            <T as FromStr>::Err: fmt::Debug,
        {
            for v in all {
                let json = serde_json::to_string(v).unwrap();
                assert_eq!(json, format!("\"{v}\""));
                assert_eq!(v.to_string().parse::<T>().unwrap(), *v);
            }
        }
        check(CheckStatus::ALL);
        check(VmPhase::ALL);
        check(DeviceConnectionState::ALL);
        check(UsbLinkState::ALL);
        check(BuildStage::ALL);
        check(MirrorState::ALL);
        check(HardwareButton::ALL);
        check(NotificationLevel::ALL);
        assert_eq!(BuildStage::ALL.len(), 12);
    }

    #[test]
    fn enum_from_str_is_lenient() {
        assert_eq!(
            "not-installed".parse::<VmPhase>().unwrap(),
            VmPhase::NotInstalled
        );
        assert_eq!(
            "NOT_INSTALLED".parse::<VmPhase>().unwrap(),
            VmPhase::NotInstalled
        );
        assert_eq!(
            " Volume Up ".parse::<HardwareButton>().unwrap(),
            HardwareButton::VolumeUp
        );
        assert!("bogus".parse::<VmPhase>().is_err());
    }

    #[test]
    fn log_level_display_and_parse() {
        for l in LogLevel::ALL {
            assert_eq!(l.to_string().parse::<LogLevel>().unwrap(), l);
            assert_eq!(l.as_str().parse::<LogLevel>().unwrap(), l);
            assert_eq!(
                serde_json::to_string(&l).unwrap(),
                format!("\"{}\"", l.as_str())
            );
        }
        assert_eq!(LogLevel::Warning.to_string(), "Warning");
        assert_eq!("<Critical>".parse::<LogLevel>().unwrap(), LogLevel::Fault);
        assert_eq!("default".parse::<LogLevel>().unwrap(), LogLevel::Notice);
        assert!("loud".parse::<LogLevel>().is_err());
        assert!(LogLevel::Debug < LogLevel::Fault);
    }

    #[test]
    fn syslog_display() {
        let ts = DateTime::parse_from_rfc3339("2026-11-28T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut e = SyslogEntry {
            seq: 1,
            timestamp: ts,
            device_name: "iPhone".into(),
            process: "Runner".into(),
            subsystem: Some("CoreAudio".into()),
            pid: Some(412),
            level: LogLevel::Notice,
            message: "Peak (dB): -12.4".into(),
        };
        assert_eq!(
            e.to_string(),
            "2026-11-28 10:00:00.000 iPhone Runner(CoreAudio)[412] <Notice>: Peak (dB): -12.4"
        );
        e.subsystem = None;
        e.pid = None;
        e.level = LogLevel::Error;
        assert_eq!(
            e.to_string(),
            "2026-11-28 10:00:00.000 iPhone Runner <Error>: Peak (dB): -12.4"
        );
    }

    #[test]
    fn constructors() {
        let c = DoctorCheck::warn("docker", "Docker", "old")
            .with_fix_hint("upgrade")
            .with_auto_fixable(true);
        assert_eq!(c.status, CheckStatus::Warn);
        assert_eq!(c.fix_hint.as_deref(), Some("upgrade"));
        assert!(c.auto_fixable && c.status.is_ok());
        assert!(!CheckStatus::Fail.is_ok());

        let p = BuildProgress::new("b1", BuildStage::Compiling, "cc").with_percent(140.0);
        assert_eq!(p.percent, Some(100.0));
        assert_eq!(p.with_percent(f32::NAN).percent, None);
        assert_eq!(
            InstallProgress::new("x", "y").with_percent(-3.0).percent,
            Some(0.0)
        );
        assert!(InstallProgress::finished("x", "y").done);

        let ev: AppEvent = Notification::error("t", "m").into();
        assert_eq!(ev, AppEvent::notify(NotificationLevel::Error, "t", "m"));

        let info = DeviceInfo {
            udid: "abc".into(),
            ..DeviceInfo::default()
        };
        let s = DeviceStatus::new(DeviceConnectionState::Ready).with_info(info);
        assert_eq!(s.udid.as_deref(), Some("abc"));

        assert!(AudioTelemetryFrame::new(0, "Runner").is_empty());
        assert_eq!(MirrorStatus::default().state, MirrorState::Idle);
        assert_eq!(
            TouchGesture::Tap { x: 2.0, y: 4.0 }.scaled(0.5),
            TouchGesture::Tap { x: 1.0, y: 2.0 }
        );
    }

    #[test]
    fn kind_matches_serialized_tag() {
        let ev = AppEvent::VmState(VmState::new(VmPhase::Running));
        let v = serde_json::to_value(&ev).unwrap();
        assert_eq!(v["type"], ev.kind());
        assert!(AppEvent::KINDS.contains(&ev.kind()));
    }
}
