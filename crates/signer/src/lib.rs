//! # winios-signer
//!
//! iOS code signing & provisioning: local `zsign` re-signing, AltServer /
//! Sideloadly hand-off, and Apple Developer certificate + profile injection into
//! the build container's keychain.
//!
//! **Public API contract** (see `CLAUDE.md`): [`Signer`], [`SignedArtifact`],
//! [`SigningIdentity`], [`ProvisioningProfile`].
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use winios_core::{CoreError, EventBus, SharedRunner, SigningConfig, VmConfig};

/// Errors from the signer.
#[derive(Debug, thiserror::Error)]
pub enum SignError {
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error("signing is not configured: {0}")]
    NotConfigured(String),
    #[error("provisioning profile is invalid: {0}")]
    InvalidProfile(String),
    #[error("provisioning profile expired at {0}")]
    ProfileExpired(DateTime<Utc>),
    #[error("certificate password environment variable `{0}` is not set")]
    MissingPassword(String),
}

/// Result alias for this crate.
pub type Result<T, E = SignError> = std::result::Result<T, E>;

/// Parsed `.mobileprovision`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvisioningProfile {
    pub name: String,
    pub uuid: String,
    pub team_id: String,
    pub app_id: String,
    pub expiration: DateTime<Utc>,
    pub provisioned_devices: Vec<String>,
    pub get_task_allow: bool,
}

/// A code signing identity (certificate).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SigningIdentity {
    pub common_name: String,
    pub team_id: Option<String>,
    pub sha1: Option<String>,
}

/// A signed IPA.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedArtifact {
    pub ipa_path: PathBuf,
    pub bundle_id: Option<String>,
    pub profile: Option<ProvisioningProfile>,
}

/// Code signer.
#[derive(Debug, Clone)]
pub struct Signer {
    runner: SharedRunner,
    config: SigningConfig,
    vm: VmConfig,
    bus: EventBus,
}

impl Signer {
    /// Create a signer.
    pub fn new(runner: SharedRunner, config: SigningConfig, vm: VmConfig, bus: EventBus) -> Self {
        Self {
            runner,
            config,
            vm,
            bus,
        }
    }

    /// Sign `ipa` according to [`SigningConfig::mode`]. Publishes `AppEvent::SignProgress`.
    pub async fn sign(&self, ipa: &Path) -> Result<SignedArtifact> {
        let _ = (&self.runner, &self.config, &self.vm, &self.bus, ipa);
        Err(CoreError::NotImplemented("Signer::sign").into())
    }

    /// Parse a `.mobileprovision` file (CMS-wrapped plist).
    pub fn parse_profile(path: &Path) -> Result<ProvisioningProfile> {
        let _ = path;
        Err(CoreError::NotImplemented("Signer::parse_profile").into())
    }

    /// List identities available in the build container keychain.
    pub async fn list_identities(&self) -> Result<Vec<SigningIdentity>> {
        Err(CoreError::NotImplemented("Signer::list_identities").into())
    }
}
