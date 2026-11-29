//! Shared application state managed by Tauri (`app.manage(AppState)`).
//!
//! Engines are cheap-to-clone facades; they live behind a `RwLock` so
//! `save_config` can rebuild them atomically. Command handlers clone the engine
//! they need (`state.vm()`) and never hold a lock across an `.await`.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError, RwLock};
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use winios_build_pipeline::BuildPipeline;
use winios_core::{
    paths, AppConfig, ConfigManager, EventBus, Notification, NotificationLevel, SharedRunner,
    SyslogEntry, TokioCommandRunner,
};
use winios_mirror_engine::MirrorEngine;
use winios_signer::Signer;
use winios_telemetry::{SyslogHandle, SyslogStreamer};
use winios_usb_bridge::UsbBridge;
use winios_vm_engine::VmEngine;

/// Lowest threshold the graph can display.
pub const THRESHOLD_MIN_DB: f32 = -90.0;
/// Highest threshold the graph can display.
pub const THRESHOLD_MAX_DB: f32 = 0.0;
/// VM telemetry sampling interval.
pub const VM_TELEMETRY_INTERVAL: Duration = Duration::from_secs(2);
/// Lower bound for the USB watcher poll interval.
pub const MIN_USB_POLL: Duration = Duration::from_millis(250);

/// Lock a mutex, recovering the data if a previous holder panicked.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// All library engines, built from one config snapshot.
#[derive(Debug, Clone)]
pub struct Engines {
    /// Docker-OSX lifecycle.
    pub vm: VmEngine,
    /// Remote build pipeline.
    pub build: BuildPipeline,
    /// Code signer.
    pub signer: Signer,
    /// usbipd-win + libimobiledevice.
    pub usb: UsbBridge,
    /// idevicesyslog streamer.
    pub syslog: SyslogStreamer,
    /// Screen mirror + WebDriverAgent.
    pub mirror: MirrorEngine,
}

impl Engines {
    /// Construct every engine from `cfg`.
    pub fn build(runner: &SharedRunner, bus: &EventBus, cfg: &AppConfig) -> Self {
        Self {
            vm: VmEngine::new(runner.clone(), cfg.vm.clone(), bus.clone()),
            build: BuildPipeline::new(
                runner.clone(),
                cfg.build.clone(),
                cfg.vm.clone(),
                bus.clone(),
            ),
            signer: Signer::new(
                runner.clone(),
                cfg.signing.clone(),
                cfg.vm.clone(),
                bus.clone(),
            ),
            usb: UsbBridge::new(
                runner.clone(),
                cfg.usb.clone(),
                cfg.general.clone(),
                bus.clone(),
            ),
            syslog: SyslogStreamer::new(runner.clone(), cfg.telemetry.clone(), bus.clone()),
            mirror: MirrorEngine::new(runner.clone(), cfg.mirror.clone(), bus.clone()),
        }
    }
}

/// Bounded buffer of recent syslog entries (feeds `export_logs` when the UI
/// does not send its own selection).
#[derive(Debug)]
pub struct LogBuffer {
    inner: Mutex<VecDeque<SyslogEntry>>,
    capacity: AtomicU32,
}

impl LogBuffer {
    /// New buffer holding at most `capacity` entries.
    pub fn new(capacity: usize) -> Self {
        let cap = clamp_capacity(capacity);
        Self {
            inner: Mutex::new(VecDeque::with_capacity(cap.min(4096) as usize)),
            capacity: AtomicU32::new(cap),
        }
    }

    /// Change the capacity, dropping the oldest entries if needed.
    pub fn set_capacity(&self, capacity: usize) {
        let cap = clamp_capacity(capacity);
        self.capacity.store(cap, Ordering::Relaxed);
        let mut q = lock(&self.inner);
        while q.len() > cap as usize {
            q.pop_front();
        }
    }

    /// Append one entry.
    pub fn push(&self, entry: SyslogEntry) {
        let cap = self.capacity.load(Ordering::Relaxed) as usize;
        let mut q = lock(&self.inner);
        while q.len() >= cap {
            q.pop_front();
        }
        q.push_back(entry);
    }

    /// Copy of all entries (oldest first).
    pub fn snapshot(&self) -> Vec<SyslogEntry> {
        lock(&self.inner).iter().cloned().collect()
    }

    /// Number of buffered entries.
    pub fn len(&self) -> usize {
        lock(&self.inner).len()
    }

    /// Whether the buffer is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Remove every entry.
    pub fn clear(&self) {
        lock(&self.inner).clear();
    }
}

fn clamp_capacity(capacity: usize) -> u32 {
    u32::try_from(capacity.clamp(1, 1_000_000)).unwrap_or(1_000_000)
}

/// Clamp and round a threshold to 0.1 dB. Returns `None` for NaN/∞.
pub fn sanitize_threshold(db: f32) -> Option<f32> {
    if !db.is_finite() {
        return None;
    }
    let clamped = db.clamp(THRESHOLD_MIN_DB, THRESHOLD_MAX_DB);
    Some((clamped * 10.0).round() / 10.0)
}

