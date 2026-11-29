//! `winios doctor` — environment audit.

use tokio::sync::broadcast::error::RecvError;
use winios_bootstrap::Doctor;
use winios_core::{AppEvent, DoctorCheck};

use crate::app::AppContext;
use crate::cli::DoctorArgs;
use crate::ui::{self, DoctorSummary, Tone};

/// Run `winios doctor`. Exit code 1 if any check fails.
pub async fn run(ctx: &AppContext, args: &DoctorArgs) -> anyhow::Result<u8> {
    let checks = run_checks(ctx).await;
    if args.json {
        super::print_json(ctx, &checks)?;
    } else {
        print_report(ctx, &checks);
    }
    Ok(ui::doctor_exit_code(&checks))
}

/// Print the human-readable doctor table + summary on stdout.
pub fn print_report(ctx: &AppContext, checks: &[DoctorCheck]) {
    let p = ctx.ui.palette();
    ctx.ui.println(p.bold("WinIOS Studio environment check"));
    ctx.ui.println("");
    for line in ui::format_doctor_table(checks, p).lines() {
        ctx.ui.println(line);
    }
    if !checks.is_empty() {
        ctx.ui.println("");
        let summary = DoctorSummary::of(checks);
        ctx.ui.println(ui::format_doctor_summary(summary, p));
        if summary.fail > 0 {
            let fixable = checks
                .iter()
                .filter(|c| c.status == winios_core::CheckStatus::Fail && c.auto_fixable)
                .count();
            if fixable > 0 {
                ctx.ui.println(p.paint(
                    Tone::Accent,
                    format!("Run `winios setup` to fix {fixable} of them automatically."),
                ));
            }
        }
    }
}

/// Run every check with a live spinner showing which check finished last.
pub async fn run_checks(ctx: &AppContext) -> Vec<DoctorCheck> {
    let doctor = Doctor::new(
        ctx.runner.clone(),
        ctx.bin_dir.clone(),
        Some(ctx.bus.clone()),
    )
    .with_local_vm(!ctx.config.get().vm.is_remote())
    .with_cloudflare_tunnel(ctx.config.get().vm.uses_cloudflare_tunnel());
    let mut rx = ctx.bus.subscribe();
    let spinner = ctx.ui.spinner("Running environment checks…");
    let fut = doctor.run_all();
    tokio::pin!(fut);
    let mut events_open = true;
    let checks = loop {
        tokio::select! {
            checks = &mut fut => break checks,
            ev = rx.recv(), if events_open => match ev {
                Ok(AppEvent::DoctorCheck(c)) => {
                    spinner.set_message(format!("{} {}", ui::status_symbol(c.status), c.name));
                }
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => events_open = false,
            },
        }
    };
    spinner.finish_and_clear();
    checks
}
