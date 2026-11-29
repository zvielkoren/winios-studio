//! `winios hot-reload [--restart]`.

use winios_build_pipeline::BuildPipeline;

use crate::app::AppContext;
use crate::cli::HotReloadArgs;
use crate::EXIT_OK;

/// `winios hot-reload`.
pub async fn run(ctx: &AppContext, args: &HotReloadArgs) -> anyhow::Result<u8> {
    let cfg = ctx.config.get();
    let pipeline = BuildPipeline::new(ctx.runner.clone(), cfg.build, cfg.vm, ctx.bus.clone());
    let spinner = ctx.ui.spinner(if args.restart {
        "Hot restarting…"
    } else {
        "Hot reloading…"
    });
    let result = if args.restart {
        pipeline.hot_restart().await
    } else {
        pipeline.hot_reload().await
    };
    spinner.finish_and_clear();
    let what = if args.restart {
        "Hot restart"
    } else {
        "Hot reload"
    };
    result.map_err(|e| anyhow::Error::new(e).context(format!("{what} failed")))?;
    ctx.ui.success(format!("{what} complete"));
    Ok(EXIT_OK)
}
