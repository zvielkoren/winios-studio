//! Error hierarchy shared by all WinIOS Studio library crates.
//!
//! Each downstream crate defines its own `thiserror` enum and wraps [`CoreError`]
//! with `#[from]`.

use std::path::PathBuf;

/// Convenience result alias for core operations.
pub type Result<T, E = CoreError> = std::result::Result<T, E>;

/// Errors produced by the core crate (process execution, configuration, IO).
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    /// A required external binary could not be found / spawned.
    #[error("required binary `{0}` was not found on PATH or in the WinIOS bin directory")]
    BinaryNotFound(String),

    /// An external command ran but exited unsuccessfully.
    #[error("command `{command}` failed with exit code {code:?}: {stderr}")]
    CommandFailed {
        command: String,
        code: Option<i32>,
        stderr: String,
    },

    /// An external command did not finish within its timeout.
    #[error("command `{command}` timed out after {seconds}s")]
    Timeout { command: String, seconds: u64 },

    /// The operation was cancelled by the user or a shutdown signal.
    #[error("operation cancelled")]
    Cancelled,

    /// Output of an external tool could not be parsed.
    #[error("failed to parse {what}: {detail}")]
    Parse { what: String, detail: String },

    /// Configuration could not be loaded, validated or saved.
    #[error("configuration error at {path}: {detail}")]
    Config { path: PathBuf, detail: String },

    /// A well-known directory (APPDATA, LOCALAPPDATA, ...) could not be resolved.
    #[error("could not resolve directory: {0}")]
    Directory(String),

    /// An invalid state-machine transition was requested.
    #[error("invalid state transition from {from} to {to}")]
    InvalidTransition { from: String, to: String },

    /// The requested functionality is not available yet.
    #[error("not implemented: {0}")]
    NotImplemented(&'static str),

    /// Underlying IO error.
    #[error(transparent)]
    Io(#[from] std::io::Error),

    /// JSON (de)serialization error.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl CoreError {
    /// Build a [`CoreError::Parse`] error.
    pub fn parse(what: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::Parse {
            what: what.into(),
            detail: detail.into(),
        }
    }
}
