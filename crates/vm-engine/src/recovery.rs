//! macOS recovery image fetching from Apple's official recovery servers.
//!
//! This implements the same protocol as OpenCore's `macrecovery.py`:
//!
//! 1. `GET http://osrecovery.apple.com/` → `Set-Cookie: session=…`.
//! 2. `POST /InstallationPayload/RecoveryImage` (body `key=value` lines: `cid`,
//!    `sn`, `bid`, `k`, `fg`, `os`) → a `KEY: value` document whose `AU`/`AT` are
//!    the `BaseSystem.dmg` URL / asset token and `CU`/`CT` the chunklist URL / token.
//! 3. `GET <AU>` and `GET <CU>` with `Cookie: AssetToken=<token>`, resuming partial
//!    downloads with `Range`, then verifying the image against the chunklist's
//!    per-chunk SHA-256 hashes.
//!
//! **Nothing is bundled.** Images are only fetched when the user explicitly runs
//! setup, and land in `<cache>/recovery/<version>/`. Apple's macOS EULA only permits
//! running macOS on Apple-branded hardware; users are responsible for compliance.

use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::header::{CONTENT_RANGE, CONTENT_TYPE, COOKIE, RANGE, SET_COOKIE};
use reqwest::StatusCode;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;
use winios_core::CoreError;

use crate::{Result, VmError};

/// Apple's recovery server (plain HTTP, exactly as used by Apple's firmware).
pub const APPLE_RECOVERY_BASE_URL: &str = "http://osrecovery.apple.com";

/// User agent Apple's recovery firmware sends.
pub const RECOVERY_USER_AGENT: &str = "InternetRecovery/1.0";

/// All-zero MLB (main logic board serial) accepted for recovery downloads.
pub const DEFAULT_MLB: &str = "00000000000000000";

/// File name of the recovery disk image.
pub const BASE_SYSTEM_DMG: &str = "BaseSystem.dmg";

/// File name of the recovery image chunklist.
pub const BASE_SYSTEM_CHUNKLIST: &str = "BaseSystem.chunklist";

/// A macOS release that can be fetched from Apple's recovery servers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MacOsRelease {
    /// Canonical short name (matches Docker-OSX `SHORTNAME`).
    pub shortname: &'static str,
    /// Marketing name.
    pub name: &'static str,
    /// Major version.
    pub version: &'static str,
    /// Board id of a Mac model whose recovery serves this release.
    pub board_id: &'static str,
    /// `os` request parameter (`default` or `latest`).
    pub os_type: &'static str,
}

/// Board-id table (from OpenCore's `macrecovery` documentation).
pub const MACOS_RELEASES: &[MacOsRelease] = &[
    MacOsRelease {
        shortname: "high-sierra",
        name: "macOS High Sierra",
        version: "10.13",
        board_id: "Mac-7BA5B2D9E42DDD94",
        os_type: "default",
    },
    MacOsRelease {
        shortname: "mojave",
        name: "macOS Mojave",
        version: "10.14",
        board_id: "Mac-7BA5B2DFE22DDD8C",
        os_type: "default",
    },
    MacOsRelease {
        shortname: "catalina",
        name: "macOS Catalina",
        version: "10.15",
        board_id: "Mac-00BE6ED71E35EB86",
        os_type: "default",
    },
    MacOsRelease {
        shortname: "big-sur",
        name: "macOS Big Sur",
        version: "11",
        board_id: "Mac-42FD25EABCABB274",
        os_type: "default",
    },
    MacOsRelease {
        shortname: "monterey",
        name: "macOS Monterey",
        version: "12",
        board_id: "Mac-E43C1C25D4880AD6",
        os_type: "default",
    },
    MacOsRelease {
        shortname: "ventura",
        name: "macOS Ventura",
        version: "13",
        board_id: "Mac-B4831CEBD52A0C4C",
        os_type: "default",
    },
    MacOsRelease {
        shortname: "sonoma",
        name: "macOS Sonoma",
        version: "14",
        board_id: "Mac-827FAC58A8FDFA22",
        os_type: "default",
    },
    MacOsRelease {
        shortname: "sequoia",
        name: "macOS Sequoia",
        version: "15",
        board_id: "Mac-937A206F2EE63C01",
        os_type: "default",
    },
    MacOsRelease {
        shortname: "tahoe",
        name: "macOS Tahoe",
        version: "26",
        board_id: "Mac-CFF7D910A743CAAF",
        os_type: "latest",
    },
];

