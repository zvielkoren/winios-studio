//! `winios deploy` — build → sign → attach → install (→ launch).

use std::path::PathBuf;

use winios_core::SigningMode;
use winios_signer::Signer;
use winios_usb_bridge::UsbBridge;

use super::{build, interruptible, Interruptible};
use crate::app::AppContext;
use crate::cli::DeployArgs;
use crate::render::RenderOptions;
use crate::{EXIT_INTERRUPTED, EXIT_OK};

/// Where the IPA to deploy comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpaSource {
    /// An explicit `--ipa` path.
    Explicit(PathBuf),
    /// The last recorded build (`--no-build`).
    LastBuild,
    /// Build now.
    Build,
}

/// Decide the IPA source from the flags.
pub fn ipa_source(args: &DeployArgs) -> IpaSource {
    match (&args.ipa, args.no_build) {
        (Some(p), _) => IpaSource::Explicit(p.clone()),
        (None, true) => IpaSource::LastBuild,
        (None, false) => IpaSource::Build,
    }
}

/// `winios deploy`.
pub async fn run(ctx: &AppContext, args: &DeployArgs) -> anyhow::Result<u8> {
    let cfg = ctx.config.get();
    let p = ctx.ui.palette();

    // 1. Obtain the IPA.
    let (ipa, mut bundle_id) = match ipa_source(args) {
        IpaSource::Explicit(path) => {
            if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
                anyhow::bail!("IPA not found: {}", path.display());
            }
            (path, None)
        }
        IpaSource::LastBuild => match build::load_last_build(&ctx.state_dir).await? {
            Some(a) => {
                ctx.ui
                    .note(format!("Using last build {}", a.ipa_path.display()));
                (a.ipa_path, a.bundle_id)
            }
            None => anyhow::bail!(
                "no previous build recorded — run `winios build` first or pass `--ipa <path>`"
            ),
        },
        IpaSource::Build => match build::run_build(ctx, &args.build, args.quiet).await? {
            Some(a) => {
                ctx.ui.success(format!("Built {}", a.ipa_path.display()));
                (a.ipa_path, a.bundle_id)
            }
            None => {
                ctx.ui.warn("Deploy interrupted during build.");
                return Ok(EXIT_INTERRUPTED);
            }
        },
    };

    // 2. Sign.
    let ipa = if cfg.signing.mode == SigningMode::None {
        ctx.ui
            .note("Signing disabled (signing.mode = none); installing as-is.");
        ipa
    } else {
        ctx.ui.eprintln(p.bold("Signing…"));
        let signer = Signer::new(
            ctx.runner.clone(),
            cfg.signing.clone(),
            cfg.vm.clone(),
            ctx.bus.clone(),
        );
        match interruptible(ctx, RenderOptions::default(), signer.sign(&ipa)).await {
            Interruptible::Interrupted => return Ok(EXIT_INTERRUPTED),
            Interruptible::Done(Err(err)) => {
                return Err(anyhow::Error::new(err).context("code signing failed"))
            }
            Interruptible::Done(Ok(signed)) => {
                ctx.ui
                    .success(format!("Signed {}", signed.ipa_path.display()));
                if signed.bundle_id.is_some() {
                    bundle_id = signed.bundle_id;
                }
                signed.ipa_path
            }
        }
    };

    // 3. Attach the iPhone to WSL2 (best effort: it may already be attached).
    let bridge = UsbBridge::new(
        ctx.runner.clone(),
        cfg.usb.clone(),
        cfg.general.clone(),
        ctx.bus.clone(),
    );
    match interruptible(ctx, RenderOptions::default(), bridge.attach_iphones()).await {
        Interruptible::Interrupted => return Ok(EXIT_INTERRUPTED),
        Interruptible::Done(Ok(devs)) if !devs.is_empty() => {
            ctx.ui.note(format!(
                "Attached {} Apple USB device(s) to WSL2",
                devs.len()
            ));
        }
        Interruptible::Done(Ok(_)) => {}
        Interruptible::Done(Err(err)) => ctx.ui.warn(format!("USB attach skipped: {err}")),
    }

    // 4. Install.
    ctx.ui
        .eprintln(p.bold(format!("Installing {}…", ipa.display())));
    let udid = args.udid.as_deref();
    match interruptible(
        ctx,
        RenderOptions::default(),
        bridge.install_ipa(udid, &ipa),
    )
    .await
    {
        Interruptible::Interrupted => return Ok(EXIT_INTERRUPTED),
        Interruptible::Done(Err(err)) => {
            return Err(anyhow::Error::new(err).context("installation failed"))
        }
        Interruptible::Done(Ok(())) => ctx.ui.success(format!(
            "Installed on {}",
            udid.unwrap_or("the connected device")
        )),
    }

    // 5. Launch.
    if args.launch {
        let bundle = cfg.signing.bundle_id_override.clone().or(bundle_id);
        match bundle {
            Some(b) => match bridge.launch_app(udid, &b).await {
                Ok(()) => ctx.ui.success(format!("Launched {b}")),
                Err(err) => ctx.ui.warn(format!("Could not launch {b}: {err}")),
            },
            None => ctx
                .ui
                .warn("Cannot launch: bundle id unknown (set signing.bundleIdOverride)."),
        }
    }
    Ok(EXIT_OK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_ipa_source() {
        let mut a = DeployArgs::default();
        assert_eq!(ipa_source(&a), IpaSource::Build);
        a.no_build = true;
        assert_eq!(ipa_source(&a), IpaSource::LastBuild);
        a.ipa = Some(PathBuf::from("x.ipa"));
        assert_eq!(ipa_source(&a), IpaSource::Explicit(PathBuf::from("x.ipa")));
    }
}
