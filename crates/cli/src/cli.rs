//! Command-line grammar (clap v4 derive).

use std::path::PathBuf;

use clap::{ArgAction, Args, Parser, Subcommand, ValueEnum};
use winios_core::LogLevel;

/// WinIOS Studio CLI — build, sign, deploy, mirror and debug iOS apps from Windows 11.
#[derive(Debug, Parser)]
#[command(
    name = "winios",
    version,
    about = "Build, sign, deploy and debug iOS apps from Windows 11",
    long_about = None,
    propagate_version = true,
    arg_required_else_help = true
)]
pub struct Cli {
    /// Use this config file instead of %APPDATA%\WinIOS-Studio\config.toml.
    #[arg(long, global = true, env = "WINIOS_CONFIG", value_name = "PATH")]
    pub config: Option<PathBuf>,

    /// Increase log verbosity (-v info, -vv debug, -vvv trace). `RUST_LOG` overrides.
    #[arg(short, long, global = true, action = ArgAction::Count)]
    pub verbose: u8,

    /// Disable colored output (also honoured via the `NO_COLOR` environment variable).
    #[arg(long, global = true, env = "NO_COLOR")]
    pub no_color: bool,

    /// Subcommand to run.
    #[command(subcommand)]
    pub command: Command,
}

/// Top-level subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Audit this machine (virtualization, WSL2, Docker, usbipd-win, libimobiledevice, ...).
    Doctor(DoctorArgs),
    /// Install missing dependencies and create the macOS build VM.
    Setup(SetupArgs),
    /// Start the macOS build VM.
    Up,
    /// Stop the macOS build VM.
    Down,
    /// Show VM state and resource usage.
    Status(StatusArgs),
    /// Build the iOS / Flutter project inside the macOS VM.
    Build(BuildArgs),
    /// Build, sign and install the app on a connected iPhone.
    Deploy(DeployArgs),
    /// Trigger a Flutter hot reload (or hot restart) in the running session.
    HotReload(HotReloadArgs),
    /// List USB devices (usbipd) and connected iOS devices.
    Devices(DevicesArgs),
    /// Stream the device syslog with filtering and audio-metric rendering.
    Logs(LogsArgs),
    /// Start screen mirroring and show live status (video is rendered by the desktop app).
    Mirror(MirrorArgs),
    /// Inspect or change the persistent configuration.
    Config(ConfigArgs),
    /// Check GitHub Releases for a newer WinIOS Studio and optionally download the installer.
    Update(UpdateArgs),
}

/// `winios update`
#[derive(Debug, Clone, Default, Args)]
pub struct UpdateArgs {
    /// Print the result as JSON.
    #[arg(long)]
    pub json: bool,
    /// Include prereleases regardless of `updates.channel`.
    #[arg(long)]
    pub prerelease: bool,
    /// Download and verify the installer (into the updates cache, or `--dir`).
    #[arg(long)]
    pub download: bool,
    /// Download directory for `--download`.
    #[arg(long, value_name = "DIR", requires = "download")]
    pub dir: Option<std::path::PathBuf>,
    /// Start the verified installer after downloading (implies `--download`).
    #[arg(long)]
    pub install: bool,
}

/// `winios doctor`
#[derive(Debug, Clone, Default, Args)]
pub struct DoctorArgs {
    /// Print the checks as JSON.
    #[arg(long)]
    pub json: bool,
}

/// `winios setup`
#[derive(Debug, Clone, Default, Args)]
pub struct SetupArgs {
    /// Accept the macOS licensing notice and proceed without interactive confirmation.
    #[arg(short, long)]
    pub yes: bool,
    /// Only install host dependencies; do not create the macOS VM.
    #[arg(long)]
    pub skip_vm: bool,
    /// Re-download the macOS recovery image even if it is cached.
    #[arg(long)]
    pub redownload: bool,
}

/// `winios status`
#[derive(Debug, Clone, Args)]
pub struct StatusArgs {
    /// Print JSON (newline-delimited events with `--watch`).
    #[arg(long)]
    pub json: bool,
    /// Keep running and show live resource usage until Ctrl-C.
    #[arg(short, long)]
    pub watch: bool,
    /// Sampling interval for `--watch`, in seconds.
    #[arg(long, default_value_t = 2, value_name = "SECS", value_parser = clap::value_parser!(u64).range(1..=3600))]
    pub interval: u64,
}

