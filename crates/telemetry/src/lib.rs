//! # winios-telemetry
//!
//! High-throughput `idevicesyslog` consumer, regex filtering and DSP/audio metric
//! extraction (`Peak (dB)`, `Noise Floor`, `Threshold`, `TRANSIENT ONSET DETECTED`,
//! counters) into [`winios_core::AudioTelemetryFrame`]s.
//!
//! **Public API contract** (see `CLAUDE.md`): [`SyslogStreamer`], [`SyslogHandle`],
//! [`LogFilter`], [`CompiledFilter`], [`parse_syslog_line`], [`AudioParser`].
//!
//! Modules:
//! * [`parser`] — pure `idevicesyslog` line parsing ([`parse_syslog_line`]).
//! * [`filter`] — [`LogFilter`] / [`CompiledFilter`].
//! * [`audio`] — [`AudioParser`] and the stateless [`extract_metrics`].
//! * [`buffer`] — [`SyslogRingBuffer`] / [`SharedSyslogBuffer`] for search & export.
//! * [`streamer`] — the [`SyslogStreamer`] task (reconnect, continuation lines).
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

use winios_core::CoreError;

pub mod audio;
pub mod buffer;
pub mod filter;
pub mod parser;
pub mod streamer;

pub use audio::{extract_metrics, AudioMetrics, AudioParser, DEFAULT_TRANSIENT_LABEL};
pub use buffer::{SharedSyslogBuffer, SyslogRingBuffer};
pub use filter::{CompiledFilter, LogFilter, MAX_FILTER_REGEX_SIZE};
pub use parser::{parse_syslog_line, parse_syslog_line_at, strip_ansi};
pub use streamer::{
    syslog_command, ReconnectPolicy, SyslogHandle, SyslogStreamer, DEFAULT_CONTINUATION_TIMEOUT,
    IDEVICESYSLOG, MAX_MESSAGE_BYTES,
};

/// Errors from the telemetry crate.
#[derive(Debug, thiserror::Error)]
pub enum TelemetryError {
    /// Error from the core crate (process execution, IO, ...).
    #[error(transparent)]
    Core(#[from] CoreError),
    /// A user-supplied filter regex is invalid or exceeds the size limit.
    #[error("invalid filter regex: {0}")]
    InvalidRegex(String),
    /// JSON export failed.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

/// Result alias for this crate.
pub type Result<T, E = TelemetryError> = std::result::Result<T, E>;

/// Compile a built-in (constant) regex. A failure is a programming error that
/// unit tests catch; at runtime it is logged and the dependent feature degrades
/// to "no match" instead of panicking.
pub(crate) fn compile_static(pattern: &str) -> Option<regex::Regex> {
    match regex::Regex::new(pattern) {
        Ok(re) => Some(re),
        Err(err) => {
            tracing::error!(%err, pattern, "built-in telemetry regex failed to compile");
            None
        }
    }
}
