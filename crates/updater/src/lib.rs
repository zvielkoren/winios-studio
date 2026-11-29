//! # winios-updater
//!
//! Checks GitHub Releases for a newer WinIOS Studio version and downloads the
//! Windows installer with SHA-256 verification.
//!
//! * [`UpdateChecker::check`] — query releases, pick the newest one for the
//!   configured [`UpdateChannel`], compare it with the running version.
//! * [`UpdateChecker::download_installer`] — stream the installer to disk and
//!   verify it against the asset's published digest (GitHub's `digest` field or a
//!   `SHA256SUMS*` asset). Unverifiable downloads are refused.
//! * [`UpdateState`] — when the last automatic check ran, so the app checks at
//!   most every `updates.checkIntervalHours`.
//!
//! Parsing and selection are pure functions ([`parse_version`], [`classify_asset`],
//! [`select_latest`], [`parse_sha256sums`]) with unit tests; HTTP is tested with
//! `wiremock`.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

mod github;
mod state;

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::StreamExt;
use semver::Version;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use winios_core::{CoreError, UpdateChannel, UpdateConfig};

pub use github::{GhAsset, GhRelease};
pub use state::{should_auto_check, UpdateState};

/// Default HTTP timeout for API calls.
pub const API_TIMEOUT: Duration = Duration::from_secs(20);
/// Refuse installers larger than this (guards against a hostile or broken server).
pub const MAX_INSTALLER_BYTES: u64 = 1024 * 1024 * 1024;

/// Errors from the updater.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The running version string is not semver.
    #[error("invalid current version `{0}`")]
    InvalidVersion(String),
    /// The repository does not exist or is private.
    #[error("release repository `{0}` was not found")]
    RepoNotFound(String),
    /// GitHub's anonymous API rate limit was hit.
    #[error("GitHub API rate limit reached{}", .reset.map(|r| format!("; try again after {}", r.format("%H:%M UTC"))).unwrap_or_default())]
    RateLimited { reset: Option<DateTime<Utc>> },
    /// Unexpected HTTP status.
    #[error("release server returned HTTP {status}: {detail}")]
    Status { status: u16, detail: String },
    /// The selected release has no Windows installer asset.
    #[error("release {0} has no Windows installer")]
    NoInstaller(String),
    /// No SHA-256 digest is published for the installer, so it cannot be verified.
    #[error("no SHA-256 checksum is published for {0}; refusing to install an unverified file")]
    NoChecksum(String),
    /// The downloaded file did not match the published digest.
    #[error("checksum mismatch for {name}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        name: String,
        expected: String,
        actual: String,
    },
    /// The installer exceeds [`MAX_INSTALLER_BYTES`] or the declared size.
    #[error("download of {0} is larger than expected")]
    TooLarge(String),
}

/// Result alias for this crate.
pub type Result<T, E = UpdateError> = std::result::Result<T, E>;

/// What a release asset is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AssetKind {
    /// NSIS `*-setup.exe` (preferred: per-user install, no admin).
    NsisInstaller,
    /// WiX `*.msi`.
    MsiInstaller,
    /// Standalone `winios` CLI archive.
    CliArchive,
    /// `SHA256SUMS` style checksum list.
    Checksums,
    Other,
}

/// A downloadable release file.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub size: u64,
    /// Lowercase hex SHA-256, when published.
    pub sha256: Option<String>,
    pub kind: AssetKind,
}

/// A release relevant to the update check.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub name: String,
    /// Release notes (Markdown).
    pub notes: String,
    pub html_url: String,
    pub published_at: Option<DateTime<Utc>>,
    pub prerelease: bool,
    /// Preferred Windows installer (NSIS first, then MSI).
    pub installer: Option<ReleaseAsset>,
    pub assets: Vec<ReleaseAsset>,
}

