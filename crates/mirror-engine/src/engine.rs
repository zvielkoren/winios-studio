//! [`MirrorEngine`]: capture session lifecycle, frame fan-out and status reporting.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use winios_core::{
    AppEvent, EventBus, MirrorConfig, MirrorState, MirrorStatus, SharedRunner, VideoBackend,
};

use crate::capture::{self, CaptureCommands, HelperMonitor, TemplateVars};
use crate::fps::FpsCounter;
use crate::usb::{self, UsbScreenshotter};
use crate::wda::WdaClient;
use crate::{FrameFormat, MirrorError, Result, VideoFrame};

/// Capacity of the frame broadcast channel. Slow subscribers lag (and skip frames)
/// instead of building up latency.
pub const FRAME_CHANNEL_CAPACITY: usize = 16;
/// Interval of periodic `MirrorStatus` events while a session is active.
pub const STATUS_INTERVAL: Duration = Duration::from_secs(1);
/// How long `stop()` waits for the capture task before aborting it.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

// ----------------------------------------------------------------------
// Shared status
// ----------------------------------------------------------------------

#[derive(Debug)]
struct StatusInner {
    /// Incremented for every session start/stop so stale tasks cannot overwrite state.
    generation: u64,
    state: MirrorState,
    fps: FpsCounter,
    width: u32,
    height: u32,
    latency_ms: Option<f32>,
    message: Option<String>,
}

impl StatusInner {
    fn snapshot(&mut self, now: Instant) -> MirrorStatus {
        MirrorStatus {
            state: self.state,
            fps: self.fps.fps(now),
            width: self.width,
            height: self.height,
            latency_ms: self.latency_ms,
            message: self.message.clone(),
        }
    }
}

/// Thread-safe status shared by the engine and its capture task.
#[derive(Debug, Clone)]
pub(crate) struct StatusHandle {
    inner: Arc<Mutex<StatusInner>>,
    bus: EventBus,
}

impl StatusHandle {
    fn new(bus: EventBus) -> Self {
        Self {
            inner: Arc::new(Mutex::new(StatusInner {
                generation: 0,
                state: MirrorState::Idle,
                fps: FpsCounter::default(),
                width: 0,
                height: 0,
                latency_ms: None,
                message: None,
            })),
            bus,
        }
    }

    fn lock(&self) -> MutexGuard<'_, StatusInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn publish(&self, status: MirrorStatus) {
        self.bus.publish(AppEvent::MirrorStatus(status));
    }

    fn snapshot(&self) -> MirrorStatus {
        self.lock().snapshot(Instant::now())
    }

    /// Begin a new session in `Connecting`; returns its generation.
    fn begin(&self, message: String) -> u64 {
        let (generation, status) = {
            let mut g = self.lock();
            g.generation += 1;
            g.state = MirrorState::Connecting;
            g.fps.reset();
            g.width = 0;
            g.height = 0;
            g.latency_ms = None;
            g.message = Some(message);
            (g.generation, g.snapshot(Instant::now()))
        };
        self.publish(status);
        generation
    }

    /// End any session and return to `Idle`.
    fn end(&self) {
        let status = {
            let mut g = self.lock();
            g.generation += 1;
            g.state = MirrorState::Idle;
            g.fps.reset();
            g.latency_ms = None;
            g.message = None;
            g.snapshot(Instant::now())
        };
        self.publish(status);
    }

    /// Set the state of session `generation` (ignored if it is no longer current).
    pub(crate) fn set_state(&self, generation: u64, state: MirrorState, message: Option<String>) {
        let status = {
            let mut g = self.lock();
            if g.generation != generation {
                return;
            }
            g.state = state;
            g.message = message;
            if state != MirrorState::Streaming {
                g.fps.reset();
            }
            g.snapshot(Instant::now())
        };
        self.publish(status);
    }

    /// Account for one delivered frame.
    fn record_frame(&self, generation: u64, dims: Option<(u32, u32)>, latency_ms: Option<f32>) {
        let changed = {
            let mut g = self.lock();
            if g.generation != generation {
                return;
            }
            let now = Instant::now();
            g.fps.record(now);
            let mut changed = false;
            if let Some((w, h)) = dims {
                if (g.width, g.height) != (w, h) {
                    g.width = w;
                    g.height = h;
                    changed = true;
                }
            }
            if latency_ms.is_some() {
                g.latency_ms = latency_ms;
            }
            if g.state != MirrorState::Streaming {
                g.state = MirrorState::Streaming;
                g.message = None;
                changed = true;
            }
            changed.then(|| g.snapshot(now))
        };
        if let Some(status) = changed {
            self.publish(status);
        }
    }

    /// Periodic status publication for session `generation`.
    fn tick(&self, generation: u64) {
        let status = {
            let mut g = self.lock();
            if g.generation != generation {
                return;
            }
            g.snapshot(Instant::now())
        };
        self.publish(status);
    }
}

