//! # winios-core
//!
//! Shared foundation for every WinIOS Studio crate:
//!
//! * [`events`] — the typed [`AppEvent`] schema streamed to the CLI and the Tauri UI,
//!   plus constructors (`DoctorCheck::pass`, `BuildProgress::new`, `AppEvent::notify`, ...).
//! * [`bus`] — a cloneable broadcast [`EventBus`].
//! * [`state`] — explicit state machines ([`VmStateMachine`], [`DeviceStateMachine`],
//!   [`BuildStateMachine`]) with transition tables and timestamped history.
//! * [`process`] — the [`CommandRunner`] abstraction every crate uses to run external
//!   tools (`docker`, `wsl`, `usbipd`, `idevice*`, `ssh`, ...). Production code uses
//!   [`TokioCommandRunner`]; tests use [`process::mock::MockCommandRunner`].
//! * [`config`] — the persistent [`AppConfig`] stored at `%APPDATA%\WinIOS-Studio\config.toml`,
//!   with validation ([`ConfigIssue`]) and schema migrations.
//! * [`paths`] — well-known directories and Windows ⇄ WSL ⇄ Docker path conversion.
//! * [`error`] — the [`CoreError`] hierarchy.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod bus;
pub mod config;
pub mod error;
pub mod events;
pub mod paths;
pub mod process;
pub mod state;

pub use bus::EventBus;
pub use config::{
    AppConfig, BuildConfig, ConfigIssue, ConfigManager, GeneralConfig, IssueSeverity,
    MigrationReport, MirrorConfig, SigningConfig, SigningMode, SshTransport, TelemetryConfig,
    UpdateChannel, UpdateConfig, UsbConfig, VideoBackend, VmConfig, VmMode,
    CLOUDFLARED_PROXY_COMMAND, CONFIG_VERSION,
};
pub use error::{CoreError, Result};
pub use events::*;
pub use process::{
    decode_output, is_password_flag, which, CommandOutput, CommandRunner, CommandSpec, LineStream,
    SharedRunner, StreamLine, TokioCommandRunner,
};
pub use state::{
    BuildStateMachine, DeviceStateMachine, StageRecord, StateChange, StateMachine,
    StateTransitions, VmStateMachine,
};
