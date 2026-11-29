//! One module per `winios` subcommand.

pub mod build;
pub mod config;
pub mod deploy;
pub mod devices;
pub mod doctor;
pub mod hot_reload;
pub mod logs;
pub mod mirror;
pub mod setup;
pub mod update;
pub mod vm;

use std::future::Future;

use crate::app::AppContext;
use crate::cli::Command;
use crate::render::{EventRenderer, RenderOptions};

/// Dispatch a parsed command. Returns the exit code.
pub async fn dispatch(command: &Command, ctx: &AppContext) -> anyhow::Result<u8> {
    match command {
        Command::Doctor(args) => doctor::run(ctx, args).await,
        Command::Setup(args) => setup::run(ctx, args).await,
        Command::Up => vm::up(ctx).await,
        Command::Down => vm::down(ctx).await,
        Command::Status(args) => vm::status(ctx, args).await,
        Command::Build(args) => build::run(ctx, args).await,
        Command::Deploy(args) => deploy::run(ctx, args).await,
        Command::HotReload(args) => hot_reload::run(ctx, args).await,
        Command::Devices(args) => devices::run(ctx, args).await,
        Command::Logs(args) => logs::run(ctx, args).await,
        Command::Mirror(args) => mirror::run(ctx, args).await,
        Command::Config(args) => config::run(ctx, args).await,
        Command::Update(args) => update::run(ctx, args).await,
    }
}

/// Resolves when the user presses Ctrl-C. If the signal handler cannot be
/// installed it never resolves (the operation simply cannot be interrupted).
pub async fn ctrl_c() {
    if let Err(err) = tokio::signal::ctrl_c().await {
        tracing::warn!(error = %err, "could not listen for Ctrl-C");
        std::future::pending::<()>().await;
    }
}

/// Outcome of [`interruptible`].
#[derive(Debug)]
pub enum Interruptible<T> {
    /// The future completed.
    Done(T),
    /// The user pressed Ctrl-C; the future was dropped (which kills its processes).
    Interrupted,
}

/// Run `fut` while rendering bus events; abort it on Ctrl-C.
pub async fn interruptible<F, T>(
    ctx: &AppContext,
    options: RenderOptions,
    fut: F,
) -> Interruptible<T>
where
    F: Future<Output = T>,
{
    let renderer = EventRenderer::spawn(&ctx.ui, &ctx.bus, options);
    let result = tokio::select! {
        out = fut => Interruptible::Done(out),
        _ = ctrl_c() => Interruptible::Interrupted,
    };
    renderer.finish().await;
    result
}

/// Serialize `value` as pretty JSON on stdout.
pub fn print_json<T: serde::Serialize + ?Sized>(ctx: &AppContext, value: &T) -> anyhow::Result<()> {
    ctx.ui.println(serde_json::to_string_pretty(value)?);
    Ok(())
}

/// Serialize `value` as a single JSON line on stdout (NDJSON streams).
pub fn print_json_line<T: serde::Serialize + ?Sized>(
    ctx: &AppContext,
    value: &T,
) -> anyhow::Result<()> {
    ctx.ui.println(serde_json::to_string(value)?);
    Ok(())
}