/// Options shared by `build` and `deploy`.
#[derive(Debug, Clone, Default, Args)]
pub struct BuildOpts {
    /// Build a native Xcode project (`xcodebuild`) instead of Flutter.
    #[arg(long)]
    pub xcode: bool,
    /// Release configuration.
    #[arg(long, conflicts_with = "profile")]
    pub release: bool,
    /// Profile configuration.
    #[arg(long)]
    pub profile: bool,
    /// Project directory on the Windows host (defaults to `build.projectDir`).
    #[arg(long, value_name = "DIR")]
    pub project: Option<PathBuf>,
    /// Clean before building.
    #[arg(long)]
    pub clean: bool,
}

/// `winios build`
#[derive(Debug, Clone, Default, Args)]
pub struct BuildArgs {
    /// Build options.
    #[command(flatten)]
    pub opts: BuildOpts,
    /// Hide the streamed build log (progress only).
    #[arg(short, long)]
    pub quiet: bool,
    /// Print the resulting artifact as JSON.
    #[arg(long)]
    pub json: bool,
}

/// `winios deploy`
#[derive(Debug, Clone, Default, Args)]
pub struct DeployArgs {
    /// Deploy this `.ipa` instead of building.
    #[arg(long, value_name = "PATH")]
    pub ipa: Option<PathBuf>,
    /// Target device UDID (defaults to the first connected device).
    #[arg(long, value_name = "UDID")]
    pub udid: Option<String>,
    /// Skip the build and deploy the most recent build artifact.
    #[arg(long, conflicts_with = "ipa")]
    pub no_build: bool,
    /// Launch the app after installing it.
    #[arg(long)]
    pub launch: bool,
    /// Hide the streamed build log (progress only).
    #[arg(short, long)]
    pub quiet: bool,
    /// Build options (ignored with `--ipa` / `--no-build`).
    #[command(flatten)]
    pub build: BuildOpts,
}

/// `winios hot-reload`
#[derive(Debug, Clone, Default, Args)]
pub struct HotReloadArgs {
    /// Perform a hot restart instead of a hot reload.
    #[arg(long)]
    pub restart: bool,
}

/// `winios devices`
#[derive(Debug, Clone, Default, Args)]
pub struct DevicesArgs {
    /// Print JSON.
    #[arg(long)]
    pub json: bool,
}

/// Minimum syslog severity accepted by `winios logs --level`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum LevelArg {
    /// Debug and above (everything).
    Debug,
    /// Info and above.
    Info,
    /// Notice and above.
    Notice,
    /// Warning and above.
    Warning,
    /// Error and above.
    Error,
    /// Faults only.
    Fault,
}

impl From<LevelArg> for LogLevel {
    fn from(value: LevelArg) -> Self {
        match value {
            LevelArg::Debug => LogLevel::Debug,
            LevelArg::Info => LogLevel::Info,
            LevelArg::Notice => LogLevel::Notice,
            LevelArg::Warning => LogLevel::Warning,
            LevelArg::Error => LogLevel::Error,
            LevelArg::Fault => LogLevel::Fault,
        }
    }
}

/// `winios logs`
#[derive(Debug, Clone, Default, Args)]
pub struct LogsArgs {
    /// Regex matched against the message (matches are highlighted).
    #[arg(short, long, value_name = "REGEX")]
    pub filter: Option<String>,
    /// Only show this process (defaults to `telemetry.processFilter`).
    #[arg(short, long, value_name = "NAME", conflicts_with = "all_processes")]
    pub process: Option<String>,
    /// Show every process, ignoring `telemetry.processFilter`.
    #[arg(long)]
    pub all_processes: bool,
    /// Minimum severity.
    #[arg(short, long, value_enum, value_name = "LEVEL")]
    pub level: Option<LevelArg>,
    /// Device UDID (defaults to the first connected device).
    #[arg(long, value_name = "UDID")]
    pub udid: Option<String>,
    /// Render audio/DSP telemetry frames as a live dB meter instead of raw lines.
    #[arg(long)]
    pub audio: bool,
    /// Print newline-delimited JSON.
    #[arg(long)]
    pub json: bool,
}

