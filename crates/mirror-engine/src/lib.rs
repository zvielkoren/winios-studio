//! # winios-mirror-engine
//!
//! Low-latency iPhone screen mirroring (UxPlay / QuickTime USB H.264 capture, or
//! USB / WDA screenshot polling) into a frame broadcast, plus a WebDriverAgent client
//! that turns desktop mouse input and hardware buttons into iOS touch events.
//!
//! **Public API contract** (see `CLAUDE.md`): [`MirrorEngine`], [`VideoFrame`],
//! [`FrameFormat`], [`WdaClient`].
//!
//! Modules:
//! * [`wda`] — WebDriverAgent HTTP client and pure W3C-actions payload builders.
//! * [`capture`] — capture backends and their helper command templates.
//! * [`usb`] — `idevicescreenshot` polling over USB (default backend) + DDI mounting.
//! * [`rtp`] — RFC 3550 / RFC 6184 RTP H.264 depacketizer (UxPlay backend).
//! * [`h264`] — Annex-B splitter, access-unit assembler and SPS parser.
//! * [`fps`] — rolling fps calculator.
//! * [`mapping`] — canvas → device coordinate mapping with letterboxing.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod capture;
mod engine;
pub mod fps;
pub mod h264;
pub mod mapping;
pub mod rtp;
pub mod usb;
pub mod wda;

use winios_core::CoreError;

pub use capture::{CaptureCommands, CommandTemplate, TemplateVars};
pub use engine::{MirrorEngine, FRAME_CHANNEL_CAPACITY, STATUS_INTERVAL};
pub use fps::FpsCounter;
pub use mapping::map_canvas_to_device;
pub use wda::WdaClient;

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
///
/// * `seq` — per-session frame counter starting at 0.
/// * `width`/`height` — pixel size (from the H.264 SPS or image header; 0 until known).
/// * `keyframe` — H.264 IDR access unit (always `true` for PNG/JPEG frames).
/// * `timestamp_us` — monotonic microseconds since the session started (receive time).
/// * `data` — Annex-B access unit (4-byte start codes) or the encoded image.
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
