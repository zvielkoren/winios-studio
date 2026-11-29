//! # winios-cli
//!
//! The `winios` command-line orchestrator. This crate only *composes* the
//! WinIOS Studio library crates — all business logic lives in them.
//!
//! The binary (`src/main.rs`) is a thin wrapper around [`run_and_report`]; the
//! library form exists so integration tests can drive any command through an
//! [`AppContext`] backed by a [`winios_core::process::mock::MockCommandRunner`].
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod app;
pub mod cli;
pub mod commands;
pub mod errors;
pub mod render;
pub mod ui;

use indicatif::MultiProgress;
use tracing_subscriber::EnvFilter;

pub use app::{AppContext, ContextOptions};
pub use cli::{Cli, Command};

/// Exit code: success.
pub const EXIT_OK: u8 = 0;
/// Exit code: command failed (or `doctor` found failing checks).
pub const EXIT_FAILURE: u8 = 1;
/// Exit code: interrupted with Ctrl-C (128 + SIGINT).
pub const EXIT_INTERRUPTED: u8 = 130;

/// Run the parsed command. Returns the process exit code; errors are returned
/// for the caller to render (see [`run_and_report`]).
pub async fn run(cli: &Cli, ctx: &AppContext) -> anyhow::Result<u8> {
    commands::dispatch(&cli.command, ctx).await
}

/// Run the command and render any error (with hints) on the context's UI.
pub async fn run_and_report(cli: &Cli, ctx: &AppContext) -> u8 {
    match run(cli, ctx).await {
        Ok(code) => code,
        Err(err) if errors::is_cancelled(&err) => {
            ctx.ui.warn("cancelled");
            EXIT_INTERRUPTED
        }
        Err(err) => {
            report_error(&ctx.ui, &err);
            EXIT_FAILURE
        }
    }
}

/// Print `✖ error` with its cause chain and an actionable hint, if known.
pub fn report_error(ui: &ui::Ui, err: &anyhow::Error) {
    let p = ui.palette();
    let mut messages: Vec<String> = Vec::new();
    for cause in err.chain() {
        let msg = cause.to_string();
        if messages.last() != Some(&msg) && !messages.iter().any(|m| m.contains(&msg)) {
            messages.push(msg);
        }
    }
    let mut iter = messages.into_iter();
    if let Some(first) = iter.next() {
        ui.eprintln(format!(
            "{} {}",
            p.paint(ui::Tone::Error, "✖ error:"),
            p.bold(first)
        ));
    }
    for cause in iter {
        ui.eprintln(format!(
            "  {} {cause}",
            p.paint(ui::Tone::Dim, "caused by:")
        ));
    }
    if let Some(hint) = errors::hint_for(err) {
        ui.eprintln(format!("  {} {hint}", p.paint(ui::Tone::Accent, "hint:")));
    }
}

/// Compute the `tracing` env-filter directive.
///
/// Precedence: `RUST_LOG` (when set and non-empty) > `-v` count > `general.logLevel`
/// from the config. Without `-v`, a plain config level is capped at `warn` so that
/// library `info` logs do not clutter interactive output (the event renderer already
/// shows progress); custom directives such as `winios_vm_engine=debug` are honoured
/// verbatim.
pub fn tracing_directive(verbosity: u8, rust_log: Option<&str>, config_level: &str) -> String {
    if let Some(env) = rust_log.map(str::trim).filter(|s| !s.is_empty()) {
        return env.to_string();
    }
    match verbosity {
        0 => {
            let lvl = config_level.trim();
            match lvl.to_ascii_lowercase().as_str() {
                "" | "info" | "debug" | "trace" | "warn" | "warning" => "warn".to_string(),
                "error" => "error".to_string(),
                "off" => "off".to_string(),
                _ => lvl.to_string(),
            }
        }
        1 => "info".to_string(),
        2 => "info,winios=debug".to_string(),
        _ => "debug,winios=trace".to_string(),
    }
}

/// Install the global tracing subscriber writing to stderr through the progress
/// bars. Calling it twice is harmless (the second call is ignored).
pub fn init_tracing(directive: &str, multi: Option<MultiProgress>, color: bool, verbosity: u8) {
    let filter = EnvFilter::try_new(directive).unwrap_or_else(|_| EnvFilter::new("info"));
    let writer = ui::ProgressAwareWriter::new(multi);
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(writer)
        .with_ansi(color)
        .with_target(verbosity >= 2);
    let result = if verbosity >= 2 {
        builder.try_init()
    } else {
        builder.without_time().try_init()
    };
    if result.is_err() {
        tracing::debug!("tracing subscriber already installed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracing_directive_precedence() {
        assert_eq!(
            tracing_directive(3, Some("hyper=trace"), "info"),
            "hyper=trace"
        );
        assert_eq!(tracing_directive(0, Some("  "), "warn"), "warn");
        assert_eq!(tracing_directive(0, None, "winios=debug"), "winios=debug");
        assert_eq!(tracing_directive(0, None, ""), "warn");
        assert_eq!(tracing_directive(0, None, "info"), "warn");
        assert_eq!(tracing_directive(0, None, "error"), "error");
        assert_eq!(tracing_directive(1, None, "error"), "info");
        assert_eq!(tracing_directive(2, None, "error"), "info,winios=debug");
        assert_eq!(tracing_directive(9, None, "error"), "debug,winios=trace");
    }

    #[test]
    fn report_error_prints_chain_and_hint() {
        let ui = ui::Ui::captured();
        let err = anyhow::Error::new(winios_vm_engine::VmError::NotRunning).context("cannot build");
        report_error(&ui, &err);
        let out = ui.captured_stderr();
        assert!(out.contains("✖ error: cannot build"), "{out}");
        assert!(out.contains("caused by: the VM is not running"), "{out}");
        assert!(
            out.contains("hint: start the build VM with `winios up`"),
            "{out}"
        );
    }
}
