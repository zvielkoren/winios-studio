//! # winios-core
//!
//! Shared foundation for every WinIOS Studio crate:
//!
//! * [`events`] — the typed [`AppEvent`] schema streamed to the CLI and the Tauri UI.
//! * [`bus`] — a cloneable broadcast [`EventBus`].
//! * [`process`] — the [`CommandRunner`] abstraction every crate uses to run external
//!   tools (`docker`, `wsl`, `usbipd`, `idevice*`, `ssh`, ...). Production code uses
//!   [`TokioCommandRunner`]; tests use [`process::mock::MockCommandRunner`].
//! * [`config`] — the persistent [`AppConfig`] stored at `%APPDATA%\WinIOS-Studio\config.toml`.
//! * [`error`] — the [`CoreError`] hierarchy.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod bus;
pub mod config;
pub mod error;
pub mod events;
pub mod paths;
pub mod process;

pub use bus::EventBus;
pub use config::{
    AppConfig, BuildConfig, ConfigManager, GeneralConfig, MirrorConfig, SigningConfig,
    SigningMode, TelemetryConfig, UsbConfig, VideoBackend, VmConfig,
};
pub use error::{CoreError, Result};
pub use events::*;
pub use process::{
    CommandOutput, CommandRunner, CommandSpec, LineStream, SharedRunner, StreamLine,
    TokioCommandRunner,
};
