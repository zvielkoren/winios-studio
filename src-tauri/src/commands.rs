//! `#[tauri::command]` handlers. Every handler returns
//! `Result<T, CommandError>`; library `NotImplemented` / failures surface in the
//! UI as toasts — nothing here panics.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tauri::State;
use winios_bootstrap::{Doctor, InstallOutcome, Installer};
use winios_build_pipeline::{BuildArtifact, BuildRequest};
use winios_core::{
    paths, AppConfig, AppEvent, BuildProgress, BuildStage, DeviceInfo, DoctorCheck, EventBus,
    HardwareButton, MirrorStatus, Notification, NotificationLevel, SigningMode, SyslogEntry,
    TouchGesture, VmPhase, VmState,
};
use winios_mirror_engine::MirrorError;
use winios_telemetry::LogFilter;
use winios_usb_bridge::UsbipdDevice;
use winios_vm_engine::SetupOptions;

use crate::error::{CommandError, CommandResult};
use crate::export::{self, ExportFormat};
use crate::mirror::{forward_frames, MirrorFramePayload};
use crate::state::{lock, AppState};

/// How long to wait for a stopped syslog task to exit.
const SYSLOG_JOIN_TIMEOUT: Duration = Duration::from_secs(3);

// ---------------------------------------------------------------------------
// Payload types
// ---------------------------------------------------------------------------

/// Runtime snapshot for the UI's initial render.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeStatus {
    /// App version.
    pub version: String,
    /// Path of `config.toml`.
    pub config_path: PathBuf,
    /// Current audio threshold.
    pub threshold_db: f32,
    /// Whether an `idevicesyslog` stream is active.
    pub syslog_running: bool,
    /// Mirror engine status.
    pub mirror: MirrorStatus,
    /// Number of syslog entries buffered for export.
    pub buffered_log_entries: usize,
}

/// Options for `run_setup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SetupRequest {
    /// Install missing auto-fixable dependencies.
    pub install_dependencies: bool,
    /// Pull Docker-OSX and fetch the macOS recovery image.
    pub setup_vm: bool,
    /// Re-download the recovery image even if cached.
    pub force_redownload: bool,
}

impl Default for SetupRequest {
    fn default() -> Self {
        Self {
            install_dependencies: true,
            setup_vm: false,
            force_redownload: false,
        }
    }
}

/// Result of `run_setup`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupReport {
    /// Doctor checks after setup.
    pub checks: Vec<DoctorCheck>,
    /// Per-component install outcomes.
    pub outcomes: Vec<InstallOutcome>,
    /// Whether the VM setup step ran successfully.
    pub vm_setup: bool,
    /// A reboot / re-login is needed.
    pub reboot_required: bool,
}

/// Result of `list_devices`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceList {
    /// `usbipd list` rows.
    pub usb: Vec<UsbipdDevice>,
    /// libimobiledevice devices.
    pub ios: Vec<DeviceInfo>,
    /// Partial failures (e.g. usbipd missing while libimobiledevice works).
    pub warnings: Vec<String>,
}

/// Result of `full_rebuild_and_deploy`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployReport {
    /// Build id (correlates `buildProgress` events).
    pub build_id: String,
    /// Installed IPA.
    pub ipa_path: PathBuf,
    /// Whether the IPA was re-signed.
    pub signed: bool,
    /// Bundle identifier, when known.
    pub bundle_id: Option<String>,
    /// Target device (None = first device).
    pub udid: Option<String>,
    /// Whether the app was launched after install.
    pub launched: bool,
    /// Total wall-clock duration.
    pub duration_ms: u64,
}

/// Result of `export_logs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportSummary {
    /// Written file.
    pub path: PathBuf,
    /// Number of entries written.
    pub count: usize,
    /// File size in bytes.
    pub bytes: usize,
}

/// Device screen size in points.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ScreenSize {
    /// Width in points.
    pub width: f64,
    /// Height in points.
    pub height: f64,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn bin_dir(cfg: &AppConfig) -> CommandResult<PathBuf> {
    match &cfg.general.bin_dir {
        Some(dir) => Ok(dir.clone()),
        None => Ok(paths::bin_dir()?),
    }
}