/// Look up a release by short name (`"sonoma"`, `"big-sur"`, `"Big Sur"`,
/// `"macos-sonoma"`) or major version (`"14"`). Case-insensitive.
pub fn find_release(name: &str) -> Option<&'static MacOsRelease> {
    let norm = name.trim().to_ascii_lowercase().replace([' ', '_'], "-");
    let norm = norm.strip_prefix("macos-").unwrap_or(&norm);
    MACOS_RELEASES.iter().find(|r| {
        r.shortname == norm
            || r.version == norm
            || r.name.to_ascii_lowercase().replace(' ', "-") == format!("macos-{norm}")
    })
}

/// Parameters of a `RecoveryImage` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryRequest {
    pub board_id: String,
    pub mlb: String,
    pub os_type: String,
}

impl RecoveryRequest {
    /// Request for a known release with the all-zero MLB.
    pub fn for_release(release: &MacOsRelease) -> Self {
        Self {
            board_id: release.board_id.to_string(),
            mlb: DEFAULT_MLB.to_string(),
            os_type: release.os_type.to_string(),
        }
    }

    /// Request body with the given client ids (`cid` 16 hex, `k`/`fg` 64 hex).
    pub fn body_with_ids(&self, cid: &str, k: &str, fg: &str) -> String {
        [
            format!("cid={cid}"),
            format!("sn={}", self.mlb),
            format!("bid={}", self.board_id),
            format!("k={k}"),
            format!("fg={fg}"),
            format!("os={}", self.os_type),
        ]
        .join("\n")
    }

    /// Request body with freshly generated random client ids.
    pub fn body(&self) -> String {
        self.body_with_ids(&random_hex(16), &random_hex(64), &random_hex(64))
    }
}

/// Uppercase random hex string of `len` characters.
pub fn random_hex(len: usize) -> String {
    let mut s = String::with_capacity(len + 32);
    while s.len() < len {
        s.push_str(
            &uuid::Uuid::new_v4()
                .simple()
                .to_string()
                .to_ascii_uppercase(),
        );
    }
    s.truncate(len);
    s
}

/// Parsed `RecoveryImage` response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryImageInfo {
    /// `AP` — product id, e.g. `041-91758`.
    pub product_id: Option<String>,
    /// `AU` — `BaseSystem.dmg` URL.
    pub image_url: String,
    /// `AT` — asset token for the image.
    pub image_token: String,
    /// `CU` — chunklist URL.
    pub chunklist_url: String,
    /// `CT` — asset token for the chunklist.
    pub chunklist_token: String,
}

/// Parse the `KEY: value` response of `POST /InstallationPayload/RecoveryImage`.
pub fn parse_recovery_response(text: &str) -> Result<RecoveryImageInfo> {
    let get = |key: &str| -> Option<String> {
        text.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            (k.trim() == key).then(|| v.trim().to_string())
        })
    };
    let product_id = get("AP");
    let require = |v: Option<String>, key: &str| {
        v.filter(|s| !s.is_empty()).ok_or_else(|| {
            VmError::Recovery(format!("recovery response is missing the `{key}` field"))
        })
    };
    let image_url = require(get("AU"), "AU")?;
    let image_token = require(get("AT"), "AT")?;
    let chunklist_url = require(get("CU"), "CU")?;
    let chunklist_token = require(get("CT"), "CT")?;
    Ok(RecoveryImageInfo {
        product_id,
        image_url,
        image_token,
        chunklist_url,
        chunklist_token,
    })
}