/// `winios mirror`
#[derive(Debug, Clone, Default, Args)]
pub struct MirrorArgs {
    /// Device UDID (defaults to the first connected device).
    #[arg(long, value_name = "UDID")]
    pub udid: Option<String>,
}

/// `winios config`
#[derive(Debug, Clone, Args)]
pub struct ConfigArgs {
    /// Config action.
    #[command(subcommand)]
    pub action: ConfigCommand,
}

/// `winios config <action>`
#[derive(Debug, Clone, Subcommand)]
pub enum ConfigCommand {
    /// Print the effective configuration.
    Show {
        /// Print JSON instead of TOML.
        #[arg(long)]
        json: bool,
    },
    /// Print the path of the config file.
    Path,
    /// Print a single value by dotted camelCase key (e.g. `vm.ramGb`).
    Get {
        /// Dotted key, e.g. `vm.ramGb`.
        key: String,
    },
    /// Set a value by dotted camelCase key, e.g. `winios config set vm.ramGb 12`.
    Set {
        /// Dotted key, e.g. `vm.ramGb`.
        key: String,
        /// New value (`null` clears optional values; lists accept JSON or comma-separated).
        #[arg(allow_hyphen_values = true)]
        value: String,
    },
    /// Restore the default configuration.
    Reset,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn parse(args: &[&str]) -> Cli {
        let mut full = vec!["winios"];
        full.extend_from_slice(args);
        Cli::try_parse_from(full).unwrap()
    }

    #[test]
    fn clap_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn no_args_is_an_error() {
        assert!(Cli::try_parse_from(["winios"]).is_err());
    }

    #[test]
    fn parses_doctor() {
        let cli = parse(&["doctor", "--json"]);
        assert!(matches!(
            cli.command,
            Command::Doctor(DoctorArgs { json: true })
        ));
        let cli = parse(&["doctor"]);
        assert!(matches!(
            cli.command,
            Command::Doctor(DoctorArgs { json: false })
        ));
    }

    #[test]
    fn parses_globals() {
        let cli = parse(&["-vv", "--no-color", "--config", "C:\\tmp\\c.toml", "up"]);
        assert_eq!(cli.verbose, 2);
        assert!(cli.no_color);
        assert_eq!(cli.config, Some(PathBuf::from("C:\\tmp\\c.toml")));
        assert!(matches!(cli.command, Command::Up));
        // Globals are accepted after the subcommand too.
        let cli = parse(&["down", "-v"]);
        assert_eq!(cli.verbose, 1);
        assert!(matches!(cli.command, Command::Down));
    }

    #[test]
    fn parses_setup() {
        let cli = parse(&["setup", "--yes", "--skip-vm"]);
        match cli.command {
            Command::Setup(a) => {
                assert!(a.yes && a.skip_vm && !a.redownload);
            }
            other => panic!("unexpected {other:?}"),
        }
        let cli = parse(&["setup", "-y", "--redownload"]);
        assert!(matches!(
            cli.command,
            Command::Setup(SetupArgs {
                yes: true,
                redownload: true,
                ..
            })
        ));
    }

    #[test]
    fn parses_status() {
        match parse(&["status", "--json", "--watch", "--interval", "5"]).command {
            Command::Status(a) => {
                assert!(a.json && a.watch);
                assert_eq!(a.interval, 5);
            }
            other => panic!("unexpected {other:?}"),
        }
        match parse(&["status"]).command {
            Command::Status(a) => assert_eq!(a.interval, 2),
            other => panic!("unexpected {other:?}"),
        }
        assert!(Cli::try_parse_from(["winios", "status", "--interval", "0"]).is_err());
    }

    #[test]
    fn parses_build() {
        match parse(&[
            "build",
            "--xcode",
            "--release",
            "--project",
            "C:\\src\\app",
            "--clean",
        ])
        .command
        {
            Command::Build(a) => {
                assert!(a.opts.xcode && a.opts.release && a.opts.clean && !a.opts.profile);
                assert_eq!(a.opts.project, Some(PathBuf::from("C:\\src\\app")));
            }
            other => panic!("unexpected {other:?}"),
        }
        match parse(&["build", "--profile", "-q", "--json"]).command {
            Command::Build(a) => assert!(a.opts.profile && a.quiet && a.json),
            other => panic!("unexpected {other:?}"),
        }
        assert!(Cli::try_parse_from(["winios", "build", "--release", "--profile"]).is_err());
    }

