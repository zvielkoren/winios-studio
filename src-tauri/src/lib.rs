//! # WinIOS Studio — Tauri v2 backend
//!
//! Composes every library crate behind `#[tauri::command]`s and forwards the
//! shared [`winios_core::EventBus`] to the webview.
//!
//! * [`state`] — [`state::AppState`] (config, runner, bus, engines, syslog /
//!   mirror handles, threshold, shutdown token).
//! * [`commands`] — IPC command handlers.
//! * [`events`] — bus → `app-event` / `app-event-batch` forwarding.
//! * [`mirror`] — mirror frames → `tauri::ipc::Channel`.
//! * [`export`] — syslog export rendering.
//! * [`error`] — [`error::CommandError`] (`{ kind, message }`).
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod commands;
pub mod error;
pub mod events;
pub mod export;
pub mod guided;
pub mod mirror;
pub mod state;
pub mod updates;

use tauri::{Manager, RunEvent};
use tracing_subscriber::EnvFilter;
use winios_core::AppEvent;

use crate::state::{lock, AppState};

fn init_tracing(default_directive: &str) {
    let filter = EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_new(default_directive))
        .unwrap_or_else(|_| EnvFilter::new("info"));
    // Ignore the error if a subscriber is already installed (e.g. tests).
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

/// Spawn the event forwarder and background pollers. Runs inside the Tauri
/// (Tokio) runtime so library crates can `tokio::spawn`.
fn start_runtime_services(app: &tauri::AppHandle) {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = handle.state::<AppState>();
        let rx = state.bus.subscribe();
        // Queue startup notices so they arrive once the webview listens.
        let notices = std::mem::take(&mut *lock(&state.startup_notices));
        state.restart_background();
        let bus = state.bus.clone();
        let cancel = state.shutdown.clone();
        let sink = handle.clone();
        let forward = {
            let handle = handle.clone();
            async move {
                let state = handle.state::<AppState>();
                events::forward_events(rx, sink, &state.log_buffer, cancel, events::FLUSH_INTERVAL)
                    .await;
            }
        };
        tauri::async_runtime::spawn(forward);
        if !notices.is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
            for n in notices {
                bus.publish(AppEvent::Notification(n));
            }
        }
    });
}

/// Application entry point.
pub fn run() {
    let state = match AppState::initialize() {
        Ok(s) => s,
        Err(err) => {
            init_tracing("info");
            tracing::error!("failed to initialize WinIOS Studio: {err:#}");
            eprintln!("failed to initialize WinIOS Studio: {err:#}");
            std::process::exit(1);
        }
    };
    init_tracing(&state.config.get().general.log_level);
    tracing::info!(config = %state.config.path().display(), "starting WinIOS Studio");

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(state)
        .manage(updates::UpdateGuard::default())
        .setup(|app| {
            start_runtime_services(app.handle());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_config,
            commands::save_config,
            commands::get_runtime_status,
            commands::run_doctor,
            commands::run_setup,
            commands::vm_status,
            commands::vm_start,
            commands::vm_stop,
            commands::list_devices,
            commands::attach_devices,
            commands::build_app,
            commands::full_rebuild_and_deploy,
            commands::hot_reload,
            commands::hot_restart,
            commands::deploy_ipa,
            commands::start_syslog,
            commands::stop_syslog,
            commands::export_logs,
            commands::start_mirror,
            commands::stop_mirror,
            commands::mirror_screen_size,
            commands::send_touch,
            commands::press_button,
            commands::set_threshold,
            updates::check_for_updates,
            updates::install_update,
            updates::skip_update,
            guided::guided_status,
            guided::guided_recreate_vm,
            guided::guided_boot_vm,
            guided::guided_open_console,
            guided::guided_install_vnc_viewer,
            guided::guided_authorize,
            guided::guided_provision,
            guided::guided_share_iphone,
        ])
        .build(tauri::generate_context!());

    let app = match app {
        Ok(app) => app,
        Err(err) => {
            tracing::error!(%err, "failed to build the Tauri application");
            eprintln!("failed to start WinIOS Studio: {err}");
            std::process::exit(1);
        }
    };

    app.run(|handle, event| {
        if let RunEvent::Exit = event {
            let state = handle.state::<AppState>();
            let mirror = state.mirror();
            state.shutdown_now();
            // Best-effort: give the capture helper a moment to exit cleanly.
            tauri::async_runtime::block_on(async move {
                let _ =
                    tokio::time::timeout(std::time::Duration::from_secs(2), mirror.stop()).await;
            });
            tracing::info!("WinIOS Studio exited");
        }
    });
}
