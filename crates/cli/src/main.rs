//! `winios` — WinIOS Studio command-line orchestrator.

use clap::Parser;

/// WinIOS Studio CLI.
#[derive(Debug, Parser)]
#[command(name = "winios", version, about = "Build, sign, deploy and debug iOS apps from Windows 11")]
struct Cli {}

fn main() -> anyhow::Result<()> {
    let _cli = Cli::parse();
    Ok(())
}
