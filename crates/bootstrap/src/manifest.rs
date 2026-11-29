//! Data-driven install manifest: which check is fixed by which winget package or
//! release download. Update versions / URLs / hashes here only.
//!
//! Download URLs are `base + path`, where `base` defaults to
//! [`DEFAULT_DOWNLOAD_BASE`] and can be overridden with
//! [`crate::Installer::with_download_base`] (used by tests and mirrors).

use crate::checks::ids;

/// Default host for release downloads.
pub const DEFAULT_DOWNLOAD_BASE: &str = "https://github.com";

/// A package installed with `winget install --id <id> -e`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WingetPackage {
    /// Doctor check this package fixes.
    pub check_id: &'static str,
    /// Human readable component name (used in progress events).
    pub component: &'static str,
    /// winget package id.
    pub id: &'static str,
    /// Whether a reboot / sign-out is needed before it works.
    pub reboot_required: bool,
}

/// winget packages, keyed by check id.
pub const WINGET_PACKAGES: &[WingetPackage] = &[
    WingetPackage {
        check_id: ids::USBIPD,
        component: "usbipd-win",
        id: "dorssel.usbipd-win",
        reboot_required: false,
    },
    WingetPackage {
        check_id: ids::DOCKER,
        component: "Docker Desktop",
        id: "Docker.DockerDesktop",
        // Docker Desktop adds the user to `docker-users`; a sign-out is required.
        reboot_required: true,
    },
    WingetPackage {
        check_id: ids::CLOUDFLARED,
        component: "cloudflared",
        id: "Cloudflare.cloudflared",
        // winget adds it to PATH, which only new processes see.
        reboot_required: false,
    },
];

/// Optional VNC viewer for the macOS VM console (not a doctor check; installed
/// on demand by the guided setup).
pub const VNC_VIEWER: WingetPackage = WingetPackage {
    check_id: "vnc-viewer",
    component: "TigerVNC Viewer",
    id: "TigerVNC.TigerVNC",
    reboot_required: false,
};

/// A `.zip` release archive extracted (flattened) into the WinIOS `bin` directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadAsset {
    /// Doctor check this archive fixes.
    pub check_id: &'static str,
    /// Human readable component name (used in progress events).
    pub component: &'static str,
    /// Upstream release version (informational).
    pub version: &'static str,
    /// URL path appended to the download base (starts with `/`).
    pub path: &'static str,
    /// Lower-case hex SHA-256 of the archive, when the upstream publishes one.
    pub sha256: Option<&'static str>,
    /// Executables (without `.exe`) that must exist in `bin_dir` after extraction.
    pub provides: &'static [&'static str],
}

impl DownloadAsset {
    /// Full URL for this asset under `base` (e.g. `https://github.com`).
    pub fn url(&self, base: &str) -> String {
        format!(
            "{}/{}",
            base.trim_end_matches('/'),
            self.path.trim_start_matches('/')
        )
    }

    /// Archive file name (last path segment).
    pub fn file_name(&self) -> &'static str {
        self.path.rsplit('/').next().unwrap_or(self.path)
    }
}

/// Release downloads, keyed by check id.
pub const DOWNLOADS: &[DownloadAsset] = &[
    DownloadAsset {
        check_id: ids::LIBIMOBILEDEVICE,
        component: "libimobiledevice",
        version: "1.2.1-r1122 (imobiledevice-net v1.3.17)",
        path: "/libimobiledevice-win32/imobiledevice-net/releases/download/v1.3.17/libimobiledevice.1.2.1-r1122-win-x64.zip",
        // Upstream publishes no digest for this asset.
        sha256: None,
        provides: &["idevice_id", "ideviceinfo", "ideviceinstaller", "idevicesyslog"],
    },
    DownloadAsset {
        check_id: ids::ZSIGN,
        component: "zsign",
        version: "1.1.3",
        path: "/zhlynn/zsign/releases/download/v1.1.3/zsign-windows-x64.zip",
        sha256: Some("6fb5e12a5b7179cfe7e729aa471b35ccf86474eba33d8203df119bf62bad77f7"),
        provides: &["zsign"],
    },
];

/// winget package that fixes `check_id`, if any.
pub fn winget_for(check_id: &str) -> Option<&'static WingetPackage> {
    WINGET_PACKAGES.iter().find(|p| p.check_id == check_id)
}

/// Default download asset that fixes `check_id`, if any.
pub fn download_for(check_id: &str) -> Option<&'static DownloadAsset> {
    DOWNLOADS.iter().find(|d| d.check_id == check_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_lookup() {
        let a = download_for(ids::ZSIGN).unwrap();
        assert_eq!(
            a.url("https://github.com/"),
            "https://github.com/zhlynn/zsign/releases/download/v1.1.3/zsign-windows-x64.zip"
        );
        assert_eq!(a.file_name(), "zsign-windows-x64.zip");
        assert_eq!(winget_for(ids::USBIPD).unwrap().id, "dorssel.usbipd-win");
        assert!(winget_for(ids::WSL2).is_none());
        for d in DOWNLOADS {
            if let Some(h) = d.sha256 {
                assert_eq!(h.len(), 64);
                assert!(h
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
            }
            assert!(d.path.ends_with(".zip"));
        }
    }
}