/// Background pollers (VM telemetry, USB watcher) tied to one engine set.
#[derive(Debug, Default)]
struct Background {
    cancel: Option<CancellationToken>,
    tasks: Vec<JoinHandle<()>>,
}

/// Root state shared by every command.
#[derive(Debug)]
pub struct AppState {
    /// Persistent configuration.
    pub config: ConfigManager,
    /// Process runner shared by every engine.
    pub runner: SharedRunner,
    /// Event bus forwarded to the webview.
    pub bus: EventBus,
    engines: RwLock<Engines>,
    /// Active `idevicesyslog` stream, if any.
    pub syslog_handle: Mutex<Option<SyslogHandle>>,
    /// Forwarding task of the active mirror session (cancel to stop forwarding).
    pub mirror_forward: Mutex<Option<CancellationToken>>,
    /// Current audio threshold in dB (`f32` bits).
    threshold_db: AtomicU32,
    /// Recent syslog entries.
    pub log_buffer: LogBuffer,
    /// Serializes builds (`build_app`, `full_rebuild_and_deploy`).
    pub build_lock: tokio::sync::Mutex<()>,
    /// Fired on application exit; parent of every background token.
    pub shutdown: CancellationToken,
    background: Mutex<Background>,
    /// Notifications produced before the webview was listening (e.g. config recovery).
    pub startup_notices: Mutex<Vec<Notification>>,
}

impl AppState {
    /// Build the state from an already-loaded config manager.
    pub fn new(config: ConfigManager, runner: SharedRunner, bus: EventBus) -> Self {
        let cfg = config.get();
        let engines = Engines::build(&runner, &bus, &cfg);
        let threshold = sanitize_threshold(cfg.telemetry.default_threshold_db).unwrap_or(-30.0);
        Self {
            log_buffer: LogBuffer::new(cfg.telemetry.max_buffered_entries),
            config,
            runner,
            bus,
            engines: RwLock::new(engines),
            syslog_handle: Mutex::new(None),
            mirror_forward: Mutex::new(None),
            threshold_db: AtomicU32::new(threshold.to_bits()),
            build_lock: tokio::sync::Mutex::new(()),
            shutdown: CancellationToken::new(),
            background: Mutex::new(Background::default()),
            startup_notices: Mutex::new(Vec::new()),
        }
    }

    /// Load `%APPDATA%\WinIOS-Studio\config.toml` (recovering from a corrupt
    /// file by moving it aside) and build the production state.
    pub fn initialize() -> anyhow::Result<Self> {
        let path = paths::config_file()?;
        let mut notices = Vec::new();
        let config = match ConfigManager::load_from(&path) {
            Ok(c) => c,
            Err(err) => {
                let backup = invalid_backup_path(&path);
                tracing::error!(%err, ?backup, "config is invalid; moving it aside and using defaults");
                std::fs::rename(&path, &backup)?;
                notices.push(Notification {
                    level: NotificationLevel::Warning,
                    title: "Configuration reset".into(),
                    message: format!(
                        "config.toml could not be read ({err}). It was moved to {} and defaults are in use.",
                        backup.display()
                    ),
                });
                ConfigManager::load_from(&path)?
            }
        };
        let cfg = config.get();
        let bin_dir = match cfg.general.bin_dir.clone() {
            Some(dir) => dir,
            None => paths::bin_dir()?,
        };
        let runner = TokioCommandRunner::with_extra_paths(vec![bin_dir]).shared();
        let state = Self::new(config, runner, EventBus::default());
        lock(&state.startup_notices).extend(notices);
        Ok(state)
    }

    /// Snapshot of all engines.
    pub fn engines(&self) -> Engines {
        match self.engines.read() {
            Ok(g) => g.clone(),
            Err(p) => p.into_inner().clone(),
        }
    }

    /// VM engine.
    pub fn vm(&self) -> VmEngine {
        self.engines().vm
    }

    /// Build pipeline.
    pub fn build(&self) -> BuildPipeline {
        self.engines().build
    }

    /// Signer.
    pub fn signer(&self) -> Signer {
        self.engines().signer
    }

    /// USB bridge.
    pub fn usb(&self) -> UsbBridge {
        self.engines().usb
    }

    /// Syslog streamer.
    pub fn syslog(&self) -> SyslogStreamer {
        self.engines().syslog
    }

    /// Mirror engine.
    pub fn mirror(&self) -> MirrorEngine {
        self.engines().mirror
    }

    /// Rebuild every engine from `cfg`; returns the previous set.
    pub fn rebuild_engines(&self, cfg: &AppConfig) -> Engines {
        let fresh = Engines::build(&self.runner, &self.bus, cfg);
        self.log_buffer
            .set_capacity(cfg.telemetry.max_buffered_entries);
        let mut g = match self.engines.write() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        std::mem::replace(&mut *g, fresh)
    }

