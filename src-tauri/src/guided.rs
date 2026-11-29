//! Guided first-run setup: VM console, SSH key, macOS toolchain, iPhone sharing.
//!
//! The macOS password passed to [`guided_authorize`] is used for one `ssh`
//! call (askpass environment + stdin) and dropped; it is never stored or logged.

use serde::{Deserialize, Serialize};
use tauri::State;
use winios_bootstrap::{manifest::VNC_VIEWER, InstallOutcome, Installer};
use winios_core::{paths, AppConfig, VmPhase};
use winios_usb_bridge::UsbipdDevice;
use winios_vm_engine::{
    docker::vnc_address, provision::VNC_VIEWERS, ssh_dir, GuestSshStatus, ProvisionReport,
};

use crate::error::{CommandError, CommandResult};
use crate::state::AppState;

/// Snapshot the setup wizard renders.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuidedStatus {
    /// Whether the Docker-OSX container exists.
    pub container_exists: bool,
    /// Whether the container publishes the VNC console (`None` = no container).
    pub console_published: Option<bool>,
    /// Container / macOS phase.
    pub vm_phase: VmPhase,
    /// SSH state of the guest (`None` when the container is not running).
    pub ssh: Option<GuestSshStatus>,
    /// Whether `vm.sshKeyPath` is configured.
    pub key_configured: bool,
    /// Installed VNC viewer, if any.
    pub vnc_viewer: Option<String>,
    /// `localhost:5999`.
    pub vnc_address: String,
    /// macOS account WinIOS logs in as (`vm.sshUser`).
    pub ssh_user: String,
    /// Apple USB devices as seen by usbipd (empty if usbipd is unavailable).
    pub iphones: Vec<UsbipdDevice>,
    /// Problems gathering the snapshot (e.g. Docker not running).
    pub warnings: Vec<String>,
    /// macOS is a remote Mac (e.g. a Proxmox VM) reached over SSH, not the local VM.
    pub remote: bool,
    /// `host:port` of the remote Mac; `None` until an address is entered.
    pub remote_address: Option<String>,
    /// SSH to the remote Mac goes through a Cloudflare Tunnel (`cloudflared`).
    pub cloudflare_tunnel: bool,
}

async fn installed_viewer() -> Option<String> {
    for v in VNC_VIEWERS {
        if tokio::fs::try_exists(v).await.unwrap_or(false) {
            return Some((*v).to_string());
        }
    }
    None
}

/// Gather everything the setup wizard needs.
#[tauri::command]
pub async fn guided_status(state: State<'_, AppState>) -> CommandResult<GuidedStatus> {
    let vm = state.vm();
    let cfg = state.config.get();
    let mut warnings = Vec::new();
    let remote = cfg.vm.is_remote();
    let cloudflare_tunnel = cfg.vm.uses_cloudflare_tunnel();
    let remote_address = (remote && !cfg.vm.remote_host_missing())
        .then(|| format!("{}:{}", cfg.vm.ssh_host.trim(), cfg.vm.ssh_port));
    let (container_exists, console_published) = if remote {
        (false, None)
    } else {
        match vm.console_published().await {
            Ok(p) => (p.is_some(), p),
            Err(e) => {
                warnings.push(e.to_string());
                (false, None)
            }
        }
    };
    let vm_phase = if remote || container_exists {
        vm.status().await.map(|s| s.phase).unwrap_or(VmPhase::Error)
    } else {
        VmPhase::NotInstalled
    };
    // A remote Mac is probed whenever it has an address, so the wizard can tell
    // "not reachable" from "needs key".
    let running =
        matches!(vm_phase, VmPhase::Running | VmPhase::Booting) || remote_address.is_some();
    let ssh = if running {
        match vm.guest_ssh_status().await {
            Ok(s) => Some(s),
            Err(e) => {
                warnings.push(e.to_string());
                None
            }
        }
    } else {
        None
    };
    let iphones = match state.usb().list_usb_devices().await {
        Ok(devs) => devs
            .into_iter()
            .filter(|d| d.vid.eq_ignore_ascii_case(&cfg.usb.apple_vendor_id))
            .collect(),
        Err(e) => {
            warnings.push(e.to_string());
            Vec::new()
        }
    };
    Ok(GuidedStatus {
        container_exists,
        console_published,
        vm_phase,
        ssh,
        key_configured: cfg.vm.ssh_key_path.is_some(),
        vnc_viewer: installed_viewer().await,
        vnc_address: vnc_address(),
        ssh_user: cfg.vm.ssh_user,
        iphones,
        warnings,
        remote,
        remote_address,
        cloudflare_tunnel,
    })
}

