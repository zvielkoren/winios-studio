//! `winios setup` — install missing dependencies and create the macOS build VM.

use anyhow::Context;
use winios_bootstrap::Installer;
use winios_core::{paths, CheckStatus, DoctorCheck};
use winios_vm_engine::{SetupOptions, VmEngine};

use super::{doctor, interruptible, Interruptible};
use crate::app::AppContext;
use crate::cli::SetupArgs;
use crate::render::RenderOptions;
use crate::ui::Tone;
use crate::{EXIT_FAILURE, EXIT_INTERRUPTED, EXIT_OK};

/// macOS licensing notice, printed by every `winios setup` run.
pub const MACOS_EULA_DISCLAIMER: &str = "\
macOS licensing notice: Apple's macOS EULA only permits running macOS on
Apple-branded hardware. WinIOS Studio never bundles macOS; it only fetches
images from Apple's official recovery servers on your explicit request.
You are responsible for complying with Apple's license terms.";

/// Checks that `Installer::install_missing` can act on.
pub fn fixable_checks(checks: &[DoctorCheck]) -> Vec<DoctorCheck> {
    checks
        .iter()
        .filter(|c| c.status == CheckStatus::Fail && c.auto_fixable)
        .cloned()
        .collect()
}

/// Checks that fail and cannot be fixed automatically.
pub fn manual_failures(checks: &[DoctorCheck]) -> Vec<&DoctorCheck> {
    checks
        .iter()
        .filter(|c| c.status == CheckStatus::Fail && !c.auto_fixable)
        .collect()
}

/// Run `winios setup`.
pub async fn run(ctx: &AppContext, args: &SetupArgs) -> anyhow::Result<u8> {
    let p = ctx.ui.palette();
    for line in MACOS_EULA_DISCLAIMER.lines() {
        ctx.ui.eprintln(p.paint(Tone::Warning, line));
    }
    ctx.ui.eprintln("");

    // 1. Audit.
    let checks = doctor::run_checks(ctx).await;
    doctor::print_report(ctx, &checks);
    ctx.ui.println("");

    // 2. Install what can be installed.
    let fixable = fixable_checks(&checks);
    let mut reboot_required = false;
    let mut install_failed = false;
    if fixable.is_empty() {
        ctx.ui.success("No dependencies need to be installed.");
    } else {
        ctx.ui.eprintln(p.bold(format!(
            "Installing {} missing component(s)…",
            fixable.len()
        )));
        let installer = Installer::new(
            ctx.runner.clone(),
            ctx.bin_dir.clone(),
            Some(ctx.bus.clone()),
        );
        match interruptible(
            ctx,
            RenderOptions::default(),
            installer.install_missing(&checks),
        )
        .await
        {
            Interruptible::Interrupted => {
                ctx.ui.warn("Setup interrupted.");
                return Ok(EXIT_INTERRUPTED);
            }
            Interruptible::Done(Err(err)) => {
                return Err(anyhow::Error::new(err).context("dependency installation failed"));
            }
            Interruptible::Done(Ok(outcomes)) => {
                for o in &outcomes {
                    if o.installed {
                        ctx.ui.success(format!("{}: {}", o.check_id, o.message));
                    } else {
                        install_failed = true;
                        ctx.ui.error(format!("{}: {}", o.check_id, o.message));
                    }
                    reboot_required |= o.reboot_required;
                }
            }
        }
    }

    let manual = manual_failures(&checks);
    if !manual.is_empty() {
        ctx.ui.warn("These problems must be fixed manually:");
        for c in &manual {
            let hint = c
                .fix_hint
                .as_deref()
                .unwrap_or("see `winios doctor` for details");
            ctx.ui.eprintln(format!("  • {}: {hint}", c.name));
        }
    }

    if reboot_required {
        ctx.ui
            .warn("A reboot (or sign-out) is required to finish installing dependencies.");
        ctx.ui
            .eprintln("Restart Windows, then run `winios setup` again to create the macOS VM.");
        return Ok(EXIT_OK);
    }

    if args.skip_vm {
        ctx.ui.note("Skipping macOS VM creation (--skip-vm).");
        return Ok(if install_failed || !manual.is_empty() {
            EXIT_FAILURE
        } else {
            EXIT_OK
        });
    }
    if install_failed || !manual.is_empty() {
        ctx.ui
            .error("Not creating the macOS VM until the problems above are fixed.");
        return Ok(EXIT_FAILURE);
    }

    // 3. Explicit consent before fetching anything from Apple's recovery servers.
    if !args.yes {
        let accepted = ctx
            .ui
            .confirm("Download the macOS recovery image from Apple's servers and create the VM?")
            .await?;
        if !accepted {
            if ctx.ui.is_interactive() {
                ctx.ui.warn("macOS VM creation declined.");
            } else {
                ctx.ui.error("Refusing to download macOS without consent: re-run with `--yes` to accept the notice above.");
            }
            return Ok(EXIT_FAILURE);
        }
    }

    // 4. Create the VM.
    let cache_dir = paths::cache_dir()
        .context("could not determine the cache directory")?
        .join("recovery");
    let engine = VmEngine::new(ctx.runner.clone(), ctx.config.get().vm, ctx.bus.clone());
    let opts = SetupOptions {
        force_redownload: args.redownload,
        cache_dir: Some(cache_dir),
    };
    ctx.ui
        .eprintln(p.bold("Creating the macOS build VM (this can take a while)…"));
    match interruptible(ctx, RenderOptions::default(), engine.setup(opts)).await {
        Interruptible::Interrupted => {
            ctx.ui
                .warn("VM setup interrupted; run `winios setup` again to resume.");
            Ok(EXIT_INTERRUPTED)
        }
        Interruptible::Done(Err(err)) => {
            Err(anyhow::Error::new(err).context("macOS VM setup failed"))
        }
        Interruptible::Done(Ok(())) => {
            ctx.ui
                .success("Setup complete. Start the VM with `winios up`.");
            Ok(EXIT_OK)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(id: &str, status: CheckStatus, auto: bool) -> DoctorCheck {
        DoctorCheck {
            id: id.into(),
            name: id.into(),
            status,
            detail: String::new(),
            fix_hint: None,
            auto_fixable: auto,
        }
    }

    #[test]
    fn partitions_failures() {
        let checks = vec![
            c("a", CheckStatus::Fail, true),
            c("b", CheckStatus::Fail, false),
            c("c", CheckStatus::Warn, true),
            c("d", CheckStatus::Pass, false),
        ];
        let fix: Vec<String> = fixable_checks(&checks).into_iter().map(|c| c.id).collect();
        assert_eq!(fix, vec!["a"]);
        let manual: Vec<&str> = manual_failures(&checks)
            .iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(manual, vec!["b"]);
    }

    #[test]
    fn disclaimer_mentions_eula_and_apple_hardware() {
        assert!(MACOS_EULA_DISCLAIMER.contains("EULA"));
        assert!(MACOS_EULA_DISCLAIMER.contains("Apple-branded hardware"));
    }
}