/// Publish a pipeline stage on the bus (used for the sign/deploy steps that
/// `src-tauri` orchestrates on top of the build pipeline).
pub fn publish_stage(
    bus: &EventBus,
    build_id: &str,
    stage: BuildStage,
    percent: Option<f32>,
    message: impl Into<String>,
) {
    bus.publish(AppEvent::BuildProgress(BuildProgress {
        build_id: build_id.to_string(),
        stage,
        percent,
        message: message.into(),
        timestamp: chrono::Utc::now(),
    }));
}

fn notify(bus: &EventBus, level: NotificationLevel, title: &str, message: impl Into<String>) {
    bus.publish(AppEvent::Notification(Notification {
        level,
        title: title.to_string(),
        message: message.into(),
    }));
}

/// Validate an `.ipa` path supplied by the UI.
pub fn validate_ipa_path(path: &Path) -> CommandResult<()> {
    let is_ipa = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("ipa"));
    if !is_ipa {
        return Err(CommandError::invalid_argument(format!(
            "{} is not an .ipa file",
            path.display()
        )));
    }
    Ok(())
}

fn elapsed_ms(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

/// Current configuration.
#[tauri::command]
pub async fn get_config(state: State<'_, AppState>) -> CommandResult<AppConfig> {
    Ok(state.config.get())
}

/// Persist `config`, rebuild every engine and restart background pollers.
#[tauri::command]
pub async fn save_config(
    state: State<'_, AppState>,
    config: AppConfig,
) -> CommandResult<AppConfig> {
    let manager = state.config.clone();
    let to_save = config.clone();
    tokio::task::spawn_blocking(move || manager.set(to_save)).await??;

    // A running mirror session belongs to the old engine: stop it first.
    let mirror_running = lock(&state.mirror_forward).take();
    let previous = state.rebuild_engines(&config);
    if let Some(token) = mirror_running {
        token.cancel();
        if let Err(err) = previous.mirror.stop().await {
            tracing::debug!(%err, "stopping previous mirror engine");
        }
        notify(
            &state.bus,
            NotificationLevel::Info,
            "Mirror stopped",
            "The mirror was restarted with the new settings — start it again.",
        );
    }
    if let Some(db) = state.set_threshold_db(config.telemetry.default_threshold_db) {
        tracing::debug!(db, "threshold reset from config");
    }
    state.restart_background();
    tracing::info!(path = %state.config.path().display(), "configuration saved");
    Ok(state.config.get())
}

/// Runtime snapshot.
#[tauri::command]
pub async fn get_runtime_status(state: State<'_, AppState>) -> CommandResult<RuntimeStatus> {
    Ok(RuntimeStatus {
        version: env!("CARGO_PKG_VERSION").to_string(),
        config_path: state.config.path().to_path_buf(),
        threshold_db: state.threshold_db(),
        syslog_running: lock(&state.syslog_handle).is_some(),
        mirror: state.mirror().status(),
        buffered_log_entries: state.log_buffer.len(),
    })
}

// ---------------------------------------------------------------------------
// Doctor / setup
// ---------------------------------------------------------------------------

/// Run every environment check (also streamed as `doctorCheck` events).
#[tauri::command]
pub async fn run_doctor(state: State<'_, AppState>) -> CommandResult<Vec<DoctorCheck>> {
    let cfg = state.config.get();
    let doctor = Doctor::new(
        state.runner.clone(),
        bin_dir(&cfg)?,
        Some(state.bus.clone()),
    )
    .with_local_vm(!cfg.vm.is_remote())
    .with_cloudflare_tunnel(cfg.vm.uses_cloudflare_tunnel());
    Ok(doctor.run_all().await)
}

/// Install missing dependencies and/or set up the macOS VM.
#[tauri::command]
pub async fn run_setup(
    state: State<'_, AppState>,
    request: Option<SetupRequest>,
) -> CommandResult<SetupReport> {
    let request = request.unwrap_or_default();
    let cfg = state.config.get();
    let bin = bin_dir(&cfg)?;
    let doctor = Doctor::new(state.runner.clone(), bin.clone(), Some(state.bus.clone()))
        .with_local_vm(!cfg.vm.is_remote())
        .with_cloudflare_tunnel(cfg.vm.uses_cloudflare_tunnel());
    let mut checks = doctor.run_all().await;
    let mut outcomes = Vec::new();
    if request.install_dependencies {
        let installer = Installer::new(state.runner.clone(), bin, Some(state.bus.clone()));
        outcomes = installer.install_missing(&checks).await?;
        if outcomes.iter().any(|o| o.installed) {
            checks = doctor.run_all().await;
        }
    }
    let mut vm_setup = false;
    if request.setup_vm {
        // `..Default` keeps this compiling if the VM crate adds options.
        #[allow(clippy::needless_update)]
        let opts = SetupOptions {
            force_redownload: request.force_redownload,
            cache_dir: paths::cache_dir().ok().map(|d| d.join("recovery")),
            ..SetupOptions::default()
        };
        state.vm().setup(opts).await?;
        vm_setup = true;
    }
    let reboot_required = outcomes.iter().any(|o| o.reboot_required);
    Ok(SetupReport {
        checks,
        outcomes,
        vm_setup,
        reboot_required,
    })
}

// ---------------------------------------------------------------------------
// VM
// ---------------------------------------------------------------------------

/// Current VM state.
#[tauri::command]
pub async fn vm_status(state: State<'_, AppState>) -> CommandResult<VmState> {
    Ok(state.vm().status().await?)
}

/// Start the container and wait for SSH.
#[tauri::command]
pub async fn vm_start(state: State<'_, AppState>) -> CommandResult<VmState> {
    let vm = state.vm();
    vm.start().await?;
    Ok(vm.status().await.unwrap_or(VmState {
        phase: VmPhase::Running,
        message: None,
    }))
}

/// Stop the container.
#[tauri::command]
pub async fn vm_stop(state: State<'_, AppState>) -> CommandResult<VmState> {
    let vm = state.vm();
    vm.stop().await?;
    Ok(vm.status().await.unwrap_or(VmState {
        phase: VmPhase::Stopped,
        message: None,
    }))
}

// ---------------------------------------------------------------------------
// Devices
// ---------------------------------------------------------------------------

/// usbipd devices + iOS devices. Partial failures become warnings; the call
/// only fails if both sources fail.
#[tauri::command]
pub async fn list_devices(state: State<'_, AppState>) -> CommandResult<DeviceList> {
    let usb = state.usb();
    let (usb_res, ios_res) = tokio::join!(usb.list_usb_devices(), usb.list_ios_devices());
    match (usb_res, ios_res) {
        (Err(e), Err(_)) => Err(e.into()),
        (usb_res, ios_res) => {
            let mut warnings = Vec::new();
            let usb = usb_res.unwrap_or_else(|e| {
                warnings.push(format!("usbipd: {e}"));
                Vec::new()
            });
            let ios = ios_res.unwrap_or_else(|e| {
                warnings.push(format!("libimobiledevice: {e}"));
                Vec::new()
            });
            Ok(DeviceList { usb, ios, warnings })
        }
    }
}

/// Bind + attach every Apple device to WSL2.
#[tauri::command]
pub async fn attach_devices(state: State<'_, AppState>) -> CommandResult<Vec<UsbipdDevice>> {
    Ok(state.usb().attach_iphones().await?)
}

// ---------------------------------------------------------------------------
// Build / deploy
// ---------------------------------------------------------------------------

/// Build an IPA (no signing / deploy).
#[tauri::command]
pub async fn build_app(
    state: State<'_, AppState>,
    request: BuildRequest,
) -> CommandResult<BuildArtifact> {
    let _guard = state
        .build_lock
        .try_lock()
        .map_err(|_| CommandError::busy("a build is already running"))?;
    Ok(state.build().build(request).await?)
}

/// Build → sign → install → launch, publishing `buildProgress` for the
/// signing / deploying stages.
#[tauri::command]
pub async fn full_rebuild_and_deploy(
    state: State<'_, AppState>,
    request: Option<BuildRequest>,
    udid: Option<String>,
) -> CommandResult<DeployReport> {
    let _guard = state
        .build_lock
        .try_lock()
        .map_err(|_| CommandError::busy("a build is already running"))?;
    let started = Instant::now();
    let engines = state.engines();
    let bus = state.bus.clone();
    let request = request.unwrap_or_default();

    let artifact = engines.build.build(request).await?;
    let id = artifact.build_id.clone();

    let mode = state.config.get().signing.mode;
    let (ipa, bundle_from_sign, signed) = if mode == SigningMode::None {
        (artifact.ipa_path.clone(), None, false)
    } else {
        publish_stage(
            &bus,
            &id,
            BuildStage::Signing,
            None,
            format!("Signing ({mode:?})"),
        );
        match engines.signer.sign(&artifact.ipa_path).await {
            Ok(s) => (s.ipa_path, s.bundle_id, true),
            Err(err) => {
                publish_stage(
                    &bus,
                    &id,
                    BuildStage::Failed,
                    None,
                    format!("Signing failed: {err}"),
                );
                return Err(err.into());
            }
        }
    };

    publish_stage(
        &bus,
        &id,
        BuildStage::Deploying,
        None,
        "Installing on device",
    );
    if let Err(err) = engines.usb.install_ipa(udid.as_deref(), &ipa).await {
        publish_stage(
            &bus,
            &id,
            BuildStage::Failed,
            None,
            format!("Install failed: {err}"),
        );
        return Err(err.into());
    }

    let bundle_id = bundle_from_sign.or_else(|| artifact.bundle_id.clone());
    let mut launched = false;
    if let Some(bundle) = &bundle_id {
        match engines.usb.launch_app(udid.as_deref(), bundle).await {
            Ok(()) => launched = true,
            Err(err) => notify(
                &bus,
                NotificationLevel::Warning,
                "Installed, but launch failed",
                format!("{bundle}: {err}"),
            ),
        }
    }
    publish_stage(
        &bus,
        &id,
        BuildStage::Completed,
        Some(100.0),
        if launched {
            "Deployed and launched"
        } else {
            "Deployed"
        },
    );
    Ok(DeployReport {
        build_id: id,
        ipa_path: ipa,
        signed,
        bundle_id,
        udid,
        launched,
        duration_ms: elapsed_ms(started),
    })
}

/// Flutter hot reload.
#[tauri::command]
pub async fn hot_reload(state: State<'_, AppState>) -> CommandResult<()> {
    Ok(state.build().hot_reload().await?)
}

/// Flutter hot restart.
#[tauri::command]
pub async fn hot_restart(state: State<'_, AppState>) -> CommandResult<()> {
    Ok(state.build().hot_restart().await?)
}

/// Install an existing `.ipa`.
#[tauri::command]
pub async fn deploy_ipa(
    state: State<'_, AppState>,
    path: PathBuf,
    udid: Option<String>,
) -> CommandResult<()> {
    validate_ipa_path(&path)?;
    if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
        return Err(CommandError::invalid_argument(format!(
            "{} does not exist",
            path.display()
        )));
    }
    Ok(state.usb().install_ipa(udid.as_deref(), &path).await?)
}

