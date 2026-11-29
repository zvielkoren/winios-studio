//! Application context shared by every command.

use std::path::{Path, PathBuf};

use anyhow::Context;
use winios_core::{paths, ConfigManager, EventBus, SharedRunner, TokioCommandRunner};

use crate::ui::Ui;

/// Everything a command needs: configuration, the process runner, the event bus
/// and the terminal.
#[derive(Debug, Clone)]
pub struct AppContext {
    /// Persistent configuration.
    pub config: ConfigManager,
    /// Runner used for every external process.
    pub runner: SharedRunner,
    /// Event bus all library crates publish to.
    pub bus: EventBus,
    /// Directory with downloaded Win32 tool binaries.
    pub bin_dir: PathBuf,
    /// Directory where the CLI keeps small state files (e.g. the last build).
    pub state_dir: PathBuf,
    /// Terminal / output handle.
    pub ui: Ui,
}

/// Options for [`AppContext::production`].
#[derive(Debug, Clone, Default)]
pub struct ContextOptions {
    /// Explicit config file (`--config`); defaults to `%APPDATA%\WinIOS-Studio\config.toml`.
    pub config_path: Option<PathBuf>,
    /// Emit ANSI colors.
    pub color: bool,
    /// If the config file cannot be parsed, move it aside to `config.toml.bak` and
    /// start from defaults (used by `winios config reset`).
    pub recover_broken_config: bool,
}

/// Resolve the config file path (`--config` or the default location).
pub fn resolve_config_path(explicit: Option<&Path>) -> anyhow::Result<PathBuf> {
    match explicit {
        Some(p) => Ok(p.to_path_buf()),
        None => paths::config_file().context("could not determine the config file location"),
    }
}

/// Load the config, optionally recovering from an unparseable file.
pub fn load_config(path: &Path, recover_broken: bool) -> anyhow::Result<ConfigManager> {
    match ConfigManager::load_from(path) {
        Ok(cfg) => Ok(cfg),
        Err(err) if recover_broken && path.exists() => {
            let backup = path.with_extension("toml.bak");
            std::fs::rename(path, &backup).with_context(|| {
                format!(
                    "config is unreadable ({err}) and could not be moved to {}",
                    backup.display()
                )
            })?;
            tracing::warn!(backup = %backup.display(), "moved unreadable config aside");
            ConfigManager::load_from(path).context("failed to load default configuration")
        }
        Err(err) => Err(anyhow::Error::new(err).context(format!(
            "failed to load config {} (fix it, or run `winios config reset`)",
            path.display()
        ))),
    }
}

impl AppContext {
    /// Production context: real processes (also searching the WinIOS bin dir),
    /// real terminal output.
    pub fn production(options: ContextOptions) -> anyhow::Result<Self> {
        let config_path = resolve_config_path(options.config_path.as_deref())?;
        let config = load_config(&config_path, options.recover_broken_config)?;
        let bin_dir = match config.get().general.bin_dir {
            Some(dir) => dir,
            None => paths::bin_dir().context("could not determine the WinIOS bin directory")?,
        };
        let state_dir = paths::local_data_dir()
            .context("could not determine the WinIOS data directory")?
            .join("state");
        let runner = TokioCommandRunner::with_extra_paths(vec![bin_dir.clone()]).shared();
        Ok(Self {
            config,
            runner,
            bus: EventBus::default(),
            bin_dir,
            state_dir,
            ui: Ui::terminal(options.color),
        })
    }

    /// Context with an injected runner and config path, capturing all output
    /// in memory (see [`Ui::captured`]). Intended for tests.
    pub fn with_runner(
        runner: SharedRunner,
        config_path: impl Into<PathBuf>,
    ) -> anyhow::Result<Self> {
        let config_path = config_path.into();
        let config = load_config(&config_path, false)?;
        let base = config_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let bin_dir = config
            .get()
            .general
            .bin_dir
            .unwrap_or_else(|| base.join("bin"));
        Ok(Self {
            config,
            runner,
            bus: EventBus::default(),
            bin_dir,
            state_dir: base.join("state"),
            ui: Ui::captured(),
        })
    }

    /// Replace the UI handle (builder style).
    pub fn with_ui(mut self, ui: Ui) -> Self {
        self.ui = ui;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winios_core::process::mock::MockCommandRunner;

    #[test]
    fn test_context_uses_temp_paths() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let ctx = AppContext::with_runner(MockCommandRunner::new().shared(), &path).unwrap();
        assert_eq!(ctx.config.path(), path.as_path());
        assert_eq!(ctx.bin_dir, dir.path().join("bin"));
        assert_eq!(ctx.state_dir, dir.path().join("state"));
    }

    #[test]
    fn broken_config_is_reported_or_recovered() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "vm = [[[ not toml").unwrap();
        let err = load_config(&path, false).unwrap_err();
        assert!(format!("{err:#}").contains("config reset"));
        let cfg = load_config(&path, true).unwrap();
        assert_eq!(cfg.get(), winios_core::AppConfig::default());
        assert!(dir.path().join("config.toml.bak").exists());
    }
}