// ----------------------------------------------------------------------
// Frame sink
// ----------------------------------------------------------------------

/// Where capture backends deliver frames: stamps sequence numbers and timestamps,
/// updates status/fps and broadcasts to subscribers.
#[derive(Debug)]
pub(crate) struct FrameSink {
    frames: broadcast::Sender<Arc<VideoFrame>>,
    status: StatusHandle,
    generation: u64,
    started: Instant,
    seq: u64,
    dims: (u32, u32),
}

impl FrameSink {
    pub(crate) fn emit(
        &mut self,
        format: FrameFormat,
        keyframe: bool,
        data: bytes::Bytes,
        dims: Option<(u32, u32)>,
        latency_ms: Option<f32>,
    ) {
        if let Some(d) = dims {
            self.dims = d;
        }
        let frame = VideoFrame {
            seq: self.seq,
            width: self.dims.0,
            height: self.dims.1,
            format,
            keyframe,
            timestamp_us: u64::try_from(self.started.elapsed().as_micros()).unwrap_or(u64::MAX),
            data,
        };
        self.seq += 1;
        self.status.record_frame(self.generation, dims, latency_ms);
        // No subscribers is fine: frames are simply dropped.
        let _ = self.frames.send(Arc::new(frame));
    }
}

// ----------------------------------------------------------------------
// Sessions
// ----------------------------------------------------------------------

/// A prepared (helper spawned, sockets bound) capture backend.
enum Backend {
    UxPlay {
        socket: UdpSocket,
        helper: HelperMonitor,
    },
    QuickTime {
        port: u16,
        helper: HelperMonitor,
    },
    Wda {
        client: WdaClient,
        interval: Duration,
    },
    Usb {
        shooter: UsbScreenshotter,
        first: Vec<u8>,
        interval: Duration,
    },
}

impl Backend {
    async fn run(self, sink: &mut FrameSink) -> Result<()> {
        match self {
            Backend::UxPlay { socket, mut helper } => {
                capture::run_rtp(&socket, &mut helper, sink).await
            }
            Backend::QuickTime { port, mut helper } => {
                let stream = capture::connect_helper(port, &mut helper).await?;
                capture::run_annexb(stream, &mut helper, sink).await
            }
            Backend::Wda { client, interval } => capture::run_wda(&client, interval, sink).await,
            Backend::Usb {
                shooter,
                first,
                interval,
            } => usb::run_usb(&shooter, first, interval, sink).await,
        }
    }
}