/// Result of an update check.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    pub current_version: String,
    /// Newest release on the channel (`None` if the repository has no releases).
    pub latest: Option<ReleaseInfo>,
    pub update_available: bool,
    /// The user chose to skip this exact version (`updates.skippedVersion`).
    pub skipped: bool,
    pub checked_at: DateTime<Utc>,
}

impl UpdateStatus {
    /// Whether the app should prompt the user (an update exists and was not skipped).
    pub fn should_prompt(&self) -> bool {
        self.update_available && !self.skipped
    }
}

/// Parse a release tag such as `v1.2.3`, `1.2.3-beta.1` or `winios-studio-v1.2.3`.
pub fn parse_version(tag: &str) -> Option<Version> {
    let t = tag.trim();
    let t = t.rsplit_once('-').filter(|(prefix, rest)| {
        // `winios-studio-v1.2.3` → take the part after the last `-v`; keep
        // `1.2.3-beta.1` intact.
        prefix.ends_with("studio") && rest.starts_with('v')
    });
    let candidate = match t {
        Some((_, rest)) => rest,
        None => tag.trim(),
    };
    let candidate = candidate.strip_prefix(['v', 'V']).unwrap_or(candidate);
    Version::parse(candidate).ok()
}

/// Classify an asset by file name.
pub fn classify_asset(name: &str) -> AssetKind {
    let n = name.to_ascii_lowercase();
    if n.contains("sha256") {
        AssetKind::Checksums
    } else if n.ends_with("-setup.exe") || n.ends_with("_setup.exe") {
        AssetKind::NsisInstaller
    } else if n.ends_with(".msi") {
        AssetKind::MsiInstaller
    } else if n.starts_with("winios-cli") && (n.ends_with(".zip") || n.ends_with(".exe")) {
        AssetKind::CliArchive
    } else {
        AssetKind::Other
    }
}

fn is_x64_or_neutral(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    !(n.contains("arm64") || n.contains("aarch64") || n.contains("x86_32") || n.contains("_x86."))
}

/// Parse `sha256sum`-style text (`<hex>  <name>` or `<hex> *<name>`).
pub fn parse_sha256sums(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let (hash, rest) = line.trim().split_once(char::is_whitespace)?;
            let name = rest.trim_start().trim_start_matches('*').trim_end();
            (hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) && !name.is_empty())
                .then(|| (name.to_string(), hash.to_ascii_lowercase()))
        })
        .collect()
}