/// Delete and recreate the VM with the VNC console, then boot it into the
/// macOS installer. **Erases the macOS disk inside the container.**
#[tauri::command]
pub async fn guided_recreate_vm(state: State<'_, AppState>) -> CommandResult<()> {
    let _guard = state
        .build_lock
        .try_lock()
        .map_err(|_| CommandError::busy("a build or setup step is already running"))?;
    Ok(state
        .vm()
        .recreate_container(state.shutdown.child_token())
        .await?)
}

/// Start the container without waiting for SSH.
#[tauri::command]
pub async fn guided_boot_vm(state: State<'_, AppState>) -> CommandResult<()> {
    Ok(state.vm().boot_for_install().await?)
}

/// Open the VNC console; `None` when no viewer is installed.
#[tauri::command]
pub async fn guided_open_console(state: State<'_, AppState>) -> CommandResult<Option<String>> {
    Ok(state.vm().open_console().await?)
}

/// Install TigerVNC Viewer with winget.
#[tauri::command]
pub async fn guided_install_vnc_viewer(
    state: State<'_, AppState>,
) -> CommandResult<InstallOutcome> {
    let cfg = state.config.get();
    let bin = match &cfg.general.bin_dir {
        Some(d) => d.clone(),
        None => paths::bin_dir()?,
    };
    let installer = Installer::new(state.runner.clone(), bin, Some(state.bus.clone()));
    Ok(installer.install_package(&VNC_VIEWER).await)
}

/// Create the WinIOS SSH key, use `password` once to authorize it in macOS
/// (and grant passwordless sudo when `grant_sudo`), then save `vm.sshKeyPath`.
#[tauri::command]
pub async fn guided_authorize(
    state: State<'_, AppState>,
    password: String,
    grant_sudo: bool,
) -> CommandResult<AppConfig> {
    if password.is_empty() {
        return Err(CommandError::invalid_argument("enter the macOS password"));
    }
    let vm = state.vm();
    let dir = ssh_dir()?;
    let key = vm.ensure_ssh_key(&dir).await?;
    vm.authorize_guest(&password, &key, grant_sudo).await?;
    drop(password);
    let manager = state.config.clone();
    let key_path = key.private_key.clone();
    tokio::task::spawn_blocking(move || manager.update(|c| c.vm.ssh_key_path = Some(key_path)))
        .await??;
    let cfg = state.config.get();
    state.rebuild_engines(&cfg);
    Ok(cfg)
}

/// Install / verify the macOS toolchain (Homebrew, CocoaPods, Flutter, Xcode setup).
#[tauri::command]
pub async fn guided_provision(state: State<'_, AppState>) -> CommandResult<ProvisionReport> {
    let _guard = state
        .build_lock
        .try_lock()
        .map_err(|_| CommandError::busy("a build or setup step is already running"))?;
    Ok(state
        .vm()
        .provision_guest(state.shutdown.child_token())
        .await?)
}

/// Share the iPhone with WSL (one Windows administrator prompt) and attach it.
#[tauri::command]
pub async fn guided_share_iphone(state: State<'_, AppState>) -> CommandResult<Vec<UsbipdDevice>> {
    let devices = state.usb().share_iphones_elevated().await?;
    if devices.is_empty() {
        return Err(CommandError::new(
            "noDevice",
            "no iPhone found — connect it with a USB cable and unlock it",
        ));
    }
    Ok(devices)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    #[test]
    fn status_serializes_camel_case() {
        let s = GuidedStatus {
            container_exists: true,
            console_published: Some(false),
            vm_phase: VmPhase::Booting,
            ssh: Some(GuestSshStatus::NeedsKey),
            key_configured: false,
            vnc_viewer: None,
            vnc_address: "localhost:5999".into(),
            ssh_user: "user".into(),
            iphones: vec![],
            warnings: vec![],
            remote: true,
            remote_address: Some("mac.example.net:22022".into()),
            cloudflare_tunnel: true,
        };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["remote"], true);
        assert_eq!(v["remoteAddress"], "mac.example.net:22022");
        assert_eq!(v["cloudflareTunnel"], true);
        assert_eq!(v["consolePublished"], false);
        assert_eq!(v["ssh"], "needsKey");
        assert_eq!(v["vncAddress"], "localhost:5999");
    }
}
