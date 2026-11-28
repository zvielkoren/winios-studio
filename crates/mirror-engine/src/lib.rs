//! # winios-mirror-engine
//!
//! Low-latency iPhone screen mirroring (UxPlay / QuickTime USB H.264 capture, or
//! WDA screenshot fallback) into a frame broadcast, plus a WebDriverAgent client
//! that turns desktop mouse input and hardware buttons into iOS touch events.
//!
//! **Public API contract** (see `CLAUDE.md`): [`MirrorEngine`], [`VideoFrame`],
//! [`FrameFormat`], [`WdaClient`].
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

use std::sync::Arc;

use tokio::sync::broadcast;
use winios_core::{CoreError, EventBus, HardwareButton, MirrorConfig, MirrorStatus, SharedRunner, TouchGesture};

/// Errors from the mirror engine.
#[derive(Debug, thiserror::Error)]
pub enum MirrorError {
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error("WebDriverAgent request failed: {0}")]
    Wda(String),
    #[error("video capture failed: {0}")]
    Capture(String),
    #[error("mirror session is not running")]
    NotRunning,
}

/// Result alias for this crate.
pub type Result<T, E = MirrorError> = std::result::Result<T, E>;

/// Encoded frame format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FrameFormat {
    Jpeg,
    Png,
    /// Annex-B H.264 access unit (decoded in the UI with WebCodecs).
    H264,
}

/// One video frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFrame {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub format: FrameFormat,
    pub keyframe: bool,
    pub timestamp_us: u64,
    pub data: bytes::Bytes,
}

/// WebDriverAgent HTTP client.
#[derive(Debug, Clone)]
pub struct WdaClient {
    base_url: String,
}

impl WdaClient {
    /// Create a client for e.g. `http://127.0.0.1:8100`.
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
        }
    }

    /// Base URL.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// `GET /status` — true if WDA is reachable.
    pub async fn is_ready(&self) -> bool {
        false
    }

    /// Perform a touch gesture (device points).
    pub async fn gesture(&self, gesture: TouchGesture) -> Result<()> {
        let _ = gesture;
        Err(CoreError::NotImplemented("WdaClient::gesture").into())
    }

    /// Press a hardware button / rotate.
    pub async fn press(&self, button: HardwareButton) -> Result<()> {
        let _ = button;
        Err(CoreError::NotImplemented("WdaClient::press").into())
    }

    /// Screen size in points `(width, height)`.
    pub async fn window_size(&self) -> Result<(f64, f64)> {
        Err(CoreError::NotImplemented("WdaClient::window_size").into())
    }

    /// One PNG screenshot.
    pub async fn screenshot(&self) -> Result<bytes::Bytes> {
        Err(CoreError::NotImplemented("WdaClient::screenshot").into())
    }
}

/// Screen mirror session manager. Cheap to clone.
#[derive(Debug, Clone)]
pub struct MirrorEngine {
    runner: SharedRunner,
    config: MirrorConfig,
    bus: EventBus,
    frames: broadcast::Sender<Arc<VideoFrame>>,
    wda: WdaClient,
}

impl MirrorEngine {
    /// Create an engine.
    pub fn new(runner: SharedRunner, config: MirrorConfig, bus: EventBus) -> Self {
        let (frames, _) = broadcast::channel(16);
        let wda = WdaClient::new(config.wda_url.clone());
        Self {
            runner,
            config,
            bus,
            frames,
            wda,
        }
    }

    /// Start capturing from `udid` (or the first device). Publishes `AppEvent::MirrorStatus`.
    pub async fn start(&self, udid: Option<String>) -> Result<()> {
        let _ = (&self.runner, &self.config, &self.bus, udid);
        Err(CoreError::NotImplemented("MirrorEngine::start").into())
    }

    /// Stop capturing.
    pub async fn stop(&self) -> Result<()> {
        Err(CoreError::NotImplemented("MirrorEngine::stop").into())
    }

    /// Current status.
    pub fn status(&self) -> MirrorStatus {
        MirrorStatus {
            state: winios_core::MirrorState::Idle,
            fps: 0.0,
            width: 0,
            height: 0,
            latency_ms: None,
            message: None,
        }
    }

    /// Subscribe to decoded/encoded frames.
    pub fn subscribe_frames(&self) -> broadcast::Receiver<Arc<VideoFrame>> {
        self.frames.subscribe()
    }

    /// WebDriverAgent client for input.
    pub fn wda(&self) -> &WdaClient {
        &self.wda
    }
}