/// Choose the newest non-draft release for `channel` (by semver, not by date).
pub fn select_latest(
    releases: &[GhRelease],
    channel: UpdateChannel,
) -> Option<(Version, &GhRelease)> {
    releases
        .iter()
        .filter(|r| !r.draft)
        .filter(|r| channel == UpdateChannel::Prerelease || !r.prerelease)
        .filter_map(|r| {
            let v = parse_version(&r.tag_name)?;
            if channel == UpdateChannel::Stable && !v.pre.is_empty() {
                return None;
            }
            Some((v, r))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
}

fn to_release_info(version: &Version, r: &GhRelease) -> ReleaseInfo {
    let assets: Vec<ReleaseAsset> = r
        .assets
        .iter()
        .map(|a| ReleaseAsset {
            name: a.name.clone(),
            download_url: a.browser_download_url.clone(),
            size: a.size,
            sha256: a.sha256(),
            kind: classify_asset(&a.name),
        })
        .collect();
    let pick = |kind| {
        assets
            .iter()
            .find(|a| a.kind == kind && is_x64_or_neutral(&a.name))
            .cloned()
    };
    let installer = pick(AssetKind::NsisInstaller).or_else(|| pick(AssetKind::MsiInstaller));
    ReleaseInfo {
        version: version.to_string(),
        tag: r.tag_name.clone(),
        name: r.name.clone().unwrap_or_else(|| r.tag_name.clone()),
        notes: r.body.clone().unwrap_or_default(),
        html_url: r.html_url.clone(),
        published_at: r.published_at,
        prerelease: r.prerelease,
        installer,
        assets,
    }
}

/// Checks for and downloads updates.
#[derive(Debug, Clone)]
pub struct UpdateChecker {
    http: reqwest::Client,
    config: UpdateConfig,
    current: Version,
}

impl UpdateChecker {
    /// Create a checker for the running `current_version` (e.g. `env!("CARGO_PKG_VERSION")`).
    pub fn new(config: UpdateConfig, current_version: &str) -> Result<Self> {
        let current = parse_version(current_version)
            .ok_or_else(|| UpdateError::InvalidVersion(current_version.to_string()))?;
        let http = reqwest::Client::builder()
            .user_agent(concat!("winios-studio-updater/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            http,
            config,
            current,
        })
    }

    /// Use a preconfigured HTTP client (proxies, tests).
    pub fn with_http_client(mut self, client: reqwest::Client) -> Self {
        self.http = client;
        self
    }

    /// The running version.
    pub fn current_version(&self) -> &Version {
        &self.current
    }

    /// Configuration in use.
    pub fn config(&self) -> &UpdateConfig {
        &self.config
    }

    fn api_url(&self, path: &str) -> String {
        format!(
            "{}/repos/{}/{}",
            self.config.api_base_url.trim_end_matches('/'),
            self.config.repository,
            path
        )
    }

    /// Query the release list and compare with the running version.
    #[tracing::instrument(skip(self), fields(repo = %self.config.repository, current = %self.current))]
    pub async fn check(&self) -> Result<UpdateStatus> {
        let url = self.api_url("releases?per_page=30");
        let resp = self
            .http
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .timeout(API_TIMEOUT)
            .send()
            .await?;
        let releases: Vec<GhRelease> =
            github::decode_response(resp, &self.config.repository).await?;
        let latest = select_latest(&releases, self.config.channel);
        let mut info = latest.map(|(v, r)| (v.clone(), to_release_info(&v, r)));
        if let Some((_, rel)) = info.as_mut() {
            self.fill_checksums(rel).await;
        }
        let update_available = info.as_ref().is_some_and(|(v, _)| *v > self.current);
        let skipped = match (&info, &self.config.skipped_version) {
            (Some((v, _)), Some(skip)) => parse_version(skip).as_ref() == Some(v),
            _ => false,
        };
        let status = UpdateStatus {
            current_version: self.current.to_string(),
            latest: info.map(|(_, r)| r),
            update_available,
            skipped,
            checked_at: Utc::now(),
        };
        tracing::info!(
            latest = status.latest.as_ref().map(|r| r.version.as_str()),
            update_available,
            "update check finished"
        );
        Ok(status)
    }

    /// Fill missing asset digests from a `SHA256SUMS*` asset (best effort).
    async fn fill_checksums(&self, rel: &mut ReleaseInfo) {
        let needs = rel
            .assets
            .iter()
            .any(|a| a.sha256.is_none() && a.kind != AssetKind::Checksums);
        if !needs {
            return;
        }
        let Some(sums) = rel
            .assets
            .iter()
            .find(|a| a.kind == AssetKind::Checksums)
            .cloned()
        else {
            return;
        };
        if sums.size > 1024 * 1024 {
            return;
        }
        let text = match self
            .http
            .get(&sums.download_url)
            .timeout(API_TIMEOUT)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r.text().await.unwrap_or_default(),
            Ok(r) => {
                tracing::warn!(status = %r.status(), "could not fetch checksum list");
                return;
            }
            Err(err) => {
                tracing::warn!(%err, "could not fetch checksum list");
                return;
            }
        };
        let table = parse_sha256sums(&text);
        let lookup = |name: &str| {
            table
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
                .map(|(_, h)| h.clone())
        };
        for a in rel.assets.iter_mut().filter(|a| a.sha256.is_none()) {
            a.sha256 = lookup(&a.name);
        }
        if let Some(inst) = rel.installer.as_mut().filter(|i| i.sha256.is_none()) {
            inst.sha256 = lookup(&inst.name);
        }
    }

    /// Download `asset` into `dest_dir`, verifying its SHA-256. `on_progress`
    /// receives `(downloaded, total)`. Returns the verified file path.
    #[tracing::instrument(skip(self, on_progress), fields(asset = %asset.name))]
    pub async fn download_installer<F>(
        &self,
        asset: &ReleaseAsset,
        dest_dir: &Path,
        mut on_progress: F,
    ) -> Result<PathBuf>
    where
        F: FnMut(u64, Option<u64>) + Send,
    {
        let expected = asset
            .sha256
            .clone()
            .ok_or_else(|| UpdateError::NoChecksum(asset.name.clone()))?;
        let file_name = Path::new(&asset.name)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty() && !n.starts_with('.'))
            .ok_or_else(|| UpdateError::Core(CoreError::parse("asset name", &asset.name)))?
            .to_string();
        tokio::fs::create_dir_all(dest_dir).await?;
        let final_path = dest_dir.join(&file_name);
        let part_path = dest_dir.join(format!("{file_name}.part"));

        let resp = self.http.get(&asset.download_url).send().await?;
        if !resp.status().is_success() {
            return Err(UpdateError::Status {
                status: resp.status().as_u16(),
                detail: format!("downloading {}", asset.name),
            });
        }
        let total = resp
            .content_length()
            .or((asset.size > 0).then_some(asset.size));
        if total.is_some_and(|t| t > MAX_INSTALLER_BYTES) {
            return Err(UpdateError::TooLarge(asset.name.clone()));
        }
        let limit = total
            .unwrap_or(MAX_INSTALLER_BYTES)
            .min(MAX_INSTALLER_BYTES);

        let mut file = tokio::fs::File::create(&part_path).await?;
        let mut hasher = Sha256::new();
        let mut downloaded = 0u64;
        let mut stream = resp.bytes_stream();
        on_progress(0, total);
        let outcome: Result<()> = async {
            while let Some(chunk) = stream.next().await {
                let chunk = chunk?;
                downloaded += chunk.len() as u64;
                if downloaded > limit {
                    return Err(UpdateError::TooLarge(asset.name.clone()));
                }
                hasher.update(&chunk);
                file.write_all(&chunk).await?;
                on_progress(downloaded, total);
            }
            file.flush().await?;
            Ok(())
        }
        .await;
        drop(file);
        if let Err(err) = outcome {
            let _ = tokio::fs::remove_file(&part_path).await;
            return Err(err);
        }
        let actual = hex::encode(hasher.finalize());
        if !actual.eq_ignore_ascii_case(&expected) {
            let _ = tokio::fs::remove_file(&part_path).await;
            return Err(UpdateError::ChecksumMismatch {
                name: asset.name.clone(),
                expected,
                actual,
            });
        }
        if tokio::fs::try_exists(&final_path).await.unwrap_or(false) {
            tokio::fs::remove_file(&final_path).await?;
        }
        tokio::fs::rename(&part_path, &final_path).await?;
        tracing::info!(path = %final_path.display(), "installer downloaded and verified");
        Ok(final_path)
    }
}