// ---------------------------------------------------------------------------
// Syslog
// ---------------------------------------------------------------------------

/// (Re)start the `idevicesyslog` stream.
#[tauri::command]
pub async fn start_syslog(
    state: State<'_, AppState>,
    filter: Option<LogFilter>,
    udid: Option<String>,
) -> CommandResult<()> {
    stop_syslog_inner(&state).await;
    let handle = state.syslog().start(udid, filter.unwrap_or_default())?;
    *lock(&state.syslog_handle) = Some(handle);
    Ok(())
}

/// Stop the syslog stream (no-op when not running).
#[tauri::command]
pub async fn stop_syslog(state: State<'_, AppState>) -> CommandResult<()> {
    stop_syslog_inner(&state).await;
    Ok(())
}

async fn stop_syslog_inner(state: &AppState) {
    let handle = lock(&state.syslog_handle).take();
    if let Some(h) = handle {
        h.stop();
        if tokio::time::timeout(SYSLOG_JOIN_TIMEOUT, h.join())
            .await
            .is_err()
        {
            tracing::warn!("syslog task did not stop within {SYSLOG_JOIN_TIMEOUT:?}");
        }
    }
}

/// Write `entries` (or the backend's buffered entries) to `path`.
#[tauri::command]
pub async fn export_logs(
    state: State<'_, AppState>,
    path: PathBuf,
    format: ExportFormat,
    entries: Option<Vec<SyslogEntry>>,
) -> CommandResult<ExportSummary> {
    let entries = entries.unwrap_or_else(|| state.log_buffer.snapshot());
    let count = entries.len();
    let bytes = tokio::task::spawn_blocking(move || export::render(&entries, format)).await??;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(&path, &bytes).await?;
    tracing::info!(path = %path.display(), count, "syslog exported");
    Ok(ExportSummary {
        path,
        count,
        bytes: bytes.len(),
    })
}

