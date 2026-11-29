//! `winios up` / `winios down` / `winios status` — macOS VM lifecycle.

use std::time::Duration;

use serde::Serialize;
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::CancellationToken;
use winios_core::{AppEvent, VmPhase, VmState, VmTelemetry};
use winios_vm_engine::VmEngine;

use super::{ctrl_c, interruptible, print_json, print_json_line, Interruptible};
use crate::app::AppContext;
use crate::cli::StatusArgs;
use crate::render::RenderOptions;
use crate::ui::{self, Tone};
use crate::{EXIT_INTERRUPTED, EXIT_OK};

fn engine(ctx: &AppContext) -> VmEngine {
    VmEngine::new(ctx.runner.clone(), ctx.config.get().vm, ctx.bus.clone())
}

/// `winios up`.
pub async fn up(ctx: &AppContext) -> anyhow::Result<u8> {
    let engine = engine(ctx);
    if let Ok(VmState {
        phase: VmPhase::Running,
        ..
    }) = engine.status().await
    {
        ctx.ui.success("The macOS VM is already running.");
        return Ok(EXIT_OK);
    }
    ctx.ui
        .eprintln(ctx.ui.palette().bold("Starting the macOS build VM…"));
    match interruptible(ctx, RenderOptions::default(), engine.start()).await {
        Interruptible::Interrupted => {
            ctx.ui
                .warn("Interrupted; the VM may still be booting (`winios status`).");
            Ok(EXIT_INTERRUPTED)
        }
        Interruptible::Done(Err(err)) => {
            Err(anyhow::Error::new(err).context("failed to start the macOS VM"))
        }
        Interruptible::Done(Ok(())) => {
            let vm = engine.config();
            ctx.ui.success(format!(
                "macOS VM is running (ssh {}@{} -p {}).",
                vm.ssh_user, vm.ssh_host, vm.ssh_port
            ));
            Ok(EXIT_OK)
        }
    }
}

/// `winios down`.
pub async fn down(ctx: &AppContext) -> anyhow::Result<u8> {
    let engine = engine(ctx);
    ctx.ui
        .eprintln(ctx.ui.palette().bold("Stopping the macOS build VM…"));
    match interruptible(ctx, RenderOptions::default(), engine.stop()).await {
        Interruptible::Interrupted => Ok(EXIT_INTERRUPTED),
        Interruptible::Done(Err(err)) => {
            Err(anyhow::Error::new(err).context("failed to stop the macOS VM"))
        }
        Interruptible::Done(Ok(())) => {
            ctx.ui.success("macOS VM stopped.");
            Ok(EXIT_OK)
        }
    }
}

/// JSON shape of `winios status --json`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusReport {
    /// Container state.
    pub vm: VmState,
    /// Latest resource sample (only while running).
    pub telemetry: Option<VmTelemetry>,
    /// Container name.
    pub container_name: String,
    /// SSH endpoint `user@host:port`.
    pub ssh: String,
}

/// `winios status`.
pub async fn status(ctx: &AppContext, args: &StatusArgs) -> anyhow::Result<u8> {
    let engine = engine(ctx);
    let state = engine
        .status()
        .await
        .map_err(|e| anyhow::Error::new(e).context("failed to query the macOS VM"))?;
    let telemetry = if state.phase == VmPhase::Running {
        match engine.telemetry().await {
            Ok(t) => Some(t),
            Err(err) => {
                tracing::debug!(error = %err, "telemetry sample failed");
                None
            }
        }
    } else {
        None
    };
    let vm = engine.config();
    let report = StatusReport {
        vm: state.clone(),
        telemetry,
        container_name: vm.container_name.clone(),
        ssh: format!("{}@{}:{}", vm.ssh_user, vm.ssh_host, vm.ssh_port),
    };

    if args.json && args.watch {
        print_json_line(ctx, &report)?;
    } else if args.json {
        print_json(ctx, &report)?;
    } else {
        print_status(ctx, &report);
    }

    if !args.watch {
        return Ok(EXIT_OK);
    }
    watch(ctx, &engine, args).await
}

fn print_status(ctx: &AppContext, report: &StatusReport) {
    let p = ctx.ui.palette();
    ctx.ui.println(format!(
        "{} {}",
        p.bold(ui::pad("VM", 10)),
        ui::format_vm_state(&report.vm, p)
    ));
    ctx.ui.println(format!(
        "{} {}",
        p.bold(ui::pad("Container", 10)),
        report.container_name
    ));
    ctx.ui
        .println(format!("{} {}", p.bold(ui::pad("SSH", 10)), report.ssh));
    if let Some(t) = &report.telemetry {
        ctx.ui.println(format!(
            "{} {}",
            p.bold(ui::pad("Usage", 10)),
            ui::format_telemetry(t)
        ));
    }
}

async fn watch(ctx: &AppContext, engine: &VmEngine, args: &StatusArgs) -> anyhow::Result<u8> {
    let p = ctx.ui.palette();
    let mut rx = ctx.bus.subscribe();
    let cancel = CancellationToken::new();
    let poller = engine.spawn_telemetry_poller(Duration::from_secs(args.interval), cancel.clone());
    let live = (!args.json).then(|| ctx.ui.spinner("Waiting for telemetry… (Ctrl-C to stop)"));
    let interrupt = ctrl_c();
    tokio::pin!(interrupt);
    loop {
        tokio::select! {
            _ = &mut interrupt => break,
            ev = rx.recv() => match ev {
                Ok(AppEvent::VmTelemetry(t)) => {
                    if args.json {
                        print_json_line(ctx, &AppEvent::VmTelemetry(t))?;
                    } else if let Some(bar) = live.as_ref().filter(|_| ctx.ui.progress_enabled()) {
                        bar.set_message(ui::format_telemetry(&t));
                    } else {
                        ctx.ui.println(format!("{} {}", p.paint(Tone::Dim, ui::clock(&t.timestamp)), ui::format_telemetry(&t)));
                    }
                }
                Ok(AppEvent::VmState(s)) => {
                    if args.json {
                        print_json_line(ctx, &AppEvent::VmState(s))?;
                    } else {
                        ctx.ui.println(format!("{} {}", p.bold(ui::pad("VM", 10)), ui::format_vm_state(&s, p)));
                    }
                }
                Ok(_) => {}
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            },
        }
    }
    cancel.cancel();
    if let Some(bar) = live {
        bar.finish_and_clear();
    }
    if let Err(err) = poller.await {
        tracing::debug!(error = %err, "telemetry poller ended abnormally");
    }
    Ok(EXIT_OK)
}