/// Extract `session=…` from `Set-Cookie` header values.
pub fn extract_session_cookie<'a>(values: impl IntoIterator<Item = &'a str>) -> Option<String> {
    values.into_iter().find_map(|v| {
        v.split(';')
            .map(str::trim)
            .find(|c| c.starts_with("session=") && c.len() > "session=".len())
            .map(str::to_string)
    })
}

/// One chunk of a chunklist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk {
    pub size: u32,
    pub sha256: [u8; 32],
}

const CHUNKLIST_MAGIC: u32 = 0x4C4B_4E43; // "CNKL"
const CHUNKLIST_HEADER_LEN: usize = 0x24;
const CHUNK_ENTRY_LEN: usize = 0x24;

fn read_u32(b: &[u8], off: usize) -> Option<u32> {
    b.get(off..off + 4)
        .and_then(|s| s.try_into().ok())
        .map(u32::from_le_bytes)
}

fn read_u64(b: &[u8], off: usize) -> Option<u64> {
    b.get(off..off + 8)
        .and_then(|s| s.try_into().ok())
        .map(u64::from_le_bytes)
}

/// Parse an Apple chunklist (`CNKL`) file.
///
/// Layout (little-endian): `magic u32, header_size u16, version u8, chunk_method u8,
/// signature_method u8, pad[3], chunk_count u64, chunk_offset u64,
/// signature_offset u64`, then `chunk_count` × (`size u32`, `sha256 [u8; 32]`).
/// The trailing RSA signature is not verified (it authenticates the chunklist
/// itself, which we fetch over the same channel as the image).
pub fn parse_chunklist(bytes: &[u8]) -> Result<Vec<Chunk>> {
    let bad = |d: &str| VmError::Recovery(format!("invalid chunklist: {d}"));
    if read_u32(bytes, 0) != Some(CHUNKLIST_MAGIC) {
        return Err(bad("bad magic"));
    }
    let header_size = bytes
        .get(4..6)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .ok_or_else(|| bad("truncated header"))?;
    if usize::from(header_size) != CHUNKLIST_HEADER_LEN {
        return Err(bad("unexpected header size"));
    }
    let count = read_u64(bytes, 0x0C).ok_or_else(|| bad("truncated header"))?;
    let offset = read_u64(bytes, 0x14).ok_or_else(|| bad("truncated header"))?;
    let count = usize::try_from(count).map_err(|_| bad("chunk count overflow"))?;
    let offset = usize::try_from(offset).map_err(|_| bad("chunk offset overflow"))?;
    if count == 0 {
        return Err(bad("no chunks"));
    }
    let end = count
        .checked_mul(CHUNK_ENTRY_LEN)
        .and_then(|n| n.checked_add(offset))
        .ok_or_else(|| bad("chunk table overflow"))?;
    let table = bytes
        .get(offset..end)
        .ok_or_else(|| bad("truncated chunk table"))?;
    table
        .chunks_exact(CHUNK_ENTRY_LEN)
        .map(|e| {
            let size = read_u32(e, 0).ok_or_else(|| bad("truncated chunk"))?;
            let mut sha256 = [0u8; 32];
            sha256.copy_from_slice(&e[4..CHUNK_ENTRY_LEN]);
            Ok(Chunk { size, sha256 })
        })
        .collect()
}