    /// Current threshold (dB).
    pub fn threshold_db(&self) -> f32 {
        f32::from_bits(self.threshold_db.load(Ordering::Relaxed))
    }

    /// Store a (sanitized) threshold and return it.
    pub fn set_threshold_db(&self, db: f32) -> Option<f32> {
        let v = sanitize_threshold(db)?;
        self.threshold_db.store(v.to_bits(), Ordering::Relaxed);
        Some(v)
    }

    /// (Re)start the VM telemetry poller and USB watcher for the current
    /// engines. Must be called from within the Tokio runtime.
    pub fn restart_background(&self) {
        let engines = self.engines();
        let cfg = self.config.get();
        let token = self.shutdown.child_token();
        let usb_interval = Duration::from_millis(cfg.usb.poll_interval_ms).max(MIN_USB_POLL);
        let tasks = vec![
            engines
                .vm
                .spawn_telemetry_poller(VM_TELEMETRY_INTERVAL, token.clone()),
            engines.usb.spawn_watcher(usb_interval, token.clone()),
        ];
        let previous = {
            let mut bg = lock(&self.background);
            let prev_cancel = bg.cancel.replace(token);
            let prev_tasks = std::mem::replace(&mut bg.tasks, tasks);
            (prev_cancel, prev_tasks)
        };
        if let Some(cancel) = previous.0 {
            cancel.cancel();
        }
        drop(previous.1);
        tracing::debug!(?usb_interval, "background pollers started");
    }

    /// Stop background pollers, the syslog stream and mirror forwarding.
    pub fn shutdown_now(&self) {
        self.shutdown.cancel();
        if let Some(h) = lock(&self.syslog_handle).take() {
            h.stop();
        }
        if let Some(t) = lock(&self.mirror_forward).take() {
            t.cancel();
        }
        let tasks = std::mem::take(&mut lock(&self.background).tasks);
        for t in tasks {
            t.abort();
        }
    }
}

/// `config.toml` → `config.invalid-<unix seconds>.toml`.
fn invalid_backup_path(path: &std::path::Path) -> PathBuf {
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    path.with_file_name(format!("config.invalid-{stamp}.toml"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use winios_core::LogLevel;

    fn entry(seq: u64) -> SyslogEntry {
        SyslogEntry {
            seq,
            timestamp: chrono::Utc::now(),
            device_name: "iPhone".into(),
            process: "Runner".into(),
            subsystem: None,
            pid: Some(1),
            level: LogLevel::Notice,
            message: format!("m{seq}"),
        }
    }

    #[test]
    fn threshold_is_clamped_rounded_and_rejects_nan() {
        assert_eq!(sanitize_threshold(-30.04), Some(-30.0));
        assert_eq!(sanitize_threshold(12.0), Some(0.0));
        assert_eq!(sanitize_threshold(-200.0), Some(-90.0));
        assert_eq!(sanitize_threshold(f32::NAN), None);
        assert_eq!(sanitize_threshold(f32::INFINITY), None);
    }

    #[test]
    fn log_buffer_is_bounded() {
        let b = LogBuffer::new(3);
        for i in 0..5 {
            b.push(entry(i));
        }
        let seqs: Vec<u64> = b.snapshot().iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![2, 3, 4]);
        b.set_capacity(1);
        assert_eq!(b.len(), 1);
        assert_eq!(b.snapshot()[0].seq, 4);
        b.clear();
        assert!(b.is_empty());
    }

    #[test]
    fn state_builds_from_config_and_rebuilds_engines() {
        let dir = tempfile::tempdir().unwrap();
        let config = ConfigManager::load_from(dir.path().join("config.toml")).unwrap();
        let runner = winios_core::process::mock::MockCommandRunner::new().shared();
        let state = AppState::new(config, runner, EventBus::default());
        assert_eq!(state.threshold_db(), -30.0);
        assert_eq!(state.set_threshold_db(-12.34), Some(-12.3));
        assert_eq!(state.threshold_db(), -12.3);

        let mut cfg = state.config.get();
        cfg.vm.container_name = "other".into();
        cfg.telemetry.max_buffered_entries = 2;
        let old = state.rebuild_engines(&cfg);
        assert_eq!(old.vm.config().container_name, "winios-macos");
        assert_eq!(state.vm().config().container_name, "other");
        for i in 0..4 {
            state.log_buffer.push(entry(i));
        }
        assert_eq!(state.log_buffer.len(), 2);
    }

    #[tokio::test]
    async fn background_tasks_restart_and_shut_down() {
        let dir = tempfile::tempdir().unwrap();
        let config = ConfigManager::load_from(dir.path().join("config.toml")).unwrap();
        let runner = winios_core::process::mock::MockCommandRunner::new().shared();
        let state = AppState::new(config, runner, EventBus::default());
        state.restart_background();
        state.restart_background();
        state.shutdown_now();
        assert!(state.shutdown.is_cancelled());
    }
}
