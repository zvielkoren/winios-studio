//! Persistent update-check bookkeeping (`%LOCALAPPDATA%\WinIOS-Studio\state\update-check.json`).

use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use winios_core::UpdateConfig;

use crate::Result;

/// When the last automatic check ran and what it found.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct UpdateState {
    pub last_checked: Option<DateTime<Utc>>,
    pub last_seen_version: Option<String>,
}

impl UpdateState {
    /// Default state file location.
    pub fn default_path() -> Result<PathBuf> {
        Ok(winios_core::paths::local_data_dir()?
            .join("state")
            .join("update-check.json"))
    }

    /// Load state; a missing or corrupt file yields the default state.
    pub async fn load(path: &Path) -> Self {
        match tokio::fs::read(path).await {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|err| {
                tracing::debug!(%err, "ignoring corrupt update state");
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    /// Persist state (creating parent directories).
    pub async fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let json = serde_json::to_vec_pretty(self).map_err(winios_core::CoreError::from)?;
        let tmp = path.with_extension("json.tmp");
        tokio::fs::write(&tmp, json).await?;
        tokio::fs::rename(&tmp, path).await?;
        Ok(())
    }
}

/// Whether an automatic (startup) check is due.
pub fn should_auto_check(state: &UpdateState, config: &UpdateConfig, now: DateTime<Utc>) -> bool {
    if !config.check_on_startup {
        return false;
    }
    match state.last_checked {
        None => true,
        // A clock that jumped backwards should not suppress checks forever.
        Some(last) if last > now => true,
        Some(last) => now - last >= Duration::hours(i64::from(config.check_interval_hours.max(1))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_logic() {
        let cfg = UpdateConfig::default();
        let now = Utc::now();
        assert!(should_auto_check(&UpdateState::default(), &cfg, now));
        let recent = UpdateState {
            last_checked: Some(now - Duration::hours(1)),
            ..Default::default()
        };
        assert!(!should_auto_check(&recent, &cfg, now));
        let old = UpdateState {
            last_checked: Some(now - Duration::hours(25)),
            ..Default::default()
        };
        assert!(should_auto_check(&old, &cfg, now));
        let future = UpdateState {
            last_checked: Some(now + Duration::hours(5)),
            ..Default::default()
        };
        assert!(should_auto_check(&future, &cfg, now));
        let off = UpdateConfig {
            check_on_startup: false,
            ..UpdateConfig::default()
        };
        assert!(!should_auto_check(&UpdateState::default(), &off, now));
    }

    #[tokio::test]
    async fn round_trip_and_corrupt_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s").join("update-check.json");
        assert_eq!(UpdateState::load(&p).await, UpdateState::default());
        let s = UpdateState {
            last_checked: Some(Utc::now()),
            last_seen_version: Some("0.2.0".into()),
        };
        s.save(&p).await.unwrap();
        assert_eq!(UpdateState::load(&p).await, s);
        tokio::fs::write(&p, b"{not json").await.unwrap();
        assert_eq!(UpdateState::load(&p).await, UpdateState::default());
    }
}