// ---------------------------------------------------------------------------
// Mirror
// ---------------------------------------------------------------------------

/// Start mirroring `udid` (or the first device); frames are pushed to
/// `on_frame` as [`MirrorFramePayload`] (see `mirror.rs` for the encoding).
#[tauri::command]
pub async fn start_mirror(
    state: State<'_, AppState>,
    udid: Option<String>,
    on_frame: Channel<MirrorFramePayload>,
) -> CommandResult<MirrorStatus> {
    let mirror = state.mirror();
    // Replace any previous forwarder.
    let token = state.shutdown.child_token();
    if let Some(prev) = lock(&state.mirror_forward).replace(token.clone()) {
        prev.cancel();
    }
    // Subscribe before starting so the first keyframe is not missed.
    let rx = mirror.subscribe_frames();
    tokio::spawn(forward_frames(
        rx,
        on_frame,
        MirrorFramePayload::from_frame,
        token.clone(),
    ));
    if let Err(err) = mirror.start(udid).await {
        token.cancel();
        let mut slot = lock(&state.mirror_forward);
        if slot.as_ref().is_some_and(|t| t.is_cancelled()) {
            *slot = None;
        }
        return Err(err.into());
    }
    Ok(mirror.status())
}

/// Stop mirroring (no-op when not running).
#[tauri::command]
pub async fn stop_mirror(state: State<'_, AppState>) -> CommandResult<()> {
    if let Some(token) = lock(&state.mirror_forward).take() {
        token.cancel();
    }
    match state.mirror().stop().await {
        Ok(()) | Err(MirrorError::NotRunning) => Ok(()),
        Err(err) => Err(err.into()),
    }
}