/// Verify `path` against the chunk hashes (sizes must add up exactly).
pub async fn verify_chunks(path: &Path, chunks: &[Chunk]) -> Result<()> {
    let mut file = tokio::fs::File::open(path).await?;
    let expected: u64 = chunks.iter().map(|c| u64::from(c.size)).sum();
    let actual = file.metadata().await?.len();
    if actual != expected {
        return Err(VmError::Recovery(format!(
            "{} is {actual} bytes, chunklist expects {expected}",
            path.display()
        )));
    }
    let mut buf = Vec::new();
    for (i, chunk) in chunks.iter().enumerate() {
        buf.resize(chunk.size as usize, 0);
        file.read_exact(&mut buf).await?;
        let digest = Sha256::digest(&buf);
        if digest.as_slice() != chunk.sha256 {
            return Err(VmError::Recovery(format!(
                "{} failed integrity check at chunk {i}",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Download progress of one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadProgress {
    /// File name being downloaded.
    pub file: String,
    pub downloaded: u64,
    pub total: Option<u64>,
}

impl DownloadProgress {
    /// Percentage when the total size is known.
    pub fn percent(&self) -> Option<f32> {
        self.total
            .filter(|t| *t > 0)
            .map(|t| (self.downloaded as f64 / t as f64 * 100.0).clamp(0.0, 100.0) as f32)
    }
}

/// Progress callback.
pub type ProgressFn<'a> = &'a (dyn Fn(&DownloadProgress) + Send + Sync);

/// Result of [`RecoveryClient::fetch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryFiles {
    /// `<cache>/<version>/`.
    pub dir: PathBuf,
    pub base_system: PathBuf,
    pub chunklist: PathBuf,
    /// `true` if both files were already cached and nothing was downloaded.
    pub from_cache: bool,
}

/// Client for Apple's recovery servers. Cheap to clone.
#[derive(Debug, Clone)]
pub struct RecoveryClient {
    http: reqwest::Client,
    base_url: String,
}

fn http_err(context: &str, e: reqwest::Error) -> VmError {
    VmError::Recovery(format!("{context}: {e}"))
}

const UNKNOWN_TOTAL_REPORT_STEP: u64 = 4 * 1024 * 1024;

impl RecoveryClient {
    /// Client for [`APPLE_RECOVERY_BASE_URL`].
    pub fn new() -> Result<Self> {
        Self::with_base_url(APPLE_RECOVERY_BASE_URL)
    }

    /// Client for a custom base URL (tests / mirrors).
    pub fn with_base_url(base_url: impl Into<String>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(RECOVERY_USER_AGENT)
            .connect_timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| http_err("failed to build HTTP client", e))?;
        Ok(Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
        })
    }

    /// Base URL in use.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Obtain a `session=…` cookie.
    #[tracing::instrument(skip(self))]
    pub async fn fetch_session(&self) -> Result<String> {
        let resp = self
            .http
            .get(format!("{}/", self.base_url))
            .timeout(Duration::from_secs(60))
            .send()
            .await
            .map_err(|e| http_err("recovery session request failed", e))?;
        let values: Vec<&str> = resp
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect();
        extract_session_cookie(values).ok_or_else(|| {
            VmError::Recovery(format!(
                "recovery server returned no session cookie (HTTP {})",
                resp.status()
            ))
        })
    }

    /// Ask the server where the recovery image for `request` lives.
    #[tracing::instrument(skip(self))]
    pub async fn request_image(&self, request: &RecoveryRequest) -> Result<RecoveryImageInfo> {
        let session = self.fetch_session().await?;
        let resp = self
            .http
            .post(format!(
                "{}/InstallationPayload/RecoveryImage",
                self.base_url
            ))
            .header(COOKIE, session)
            .header(CONTENT_TYPE, "text/plain")
            .body(request.body())
            .timeout(Duration::from_secs(60))
            .send()
            .await
            .map_err(|e| http_err("recovery image request failed", e))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| http_err("failed to read recovery response", e))?;
        if !status.is_success() {
            return Err(VmError::Recovery(format!(
                "recovery server rejected board {} (HTTP {status})",
                request.board_id
            )));
        }
        parse_recovery_response(&text)
    }

    /// Download `url` into `dest`, resuming from `dest` if it already holds a
    /// prefix of the file. Returns the final size.
    #[tracing::instrument(skip(self, token, progress, cancel))]
    pub async fn download_file(
        &self,
        url: &str,
        token: &str,
        dest: &Path,
        progress: ProgressFn<'_>,
        cancel: &CancellationToken,
    ) -> Result<u64> {
        let file_name = dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut allow_resume = true;
        loop {
            let existing = match tokio::fs::metadata(dest).await {
                Ok(m) if allow_resume => m.len(),
                _ => 0,
            };
            let mut req = self
                .http
                .get(url)
                .header(COOKIE, format!("AssetToken={token}"));
            if existing > 0 {
                req = req.header(RANGE, format!("bytes={existing}-"));
            }
            let mut resp = tokio::select! {
                r = req.send() => r.map_err(|e| http_err("recovery download failed", e))?,
                () = cancel.cancelled() => return Err(CoreError::Cancelled.into()),
            };
            let status = resp.status();
            let (mut downloaded, total, append) = match status {
                StatusCode::PARTIAL_CONTENT if existing > 0 => {
                    let range = resp
                        .headers()
                        .get(CONTENT_RANGE)
                        .and_then(|v| v.to_str().ok())
                        .and_then(parse_content_range);
                    match range {
                        Some((start, total)) if start == existing => (existing, total, true),
                        _ => {
                            tracing::warn!(%url, "unexpected Content-Range; restarting download");
                            allow_resume = false;
                            continue;
                        }
                    }
                }
                StatusCode::RANGE_NOT_SATISFIABLE if existing > 0 => {
                    tracing::warn!(%url, existing, "server rejected resume range; restarting");
                    allow_resume = false;
                    continue;
                }
                s if s.is_success() => (0, resp.content_length(), false),
                s => {
                    return Err(VmError::Recovery(format!(
                        "downloading {file_name} failed with HTTP {s}"
                    )))
                }
            };
            if append {
                tracing::info!(%url, existing, "resuming recovery download");
            }
            let mut file = tokio::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .append(append)
                .truncate(!append)
                .open(dest)
                .await?;
            let report = |downloaded: u64, last: &mut Option<(Option<u32>, u64)>, force: bool| {
                let p = DownloadProgress {
                    file: file_name.clone(),
                    downloaded,
                    total,
                };
                let pct = p.percent().map(|x| x as u32);
                let due = match *last {
                    None => true,
                    Some((lp, lb)) => {
                        force
                            || match pct {
                                Some(_) => pct != lp,
                                None => downloaded.saturating_sub(lb) >= UNKNOWN_TOTAL_REPORT_STEP,
                            }
                    }
                };
                if due {
                    *last = Some((pct, downloaded));
                    progress(&p);
                }
            };
            let mut last = None;
            report(downloaded, &mut last, true);
            loop {
                let chunk = tokio::select! {
                    c = resp.chunk() => c.map_err(|e| http_err("recovery download interrupted", e))?,
                    () = cancel.cancelled() => {
                        file.flush().await?;
                        return Err(CoreError::Cancelled.into());
                    }
                };
                let Some(chunk) = chunk else { break };
                file.write_all(&chunk).await?;
                downloaded += chunk.len() as u64;
                report(downloaded, &mut last, false);
            }
            file.flush().await?;
            file.sync_all().await?;
            if let Some(t) = total {
                if downloaded != t {
                    return Err(VmError::Recovery(format!(
                        "{file_name} truncated: got {downloaded} of {t} bytes"
                    )));
                }
            }
            report(downloaded, &mut last, true);
            return Ok(downloaded);
        }
    }

    /// Fetch `BaseSystem.dmg` + `BaseSystem.chunklist` for `release` into
    /// `dest_dir`, verifying the image. Existing complete files are reused unless
    /// `force` is set; partial downloads (`*.part`) are resumed.
    #[tracing::instrument(skip(self, progress, cancel), fields(release = release.shortname))]
    pub async fn fetch(
        &self,
        release: &MacOsRelease,
        dest_dir: &Path,
        force: bool,
        progress: ProgressFn<'_>,
        cancel: &CancellationToken,
    ) -> Result<RecoveryFiles> {
        let base_system = dest_dir.join(BASE_SYSTEM_DMG);
        let chunklist = dest_dir.join(BASE_SYSTEM_CHUNKLIST);
        let files = RecoveryFiles {
            dir: dest_dir.to_path_buf(),
            base_system: base_system.clone(),
            chunklist: chunklist.clone(),
            from_cache: false,
        };
        if !force && is_file(&base_system).await && is_file(&chunklist).await {
            tracing::info!(dir = %dest_dir.display(), "using cached recovery image");
            return Ok(RecoveryFiles {
                from_cache: true,
                ..files
            });
        }
        tokio::fs::create_dir_all(dest_dir).await?;
        let dmg_part = part_path(&base_system);
        let cnkl_part = part_path(&chunklist);
        if force {
            for p in [&base_system, &chunklist, &dmg_part, &cnkl_part] {
                remove_if_exists(p).await?;
            }
        }

        let info = self
            .request_image(&RecoveryRequest::for_release(release))
            .await?;
        tracing::info!(product = ?info.product_id, "recovery image located");

        remove_if_exists(&cnkl_part).await?;
        self.download_file(
            &info.chunklist_url,
            &info.chunklist_token,
            &cnkl_part,
            progress,
            cancel,
        )
        .await?;
        let chunks = parse_chunklist(&tokio::fs::read(&cnkl_part).await?)?;

        self.download_file(
            &info.image_url,
            &info.image_token,
            &dmg_part,
            progress,
            cancel,
        )
        .await?;
        if let Err(e) = verify_chunks(&dmg_part, &chunks).await {
            // A corrupt partial file must not be resumed next time.
            remove_if_exists(&dmg_part).await?;
            return Err(e);
        }
        tokio::fs::rename(&cnkl_part, &chunklist).await?;
        tokio::fs::rename(&dmg_part, &base_system).await?;
        Ok(files)
    }
}

/// Parse `Content-Range: bytes <start>-<end>/<total|*>` into `(start, total)`.
pub fn parse_content_range(v: &str) -> Option<(u64, Option<u64>)> {
    let rest = v.trim().strip_prefix("bytes")?.trim();
    let (range, total) = rest.split_once('/')?;
    let (start, _end) = range.split_once('-')?;
    let start = start.trim().parse().ok()?;
    let total = match total.trim() {
        "*" => None,
        t => Some(t.parse().ok()?),
    };
    Some((start, total))
}

fn part_path(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

async fn is_file(p: &Path) -> bool {
    tokio::fs::metadata(p)
        .await
        .map(|m| m.is_file())
        .unwrap_or(false)
}

async fn remove_if_exists(p: &Path) -> Result<()> {
    match tokio::fs::remove_file(p).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Build a chunklist for `data` split into `chunk_size` pieces (test helper,
/// also useful for generating local mirrors).
pub fn build_chunklist(data: &[u8], chunk_size: usize) -> Vec<u8> {
    let chunks: Vec<&[u8]> = data.chunks(chunk_size.max(1)).collect();
    let count = chunks.len() as u64;
    let offset = CHUNKLIST_HEADER_LEN as u64;
    let mut out = Vec::with_capacity(CHUNKLIST_HEADER_LEN + chunks.len() * CHUNK_ENTRY_LEN + 256);
    out.extend_from_slice(&CHUNKLIST_MAGIC.to_le_bytes());
    out.extend_from_slice(&(CHUNKLIST_HEADER_LEN as u16).to_le_bytes());
    out.extend_from_slice(&[1, 1, 2, 0, 0, 0]);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&offset.to_le_bytes());
    out.extend_from_slice(&(offset + count * CHUNK_ENTRY_LEN as u64).to_le_bytes());
    for c in chunks {
        out.extend_from_slice(&(c.len() as u32).to_le_bytes());
        out.extend_from_slice(&Sha256::digest(c));
    }
    out.extend_from_slice(&[0u8; 256]); // signature placeholder
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const RESPONSE: &str = include_str!("../tests/fixtures/recovery_response.txt");

    #[test]
    fn release_lookup() {
        assert_eq!(
            find_release("sonoma").unwrap().board_id,
            "Mac-827FAC58A8FDFA22"
        );
        assert_eq!(find_release("Ventura").unwrap().version, "13");
        assert_eq!(find_release("14").unwrap().shortname, "sonoma");
        assert_eq!(find_release("Big Sur").unwrap().shortname, "big-sur");
        assert_eq!(
            find_release("macos-monterey").unwrap().shortname,
            "monterey"
        );
        assert_eq!(find_release("macOS Sequoia").unwrap().shortname, "sequoia");
        assert!(find_release("leopard").is_none());
        for r in MACOS_RELEASES {
            assert!(
                r.board_id.starts_with("Mac-") && r.board_id.len() == 20,
                "{r:?}"
            );
        }
    }

    #[test]
    fn request_body_format() {
        let req = RecoveryRequest::for_release(find_release("sonoma").unwrap());
        let body = req.body_with_ids("0123456789ABCDEF", "K", "FG");
        assert_eq!(
            body,
            "cid=0123456789ABCDEF\nsn=00000000000000000\nbid=Mac-827FAC58A8FDFA22\nk=K\nfg=FG\nos=default"
        );
        let random = req.body();
        let cid = random.lines().next().unwrap().strip_prefix("cid=").unwrap();
        assert_eq!(cid.len(), 16);
        assert!(cid
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase()));
        assert_eq!(random_hex(64).len(), 64);
    }

    #[test]
    fn parses_response_fixture() {
        let info = parse_recovery_response(RESPONSE).unwrap();
        assert_eq!(info.product_id.as_deref(), Some("041-91758"));
        assert!(info.image_url.starts_with("http://oscdn.apple.com/"));
        assert!(info.image_url.ends_with("BaseSystem.dmg"));
        assert!(info.chunklist_url.ends_with("BaseSystem.chunklist"));
        assert!(info.image_token.starts_with("expires="));
        assert!(info.chunklist_token.contains("~md5="));
        assert!(parse_recovery_response("AP: x\nAU: http://a/b\n").is_err());
    }

    #[test]
    fn session_cookie_extraction() {
        assert_eq!(
            extract_session_cookie(["session=abc123; Path=/; HttpOnly"]).as_deref(),
            Some("session=abc123")
        );
        assert_eq!(
            extract_session_cookie(["other=1", "Path=/; session=zz"]).as_deref(),
            Some("session=zz")
        );
        assert_eq!(extract_session_cookie(["session=; Path=/"]), None);
    }

    #[test]
    fn content_range() {
        assert_eq!(
            parse_content_range("bytes 100-199/200"),
            Some((100, Some(200)))
        );
        assert_eq!(parse_content_range("bytes 5-9/*"), Some((5, None)));
        assert_eq!(parse_content_range("items 1-2/3"), None);
    }

    #[test]
    fn chunklist_roundtrip() {
        let data: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
        let cl = build_chunklist(&data, 4096);
        let chunks = parse_chunklist(&cl).unwrap();
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks.iter().map(|c| c.size).sum::<u32>(), 10_000);
        assert!(parse_chunklist(&cl[..20]).is_err());
        let mut bad = cl.clone();
        bad[0] = 0;
        assert!(parse_chunklist(&bad).is_err());
    }

    #[tokio::test]
    async fn verify_detects_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("img");
        let data = vec![7u8; 9000];
        let chunks = parse_chunklist(&build_chunklist(&data, 4000)).unwrap();
        tokio::fs::write(&path, &data).await.unwrap();
        verify_chunks(&path, &chunks).await.unwrap();
        let mut corrupt = data.clone();
        corrupt[8500] = 0;
        tokio::fs::write(&path, &corrupt).await.unwrap();
        assert!(verify_chunks(&path, &chunks).await.is_err());
        tokio::fs::write(&path, &data[..100]).await.unwrap();
        assert!(verify_chunks(&path, &chunks).await.is_err());
    }
}
