//! Update check / install commands (GitHub Releases via `winios-updater`).
//!
//! * `check_for_updates(force)` — returns `None` when an automatic check is not
//!   due (`updates.checkOnStartup` off, or checked within
//!   `updates.checkIntervalHours`); `force = true` always checks.
//! * `install_update()` — re-checks, downloads the installer with SHA-256
//!   verification (progress as `installProgress` events, component
//!   [`UPDATE_COMPONENT`]), starts it and exits the app so files can be replaced.
//! * `skip_update(version)` — persist `updates.skippedVersion`.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tauri::{AppHandle, State};
use winios_core::{AppConfig, AppEvent, CommandSpec, EventBus, InstallProgress, UpdateConfig};
use winios_updater::{
    default_download_dir, should_auto_check, UpdateChecker, UpdateState, UpdateStatus,
};

use crate::error::{CommandError, CommandResult};
use crate::state::AppState;

/// `InstallProgress.component` used for app updates.
pub const UPDATE_COMPONENT: &str = "app-update";

/// Guards against concurrent installs.
#[derive(Debug, Default)]
pub struct UpdateGuard(AtomicBool);

fn checker(cfg: UpdateConfig) -> CommandResult<UpdateChecker> {
    Ok(UpdateChecker::new(
        winios_updater::pinned(cfg),
        env!("CARGO_PKG_VERSION"),
    )?)
}

async fn record(status: &UpdateStatus) {
    let Ok(path) = UpdateState::default_path() else {
        return;
    };
    let state = UpdateState {
        last_checked: Some(status.checked_at),
        last_seen_version: status.latest.as_ref().map(|r| r.version.clone()),
    };
    if let Err(err) = state.save(&path).await {
        tracing::debug!(%err, "could not persist update state");
    }
}

/// Whether an automatic check should run now.
async fn auto_check_due(cfg: &UpdateConfig) -> bool {
    let state = match UpdateState::default_path() {
        Ok(p) => UpdateState::load(&p).await,
        Err(_) => UpdateState::default(),
    };
    should_auto_check(&state, cfg, chrono::Utc::now())
}

fn progress(bus: &EventBus, message: impl Into<String>, percent: Option<f32>, done: bool) {
    bus.publish(AppEvent::InstallProgress(InstallProgress {
        component: UPDATE_COMPONENT.into(),
        message: message.into(),
        percent,
        done,
    }));
}

/// Percentage of `done` out of `total`, rounded to 0.1.
pub fn percent(done: u64, total: Option<u64>) -> Option<f32> {
    let total = total.filter(|t| *t > 0)?;
    let p = (done.min(total) as f64 / total as f64) * 100.0;
    Some(((p * 10.0).round() / 10.0) as f32)
}

/// `cmd /C start "" <installer>`: start the installer detached from the app.
pub fn launch_spec(installer: &Path) -> CommandResult<CommandSpec> {
    let s = installer.to_string_lossy();
    if s.chars()
        .any(|c| matches!(c, '&' | '|' | '<' | '>' | '^' | '%' | '"' | '\n' | '\r'))
    {
        return Err(CommandError::invalid_argument(format!(
            "refusing to launch an installer from a path with shell metacharacters: {s}"
        )));
    }
    Ok(CommandSpec::new("cmd")
        .args(["/C", "start", ""])
        .arg(s.into_owned()))
}

/// Check GitHub Releases for a newer version.
#[tauri::command]
pub async fn check_for_updates(
    state: State<'_, AppState>,
    force: bool,
) -> CommandResult<Option<UpdateStatus>> {
    let cfg = state.config.get().updates;
    if !force && !auto_check_due(&cfg).await {
        return Ok(None);
    }
    let status = checker(cfg)?.check().await?;
    record(&status).await;
    Ok(Some(status))
}

/// Download, verify and start the latest installer, then quit the app.
#[tauri::command]
pub async fn install_update(
    app: AppHandle,
    state: State<'_, AppState>,
    guard: State<'_, UpdateGuard>,
) -> CommandResult<UpdateStatus> {
    if guard.0.swap(true, Ordering::SeqCst) {
        return Err(CommandError::busy("an update is already being installed"));
    }
    let result = install(&app, &state).await;
    if result.is_err() {
        guard.0.store(false, Ordering::SeqCst);
    }
    result
}

async fn install(app: &AppHandle, state: &AppState) -> CommandResult<UpdateStatus> {
    let bus = state.bus.clone();
    let checker = checker(state.config.get().updates)?;
    progress(&bus, "Checking for the latest release…", None, false);
    let status = checker.check().await?;
    record(&status).await;
    if !status.update_available {
        progress(&bus, "Already up to date", Some(100.0), true);
        return Ok(status);
    }
    let installer = status
        .latest
        .as_ref()
        .and_then(|r| r.installer.clone())
        .ok_or_else(|| {
            CommandError::new("noInstaller", "the latest release has no Windows installer")
        })?;
    let dir = default_download_dir()?;
    let progress_bus = bus.clone();
    let mut last = -1.0f32;
    let name = installer.name.clone();
    let file = checker
        .download_installer(&installer, &dir, move |done, total| {
            let pct = percent(done, total);
            // Publish at most every whole percent.
            let bucket = pct.map_or(-1.0, f32::floor);
            if bucket > last || done == 0 {
                last = bucket;
                progress(&progress_bus, format!("Downloading {name}"), pct, false);
            }
        })
        .await?;
    progress(&bus, "Installer verified — starting it", Some(100.0), false);
    state.runner.run_checked(&launch_spec(&file)?).await?;
    progress(
        &bus,
        "Installer started; WinIOS Studio will close",
        Some(100.0),
        true,
    );
    tracing::info!(installer = %file.display(), "update installer launched; exiting");
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        handle.exit(0);
    });
    Ok(status)
}

/// Stop prompting for `version` (empty string clears the skip).
#[tauri::command]
pub async fn skip_update(state: State<'_, AppState>, version: String) -> CommandResult<AppConfig> {
    let manager = state.config.clone();
    let skipped = Some(version.trim().to_string()).filter(|v| !v.is_empty());
    tokio::task::spawn_blocking(move || manager.update(|c| c.updates.skipped_version = skipped))
        .await??;
    Ok(state.config.get())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    #[test]
    fn percent_math() {
        assert_eq!(percent(0, Some(200)), Some(0.0));
        assert_eq!(percent(50, Some(200)), Some(25.0));
        assert_eq!(percent(300, Some(200)), Some(100.0));
        assert_eq!(percent(5, None), None);
        assert_eq!(percent(5, Some(0)), None);
    }

    #[test]
    fn launch_spec_is_detached_and_safe() {
        let spec = launch_spec(Path::new(r"C:\Users\u\AppData\Local\WinIOS-Studio\cache\updates\WinIOS Studio_0.2.0_x64-setup.exe")).unwrap();
        assert_eq!(spec.program, "cmd");
        assert_eq!(spec.args[..3], ["/C", "start", ""]);
        assert!(spec.args[3].ends_with("x64-setup.exe"));
        assert!(launch_spec(Path::new(r"C:\a&b.exe")).is_err());
    }
}