/// Device screen size in points from WebDriverAgent (`None` if unavailable).
#[tauri::command]
pub async fn mirror_screen_size(state: State<'_, AppState>) -> CommandResult<Option<ScreenSize>> {
    match state.mirror().wda().window_size().await {
        Ok((width, height)) if width > 0.0 && height > 0.0 => {
            Ok(Some(ScreenSize { width, height }))
        }
        Ok(_) => Ok(None),
        Err(err) => {
            tracing::debug!(%err, "WDA window size unavailable");
            Ok(None)
        }
    }
}

/// Send a touch gesture (device points).
#[tauri::command]
pub async fn send_touch(state: State<'_, AppState>, gesture: TouchGesture) -> CommandResult<()> {
    validate_gesture(&gesture)?;
    Ok(state.mirror().wda().gesture(gesture).await?)
}

/// Reject non-finite / negative coordinates before they reach WDA.
pub fn validate_gesture(g: &TouchGesture) -> CommandResult<()> {
    let coords: &[f64] = match g {
        TouchGesture::Tap { x, y } | TouchGesture::LongPress { x, y, .. } => &[*x, *y],
        TouchGesture::Swipe {
            from_x,
            from_y,
            to_x,
            to_y,
            ..
        } => &[*from_x, *from_y, *to_x, *to_y],
    };
    if coords.iter().all(|c| c.is_finite() && *c >= 0.0) {
        Ok(())
    } else {
        Err(CommandError::invalid_argument(
            "touch coordinates must be finite, non-negative device points",
        ))
    }
}