#[derive(Debug)]
struct Session {
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

impl Session {
    async fn shutdown(mut self) {
        self.cancel.cancel();
        if tokio::time::timeout(SHUTDOWN_TIMEOUT, &mut self.task)
            .await
            .is_err()
        {
            tracing::warn!("capture task did not stop in time, aborting");
            self.task.abort();
        }
    }
}

async fn run_session(backend: Backend, mut sink: FrameSink, cancel: CancellationToken) {
    let status = sink.status.clone();
    let generation = sink.generation;
    let ticker = {
        let status = status.clone();
        async move {
            let mut interval = tokio::time::interval(STATUS_INTERVAL);
            interval.tick().await; // first tick completes immediately
            loop {
                interval.tick().await;
                status.tick(generation);
            }
        }
    };
    let result = tokio::select! {
        () = cancel.cancelled() => Ok(()),
        r = backend.run(&mut sink) => r,
        () = ticker => Ok(()),
    };
    match result {
        Ok(()) => tracing::debug!("capture session ended"),
        Err(err) => {
            tracing::warn!(%err, "capture session failed");
            status.set_state(generation, MirrorState::Error, Some(err.to_string()));
        }
    }
}

// ----------------------------------------------------------------------
// Engine
// ----------------------------------------------------------------------

/// Screen mirror session manager. Cheap to clone; clones share the session.
#[derive(Debug, Clone)]
pub struct MirrorEngine {
    runner: SharedRunner,
    config: MirrorConfig,
    bus: EventBus,
    frames: broadcast::Sender<Arc<VideoFrame>>,
    wda: WdaClient,
    commands: CaptureCommands,
    screenshot_path: PathBuf,
    ddi_root: Option<PathBuf>,
    status: StatusHandle,
    session: Arc<tokio::sync::Mutex<Option<Session>>>,
}

impl MirrorEngine {
    /// Create an engine.
    pub fn new(runner: SharedRunner, config: MirrorConfig, bus: EventBus) -> Self {
        let (frames, _) = broadcast::channel(FRAME_CHANNEL_CAPACITY);
        let wda = WdaClient::new(config.wda_url.clone());
        let status = StatusHandle::new(bus.clone());
        Self {
            runner,
            config,
            bus,
            frames,
            wda,
            commands: CaptureCommands::default(),
            screenshot_path: std::env::temp_dir()
                .join(format!("winios-mirror-{}.png", std::process::id())),
            ddi_root: winios_core::paths::ddi_dir().ok(),
            status,
            session: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    /// Override the external helper commands (see [`CaptureCommands`]).
    pub fn with_capture_commands(mut self, commands: CaptureCommands) -> Self {
        self.commands = commands;
        self
    }

    /// Override where `UsbScreenshot` asks `idevicescreenshot` to write each
    /// frame (default: a per-process file in the temp folder).
    pub fn with_screenshot_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.screenshot_path = path.into();
        self
    }

    /// Override the folder holding per-iOS-version developer disk images
    /// (default: [`winios_core::paths::ddi_dir`]).
    pub fn with_ddi_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.ddi_root = Some(dir.into());
        self
    }

    /// The mirror configuration.
    pub fn config(&self) -> &MirrorConfig {
        &self.config
    }

    /// The event bus status events are published on.
    pub fn bus(&self) -> &EventBus {
        &self.bus
    }

    /// Whether a capture session exists (it may have ended in `Error`).
    pub async fn is_running(&self) -> bool {
        self.session.lock().await.is_some()
    }

    /// Start capturing from `udid` (or the first device). Publishes `AppEvent::MirrorStatus`.
    ///
    /// Starting while a session is active restarts it. Fails fast if the helper
    /// cannot be spawned, the video port cannot be bound, or (for
    /// `WdaScreenshot`) WebDriverAgent is unreachable; the status then becomes
    /// `Error`. Later failures are reported asynchronously via `MirrorStatus`.
    #[tracing::instrument(skip(self), fields(backend = ?self.config.backend))]
    pub async fn start(&self, udid: Option<String>) -> Result<()> {
        let mut session = self.session.lock().await;
        if let Some(old) = session.take() {
            tracing::info!("restarting mirror session");
            old.shutdown().await;
        }
        let generation = self.status.begin(format!(
            "Starting {} capture",
            backend_name(self.config.backend)
        ));
        let backend = match self.prepare(udid).await {
            Ok(b) => b,
            Err(err) => {
                self.status
                    .set_state(generation, MirrorState::Error, Some(err.to_string()));
                return Err(err);
            }
        };
        let sink = FrameSink {
            frames: self.frames.clone(),
            status: self.status.clone(),
            generation,
            started: Instant::now(),
            seq: 0,
            dims: (0, 0),
        };
        let cancel = CancellationToken::new();
        let task = tokio::spawn(run_session(backend, sink, cancel.clone()));
        *session = Some(Session { cancel, task });
        tracing::info!("mirror session started");
        Ok(())
    }

