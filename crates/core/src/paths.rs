//! Well-known WinIOS Studio directories.
//!
//! * Roaming config: `%APPDATA%\WinIOS-Studio\config.toml`
//! * Local data / downloaded binaries: `%LOCALAPPDATA%\WinIOS-Studio\bin`
//!
//! On non-Windows hosts (CI, development) the XDG-ish fallbacks
//! `$HOME/.config/WinIOS-Studio` and `$HOME/.local/share/WinIOS-Studio` are used.
//! `WINIOS_CONFIG_DIR` / `WINIOS_DATA_DIR` override both (useful for tests and
//! portable installs).
//!
//! The module also provides pure Windows ⇄ WSL ⇄ Docker Desktop path conversions
//! ([`to_wsl_path`], [`from_wsl_path`], [`to_docker_desktop_path`], ...) and
//! [`shell_quote`] for passing paths through POSIX shells.

use std::path::PathBuf;

use crate::error::{CoreError, Result};

mod wsl;

pub use wsl::{
    from_wsl_path, from_wsl_path_in_distro, from_wsl_path_with_root, shell_quote,
    to_docker_desktop_path, to_wsl_path, to_wsl_path_with_root, wsl_unc_distro,
    DEFAULT_WSL_MOUNT_ROOT, DOCKER_DESKTOP_MOUNT_ROOT,
};

/// Application directory name.
pub const APP_DIR_NAME: &str = "WinIOS-Studio";

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn home_dir() -> Result<PathBuf> {
    env_dir("USERPROFILE")
        .or_else(|| env_dir("HOME"))
        .ok_or_else(|| CoreError::Directory("neither USERPROFILE nor HOME is set".into()))
}

/// `%APPDATA%\WinIOS-Studio` (roaming configuration).
pub fn app_data_dir() -> Result<PathBuf> {
    if let Some(dir) = env_dir("WINIOS_CONFIG_DIR") {
        return Ok(dir);
    }
    match env_dir("APPDATA") {
        Some(d) => Ok(d.join(APP_DIR_NAME)),
        None => Ok(home_dir()?.join(".config").join(APP_DIR_NAME)),
    }
}

/// `%LOCALAPPDATA%\WinIOS-Studio` (machine-local data, caches, binaries).
pub fn local_data_dir() -> Result<PathBuf> {
    if let Some(dir) = env_dir("WINIOS_DATA_DIR") {
        return Ok(dir);
    }
    match env_dir("LOCALAPPDATA") {
        Some(d) => Ok(d.join(APP_DIR_NAME)),
        None => Ok(home_dir()?.join(".local").join("share").join(APP_DIR_NAME)),
    }
}

/// `%LOCALAPPDATA%\WinIOS-Studio\bin` — downloaded Win32 tool binaries.
pub fn bin_dir() -> Result<PathBuf> {
    Ok(local_data_dir()?.join("bin"))
}

/// `%LOCALAPPDATA%\WinIOS-Studio\cache` — downloads, recovery images, build caches.
pub fn cache_dir() -> Result<PathBuf> {
    Ok(local_data_dir()?.join("cache"))
}

/// `%LOCALAPPDATA%\WinIOS-Studio\cache\ddi` — iOS developer disk images, one
/// folder per iOS version (`16.7\DeveloperDiskImage.dmg` + `.signature`), used to
/// enable USB screenshots.
pub fn ddi_dir() -> Result<PathBuf> {
    Ok(cache_dir()?.join("ddi"))
}

/// `%LOCALAPPDATA%\WinIOS-Studio\logs`.
pub fn logs_dir() -> Result<PathBuf> {
    Ok(local_data_dir()?.join("logs"))
}

/// `%APPDATA%\WinIOS-Studio\config.toml`.
pub fn config_file() -> Result<PathBuf> {
    Ok(app_data_dir()?.join("config.toml"))
}