/// Press a hardware button.
#[tauri::command]
pub async fn press_button(state: State<'_, AppState>, button: HardwareButton) -> CommandResult<()> {
    Ok(state.mirror().wda().press(button).await?)
}

// ---------------------------------------------------------------------------
// Audio
// ---------------------------------------------------------------------------

/// Set the audio threshold (clamped to −90..0 dB, 0.1 dB steps) and persist
/// it as `telemetry.defaultThresholdDb`. Returns the applied value.
#[tauri::command]
pub async fn set_threshold(state: State<'_, AppState>, db: f32) -> CommandResult<f32> {
    let applied = state
        .set_threshold_db(db)
        .ok_or_else(|| CommandError::invalid_argument("threshold must be a finite number"))?;
    let manager = state.config.clone();
    let persisted = tokio::task::spawn_blocking(move || {
        manager.update(|c| c.telemetry.default_threshold_db = applied)
    })
    .await?;
    if let Err(err) = persisted {
        // The live value still applies; only persistence failed.
        tracing::warn!(%err, "failed to persist threshold");
    }
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_request_defaults_and_partial_json() {
        assert!(SetupRequest::default().install_dependencies);
        let r: SetupRequest = serde_json::from_str(r#"{"setupVm":true}"#).unwrap();
        assert!(r.setup_vm && r.install_dependencies && !r.force_redownload);
    }

    #[test]
    fn ipa_paths_are_validated() {
        assert!(validate_ipa_path(Path::new("C:/x/Runner.IPA")).is_ok());
        let err = validate_ipa_path(Path::new("C:/x/Runner.zip")).unwrap_err();
        assert_eq!(err.kind, "invalidArgument");
    }

    #[test]
    fn gestures_are_validated() {
        assert!(validate_gesture(&TouchGesture::Tap { x: 1.0, y: 2.0 }).is_ok());
        assert!(validate_gesture(&TouchGesture::Tap {
            x: f64::NAN,
            y: 2.0
        })
        .is_err());
        assert!(validate_gesture(&TouchGesture::Swipe {
            from_x: 0.0,
            from_y: 0.0,
            to_x: -1.0,
            to_y: 0.0,
            duration_ms: 100
        })
        .is_err());
    }

    #[test]
    fn payloads_serialize_camel_case() {
        let r = DeployReport {
            build_id: "b".into(),
            ipa_path: PathBuf::from("a.ipa"),
            signed: true,
            bundle_id: None,
            udid: None,
            launched: false,
            duration_ms: 5,
        };
        let v = serde_json::to_value(r).unwrap();
        assert_eq!(v["buildId"], "b");
        assert_eq!(v["durationMs"], 5);
        let s = serde_json::to_value(SetupReport {
            checks: vec![],
            outcomes: vec![],
            vm_setup: true,
            reboot_required: false,
        })
        .unwrap();
        assert_eq!(s["vmSetup"], true);
        assert_eq!(s["rebootRequired"], false);
    }

    #[test]
    fn publish_stage_emits_build_progress() {
        let bus = EventBus::new(8);
        let mut rx = bus.subscribe();
        publish_stage(&bus, "b1", BuildStage::Signing, None, "sign");
        match rx.try_recv().unwrap() {
            AppEvent::BuildProgress(p) => {
                assert_eq!(p.build_id, "b1");
                assert_eq!(p.stage, BuildStage::Signing);
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