/// The only GitHub repository release builds take updates from.
pub const OFFICIAL_REPOSITORY: &str = "zvielkoren/winios-studio";

/// GitHub REST API used by release builds.
pub const OFFICIAL_API_BASE_URL: &str = "https://api.github.com";

/// `cfg` with the update source pinned to [`OFFICIAL_REPOSITORY`] /
/// [`OFFICIAL_API_BASE_URL`]. The updater downloads and runs installers, so the
/// source must not be redirectable through `config.toml`; only the channel,
/// schedule and skipped version stay user-controlled.
pub fn pinned(cfg: UpdateConfig) -> UpdateConfig {
    UpdateConfig {
        repository: OFFICIAL_REPOSITORY.to_string(),
        api_base_url: OFFICIAL_API_BASE_URL.to_string(),
        ..cfg
    }
}

/// Default directory for downloaded installers: `%LOCALAPPDATA%\WinIOS-Studio\cache\updates`.
pub fn default_download_dir() -> Result<PathBuf> {
    Ok(winios_core::paths::cache_dir()?.join("updates"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_ignores_configured_source() {
        let cfg = UpdateConfig {
            repository: "evil/fork".into(),
            api_base_url: "http://attacker.invalid".into(),
            channel: winios_core::UpdateChannel::Prerelease,
            ..UpdateConfig::default()
        };
        let p = pinned(cfg);
        assert_eq!(p.repository, OFFICIAL_REPOSITORY);
        assert_eq!(p.api_base_url, OFFICIAL_API_BASE_URL);
        assert_eq!(p.channel, winios_core::UpdateChannel::Prerelease);
    }

    fn rel(tag: &str, prerelease: bool, draft: bool) -> GhRelease {
        GhRelease {
            tag_name: tag.into(),
            name: None,
            body: None,
            html_url: format!("https://example.invalid/{tag}"),
            draft,
            prerelease,
            published_at: None,
            assets: vec![],
        }
    }

    #[test]
    fn parses_versions() {
        assert_eq!(parse_version("v1.2.3"), Version::parse("1.2.3").ok());
        assert_eq!(
            parse_version("1.2.3-beta.1"),
            Version::parse("1.2.3-beta.1").ok()
        );
        assert_eq!(
            parse_version("winios-studio-v0.4.0"),
            Version::parse("0.4.0").ok()
        );
        assert_eq!(parse_version("nightly"), None);
    }

    #[test]
    fn selects_by_semver_and_channel() {
        let list = vec![
            rel("v0.9.0", false, false),
            rel("v0.10.0", false, false),
            rel("v0.11.0-rc.1", true, false),
            rel("v1.0.0", false, true),
            rel("junk", false, false),
        ];
        let (v, _) = select_latest(&list, UpdateChannel::Stable).unwrap();
        assert_eq!(v.to_string(), "0.10.0");
        let (v, _) = select_latest(&list, UpdateChannel::Prerelease).unwrap();
        assert_eq!(v.to_string(), "0.11.0-rc.1");
        assert!(select_latest(&[], UpdateChannel::Stable).is_none());
    }

    #[test]
    fn classifies_assets() {
        assert_eq!(
            classify_asset("WinIOS Studio_0.2.0_x64-setup.exe"),
            AssetKind::NsisInstaller
        );
        assert_eq!(
            classify_asset("WinIOS Studio_0.2.0_x64_en-US.msi"),
            AssetKind::MsiInstaller
        );
        assert_eq!(
            classify_asset("winios-cli-0.2.0-x86_64-pc-windows-msvc.zip"),
            AssetKind::CliArchive
        );
        assert_eq!(classify_asset("SHA256SUMS.txt"), AssetKind::Checksums);
        assert_eq!(classify_asset("notes.txt"), AssetKind::Other);
    }

    #[test]
    fn parses_checksum_lists() {
        let h = "a".repeat(64);
        let text = format!("{h}  WinIOS Studio_0.2.0_x64-setup.exe\n{h} *b.msi\nnot a line\n");
        let t = parse_sha256sums(&text);
        assert_eq!(t.len(), 2);
        // Names with spaces keep the rest of the line; `*` (binary mode) is stripped.
        assert_eq!(t[0].0, "WinIOS Studio_0.2.0_x64-setup.exe");
        assert_eq!(t[1].0, "b.msi");
    }

    #[test]
    fn prompt_respects_skip() {
        let s = UpdateStatus {
            current_version: "0.1.0".into(),
            latest: None,
            update_available: true,
            skipped: true,
            checked_at: Utc::now(),
        };
        assert!(!s.should_prompt());
    }
}
