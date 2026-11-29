//! `winios` — WinIOS Studio command-line orchestrator.

use std::io::Write;
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use winios_cli::cli::{ConfigArgs, ConfigCommand};
use winios_cli::{app, ui::Ui, AppContext, Cli, Command, ContextOptions, EXIT_FAILURE};

fn main() -> ExitCode {
    let cli = Cli::parse();
    let color = !cli.no_color;

    // `config path` must keep working even when the config file is broken.
    if let Command::Config(ConfigArgs {
        action: ConfigCommand::Path,
    }) = &cli.command
    {
        return match app::resolve_config_path(cli.config.as_deref()) {
            Ok(path) => {
                let mut out = std::io::stdout().lock();
                let _ = writeln!(out, "{}", path.display());
                ExitCode::SUCCESS
            }
            Err(err) => {
                winios_cli::report_error(&Ui::terminal(color), &err);
                ExitCode::from(EXIT_FAILURE)
            }
        };
    }

    let recover_broken_config = matches!(
        cli.command,
        Command::Config(ConfigArgs {
            action: ConfigCommand::Reset
        })
    );
    let ctx = match AppContext::production(ContextOptions {
        config_path: cli.config.clone(),
        color,
        recover_broken_config,
    }) {
        Ok(ctx) => ctx,
        Err(err) => {
            winios_cli::report_error(&Ui::terminal(color), &err);
            return ExitCode::from(EXIT_FAILURE);
        }
    };

    let rust_log = std::env::var("RUST_LOG").ok();
    let directive = winios_cli::tracing_directive(
        cli.verbose,
        rust_log.as_deref(),
        &ctx.config.get().general.log_level,
    );
    winios_cli::init_tracing(&directive, Some(ctx.ui.multi().clone()), color, cli.verbose);

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("winios")
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            winios_cli::report_error(
                &ctx.ui,
                &anyhow::Error::new(err).context("failed to start the async runtime"),
            );
            return ExitCode::from(EXIT_FAILURE);
        }
    };
    let code = runtime.block_on(winios_cli::run_and_report(&cli, &ctx));
    // Do not hang on blocking tasks (e.g. an abandoned stdin prompt).
    runtime.shutdown_timeout(Duration::from_millis(500));
    ExitCode::from(code)
}
