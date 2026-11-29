//! GitHub Releases REST API types and response handling.

use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::{Result, UpdateError};

/// A release as returned by `GET /repos/{owner}/{repo}/releases`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GhRelease {
    pub tag_name: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub published_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub assets: Vec<GhAsset>,
}

/// A release asset.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GhAsset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
    /// `"sha256:<hex>"` (GitHub computes this for assets uploaded since mid-2025).
    #[serde(default)]
    pub digest: Option<String>,
}

impl GhAsset {
    /// Lowercase hex SHA-256 from the `digest` field, if present and well formed.
    pub fn sha256(&self) -> Option<String> {
        let hex = self.digest.as_deref()?.strip_prefix("sha256:")?;
        (hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()))
            .then(|| hex.to_ascii_lowercase())
    }
}

fn reset_time(resp: &reqwest::Response) -> Option<DateTime<Utc>> {
    let secs: i64 = resp
        .headers()
        .get("x-ratelimit-reset")?
        .to_str()
        .ok()?
        .parse()
        .ok()?;
    DateTime::from_timestamp(secs, 0)
}

/// Map HTTP status codes to [`UpdateError`]s and decode the JSON body.
pub(crate) async fn decode_response<T: serde::de::DeserializeOwned>(
    resp: reqwest::Response,
    repo: &str,
) -> Result<T> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp.json::<T>().await?);
    }
    let remaining_zero = resp
        .headers()
        .get("x-ratelimit-remaining")
        .and_then(|v| v.to_str().ok())
        == Some("0");
    match status.as_u16() {
        404 => Err(UpdateError::RepoNotFound(repo.to_string())),
        429 => Err(UpdateError::RateLimited {
            reset: reset_time(&resp),
        }),
        403 if remaining_zero => Err(UpdateError::RateLimited {
            reset: reset_time(&resp),
        }),
        code => {
            let body = resp.text().await.unwrap_or_default();
            let detail: String = body.chars().take(200).collect();
            Err(UpdateError::Status {
                status: code,
                detail,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_parsing() {
        let mut a = GhAsset {
            name: "x".into(),
            browser_download_url: "u".into(),
            size: 1,
            digest: Some(format!("sha256:{}", "AB".repeat(32))),
        };
        assert_eq!(a.sha256(), Some("ab".repeat(32)));
        a.digest = Some("md5:abc".into());
        assert_eq!(a.sha256(), None);
        a.digest = Some("sha256:zz".into());
        assert_eq!(a.sha256(), None);
    }
}