    /// Stop capturing.
    ///
    /// Kills the helper process, returns the status to `Idle` and publishes it.
    /// Returns [`MirrorError::NotRunning`] if no session existed and the engine
    /// was already idle.
    #[tracing::instrument(skip(self))]
    pub async fn stop(&self) -> Result<()> {
        let mut session = self.session.lock().await;
        match session.take() {
            Some(s) => s.shutdown().await,
            None if self.status.snapshot().state == MirrorState::Idle => {
                return Err(MirrorError::NotRunning);
            }
            None => {}
        }
        self.status.end();
        tracing::info!("mirror session stopped");
        Ok(())
    }

    /// Current status.
    pub fn status(&self) -> MirrorStatus {
        self.status.snapshot()
    }

    /// Subscribe to decoded/encoded frames.
    pub fn subscribe_frames(&self) -> broadcast::Receiver<Arc<VideoFrame>> {
        self.frames.subscribe()
    }

    /// WebDriverAgent client for input.
    pub fn wda(&self) -> &WdaClient {
        &self.wda
    }

    async fn prepare(&self, udid: Option<String>) -> Result<Backend> {
        let vars = TemplateVars {
            port: self.config.video_port,
            fps: self.config.target_fps.clamp(1, 60),
            name: self.commands.receiver_name.clone(),
            udid,
        };
        match self.config.backend {
            VideoBackend::UxPlay => {
                // Bind before spawning so no early packets are lost.
                let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, self.config.video_port));
                let socket = UdpSocket::bind(addr).await.map_err(|e| {
                    MirrorError::Capture(format!("cannot bind UDP video port {addr}: {e}"))
                })?;
                let spec = self.commands.uxplay.render(&vars);
                tracing::info!(cmd = %spec, "spawning UxPlay");
                let stream = self.runner.stream(&spec).await?;
                Ok(Backend::UxPlay {
                    socket,
                    helper: HelperMonitor::new(self.commands.uxplay.program.clone(), stream),
                })
            }
            VideoBackend::QuickTimeUsb => {
                let spec = self.commands.quicktime.render(&vars);
                tracing::info!(cmd = %spec, "spawning QuickTime USB capture helper");
                let stream = self.runner.stream(&spec).await?;
                Ok(Backend::QuickTime {
                    port: self.config.video_port,
                    helper: HelperMonitor::new(self.commands.quicktime.program.clone(), stream),
                })
            }
            VideoBackend::UsbScreenshot => {
                let shooter = UsbScreenshotter {
                    runner: self.runner.clone(),
                    udid: vars.udid.clone(),
                    path: self.screenshot_path.clone(),
                    ddi_root: self.ddi_root.clone(),
                };
                let first = shooter.probe().await?;
                Ok(Backend::Usb {
                    shooter,
                    first,
                    interval: usb::usb_screenshot_interval(self.config.target_fps),
                })
            }
            VideoBackend::WdaScreenshot => {
                if !self.wda.is_ready().await {
                    return Err(MirrorError::Wda(format!(
                        "WebDriverAgent is not reachable at {} (is `iproxy 8100 8100` running?)",
                        self.wda.base_url()
                    )));
                }
                Ok(Backend::Wda {
                    client: self.wda.clone(),
                    interval: capture::screenshot_interval(self.config.target_fps),
                })
            }
        }
    }
}

fn backend_name(backend: VideoBackend) -> &'static str {
    match backend {
        VideoBackend::UxPlay => "UxPlay",
        VideoBackend::QuickTimeUsb => "QuickTime USB",
        VideoBackend::WdaScreenshot => "WebDriverAgent screenshot",
        VideoBackend::UsbScreenshot => "USB screenshot",
    }
}
