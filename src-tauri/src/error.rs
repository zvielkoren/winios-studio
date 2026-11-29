//! IPC error type returned by every `#[tauri::command]`.
//!
//! Serializes to `{ "kind": string, "message": string }`. `kind` is a stable,
//! lowerCamelCase identifier derived from the originating error variant (e.g.
//! `notImplemented`, `binaryNotFound`, `dockerUnavailable`, `notPaired`) so the
//! UI can special-case it; `message` is the human-readable `Display` text.

use std::fmt;

use serde::Serialize;
use winios_bootstrap::BootstrapError;
use winios_build_pipeline::BuildError;
use winios_core::CoreError;
use winios_mirror_engine::MirrorError;
use winios_signer::SignError;
use winios_telemetry::TelemetryError;
use winios_updater::UpdateError;
use winios_usb_bridge::UsbError;
use winios_vm_engine::VmError;

/// Error surfaced to the webview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(rename_all = "camelCase")]
#[error("{message}")]
pub struct CommandError {
    /// Machine-readable category (lowerCamelCase variant name).
    pub kind: String,
    /// Human-readable description.
    pub message: String,
}

/// Result alias for command handlers.
pub type CommandResult<T> = Result<T, CommandError>;

impl CommandError {
    /// Build an error from a kind and message.
    pub fn new(kind: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            message: message.into(),
        }
    }

    /// A second long-running operation was requested while one is active.
    pub fn busy(message: impl Into<String>) -> Self {
        Self::new("busy", message)
    }

    /// The caller passed an invalid argument.
    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new("invalidArgument", message)
    }

    /// Generic internal failure.
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new("internal", message)
    }

    /// Build from any error, deriving `kind` from its `Debug` variant name.
    pub fn from_variant<E: fmt::Debug + fmt::Display>(err: &E) -> Self {
        Self::new(variant_kind(err), err.to_string())
    }
}

/// Derive a lowerCamelCase kind from an enum's `Debug` output:
/// `DockerUnavailable("x")` → `dockerUnavailable`, `NotRunning` → `notRunning`,
/// `Io(Custom { .. })` → `io`. Falls back to `"error"`.
///
/// Using the `Debug` name (instead of an exhaustive `match`) keeps this crate
/// compiling when library crates add new error variants.
pub fn variant_kind<E: fmt::Debug>(err: &E) -> String {
    let dbg = format!("{err:?}");
    let ident: String = dbg
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    let mut chars = ident.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() => {
            let mut out = String::with_capacity(ident.len());
            out.push(first.to_ascii_lowercase());
            out.extend(chars);
            out
        }
        _ => "error".to_string(),
    }
}

impl From<CoreError> for CommandError {
    fn from(err: CoreError) -> Self {
        Self::from_variant(&err)
    }
}

impl From<&CoreError> for CommandError {
    fn from(err: &CoreError) -> Self {
        Self::from_variant(err)
    }
}

/// Implement `From<CrateError>` that unwraps the `Core(CoreError)` variant so
/// the kind reflects the root cause (e.g. `binaryNotFound`), and otherwise uses
/// the crate-level variant name.
macro_rules! impl_from_crate_error {
    ($($ty:ident),* $(,)?) => {$(
        impl From<$ty> for CommandError {
            fn from(err: $ty) -> Self {
                match &err {
                    $ty::Core(core) => CommandError::from(core),
                    _ => CommandError::from_variant(&err),
                }
            }
        }
    )*};
}

impl_from_crate_error!(
    BootstrapError,
    VmError,
    BuildError,
    SignError,
    UsbError,
    TelemetryError,
    MirrorError,
    UpdateError,
);

impl From<anyhow::Error> for CommandError {
    fn from(err: anyhow::Error) -> Self {
        // `{:#}` includes the context chain.
        Self::internal(format!("{err:#}"))
    }
}

impl From<tauri::Error> for CommandError {
    fn from(err: tauri::Error) -> Self {
        Self::new("tauri", err.to_string())
    }
}

impl From<std::io::Error> for CommandError {
    fn from(err: std::io::Error) -> Self {
        Self::new("io", err.to_string())
    }
}

impl From<serde_json::Error> for CommandError {
    fn from(err: serde_json::Error) -> Self {
        Self::new("json", err.to_string())
    }
}

impl From<tokio::task::JoinError> for CommandError {
    fn from(err: tokio::task::JoinError) -> Self {
        Self::internal(format!("background task failed: {err}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variant_kind_handles_tuple_unit_and_struct_variants() {
        assert_eq!(
            variant_kind(&VmError::DockerUnavailable("down".into())),
            "dockerUnavailable"
        );
        assert_eq!(variant_kind(&VmError::NotRunning), "notRunning");
        assert_eq!(
            variant_kind(&CoreError::Timeout {
                command: "x".into(),
                seconds: 1
            }),
            "timeout"
        );
        assert_eq!(variant_kind(&"plain string"), "error");
    }

    #[test]
    fn core_errors_map_to_their_variant() {
        let e: CommandError = CoreError::NotImplemented("VmEngine::start").into();
        assert_eq!(e.kind, "notImplemented");
        assert_eq!(e.message, "not implemented: VmEngine::start");
        let e: CommandError = CoreError::BinaryNotFound("usbipd".into()).into();
        assert_eq!(e.kind, "binaryNotFound");
    }

    #[test]
    fn crate_errors_unwrap_core_and_keep_own_variants() {
        let e: CommandError = VmError::Core(CoreError::Cancelled).into();
        assert_eq!(e.kind, "cancelled");
        let e: CommandError = UsbError::NotPaired("abc".into()).into();
        assert_eq!(e.kind, "notPaired");
        assert!(e.message.contains("abc"));
        let e: CommandError = BuildError::NoProject.into();
        assert_eq!(e.kind, "noProject");
        let e: CommandError = SignError::MissingPassword("P12".into()).into();
        assert_eq!(e.kind, "missingPassword");
        let e: CommandError = TelemetryError::InvalidRegex("(".into()).into();
        assert_eq!(e.kind, "invalidRegex");
        let e: CommandError = MirrorError::NotRunning.into();
        assert_eq!(e.kind, "notRunning");
        let e: CommandError = BootstrapError::RequiresElevation("wsl".into()).into();
        assert_eq!(e.kind, "requiresElevation");
    }

    #[test]
    fn anyhow_and_io_map_to_generic_kinds() {
        let e: CommandError = anyhow::anyhow!("boom").context("while testing").into();
        assert_eq!(e.kind, "internal");
        assert!(e.message.contains("while testing") && e.message.contains("boom"));
        let e: CommandError = std::io::Error::other("disk").into();
        assert_eq!(e.kind, "io");
    }

    #[test]
    fn serializes_as_kind_and_message() {
        let json = serde_json::to_value(CommandError::busy("x")).unwrap_or_default();
        assert_eq!(json, serde_json::json!({ "kind": "busy", "message": "x" }));
    }
}