    #[test]
    fn parses_deploy() {
        match parse(&["deploy", "--ipa", "app.ipa", "--udid", "abc", "--launch"]).command {
            Command::Deploy(a) => {
                assert_eq!(a.ipa, Some(PathBuf::from("app.ipa")));
                assert_eq!(a.udid.as_deref(), Some("abc"));
                assert!(a.launch && !a.no_build);
            }
            other => panic!("unexpected {other:?}"),
        }
        match parse(&["deploy", "--no-build", "--release"]).command {
            Command::Deploy(a) => assert!(a.no_build && a.build.release),
            other => panic!("unexpected {other:?}"),
        }
        assert!(Cli::try_parse_from(["winios", "deploy", "--ipa", "x.ipa", "--no-build"]).is_err());
    }

    #[test]
    fn parses_hot_reload() {
        assert!(matches!(
            parse(&["hot-reload"]).command,
            Command::HotReload(HotReloadArgs { restart: false })
        ));
        assert!(matches!(
            parse(&["hot-reload", "--restart"]).command,
            Command::HotReload(HotReloadArgs { restart: true })
        ));
    }

    #[test]
    fn parses_devices() {
        assert!(matches!(
            parse(&["devices", "--json"]).command,
            Command::Devices(DevicesArgs { json: true })
        ));
    }

    #[test]
    fn parses_logs() {
        let cli = parse(&[
            "logs",
            "--filter",
            "Peak.*dB",
            "--process",
            "Runner",
            "--level",
            "warning",
            "--udid",
            "u1",
            "--audio",
            "--json",
        ]);
        match cli.command {
            Command::Logs(a) => {
                assert_eq!(a.filter.as_deref(), Some("Peak.*dB"));
                assert_eq!(a.process.as_deref(), Some("Runner"));
                assert_eq!(a.level, Some(LevelArg::Warning));
                assert_eq!(a.udid.as_deref(), Some("u1"));
                assert!(a.audio && a.json);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(Cli::try_parse_from(["winios", "logs", "--level", "loud"]).is_err());
        assert!(
            Cli::try_parse_from(["winios", "logs", "--process", "A", "--all-processes"]).is_err()
        );
        assert_eq!(LogLevel::from(LevelArg::Fault), LogLevel::Fault);
    }

    #[test]
    fn parses_mirror() {
        match parse(&["update", "--install", "--prerelease"]).command {
            Command::Update(a) => assert!(a.install && a.prerelease && !a.download),
            other => panic!("unexpected {other:?}"),
        }
        assert!(Cli::try_parse_from(["winios", "update", "--dir", "x"]).is_err());
        match parse(&["update", "--download", "--dir", "C:\tmp", "--json"]).command {
            Command::Update(a) => assert!(a.download && a.json && a.dir.is_some()),
            other => panic!("unexpected {other:?}"),
        }
        match parse(&["mirror", "--udid", "0000"]).command {
            Command::Mirror(a) => assert_eq!(a.udid.as_deref(), Some("0000")),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn parses_config() {
        assert!(matches!(
            parse(&["config", "show"]).command,
            Command::Config(ConfigArgs {
                action: ConfigCommand::Show { json: false }
            })
        ));
        assert!(matches!(
            parse(&["config", "path"]).command,
            Command::Config(ConfigArgs {
                action: ConfigCommand::Path
            })
        ));
        assert!(matches!(
            parse(&["config", "reset"]).command,
            Command::Config(ConfigArgs {
                action: ConfigCommand::Reset
            })
        ));
        match parse(&["config", "set", "telemetry.defaultThresholdDb", "-25.5"]).command {
            Command::Config(ConfigArgs {
                action: ConfigCommand::Set { key, value },
            }) => {
                assert_eq!(key, "telemetry.defaultThresholdDb");
                assert_eq!(value, "-25.5");
            }
            other => panic!("unexpected {other:?}"),
        }
        match parse(&["config", "get", "vm.ramGb"]).command {
            Command::Config(ConfigArgs {
                action: ConfigCommand::Get { key },
            }) => assert_eq!(key, "vm.ramGb"),
            other => panic!("unexpected {other:?}"),
        }
        assert!(Cli::try_parse_from(["winios", "config", "set", "vm.ramGb"]).is_err());
    }
}
