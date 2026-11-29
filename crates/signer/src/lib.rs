//! # winios-signer
//!
//! iOS code signing & provisioning: local `zsign` re-signing, AltServer /
//! Sideloadly hand-off, and Apple Developer certificate + profile injection into
//! the build container's keychain.
//!
//! **Public API contract** (see `CLAUDE.md`): [`Signer`], [`SignedArtifact`],
//! [`SigningIdentity`], [`ProvisioningProfile`].
//!
//! ## Modes ([`SigningConfig::mode`])
//!
//! * [`SigningMode::Zsign`] — re-sign on Windows with `zsign`; output is
//!   `<stem>-signed.ipa` next to the input. The profile is validated (expiry,
//!   app-id ↔ bundle id, optional device) before `zsign` runs.
//! * [`SigningMode::Sideloader`] — launch Sideloadly / AltServer and hand the ipa
//!   over; returns the *input* ipa (see [`sideloader`] for free-Apple-ID limits).
//! * [`SigningMode::AppleDeveloper`] — import the `.p12` into a dedicated
//!   `winios.keychain-db` keychain inside the macOS VM and install the profile
//!   (see [`Signer::provision_build_host`]); returns the input ipa.
//! * [`SigningMode::None`] — returns the input unchanged.
//!
//! Secrets: the certificate password is read from the environment variable
//! *named* in [`SigningConfig::certificate_password_env`]; it is never logged
//! (only [`redacted_display`] forms of command lines are traced) and is scrubbed
//! from error messages.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod bundle;
pub mod identity;
pub mod profile;
pub mod remote;
pub mod sideloader;
pub mod zsign;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use winios_core::{
    AppEvent, CommandOutput, CommandSpec, CoreError, EventBus, Notification, NotificationLevel,
    SharedRunner, SignProgress, SigningConfig, SigningMode, VmConfig,
};

pub use bundle::{read_bundle_id, read_bundle_id_from_bytes};
pub use identity::parse_find_identity;
pub use profile::{app_id_matches, extract_plist_bytes, parse_profile_bytes, validate_for};
pub use sideloader::{Sideloader, SideloaderKind};
pub use zsign::{build_zsign_spec, redacted_display, signed_output_path, ZsignArgs};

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
    /// The profile's `application-identifier` does not cover the bundle id.
    #[error("bundle id `{bundle_id}` is not covered by the profile's app id `{app_id}`")]
    BundleIdMismatch { bundle_id: String, app_id: String },
    /// The target device's UDID is not listed in `ProvisionedDevices`.
    #[error("device `{0}` is not included in the provisioning profile")]
    DeviceNotProvisioned(String),
    /// The profile belongs to a different team than [`SigningConfig::team_id`].
    #[error("provisioning profile team `{profile}` does not match configured team `{configured}`")]
    TeamMismatch { profile: String, configured: String },
    /// The `.ipa` is missing or malformed.
    #[error("invalid ipa: {0}")]
    InvalidIpa(String),
    /// Neither Sideloadly nor AltServer is installed.
    #[error("no sideloader found (install Sideloadly or AltServer)")]
    SideloaderNotFound,
    /// A remote provisioning step did not report success.
    #[error("build host provisioning failed: {0}")]
    Provisioning(String),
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

/// Default name of the env var holding the dedicated VM keychain's password.
pub const DEFAULT_KEYCHAIN_PASSWORD_ENV: &str = "WINIOS_KEYCHAIN_PASSWORD";

type EnvFn = dyn Fn(&str) -> Option<String> + Send + Sync;

/// Source of environment variables (the process environment by default;
/// injectable for tests). Values are never printed by `Debug`.
#[derive(Clone)]
pub struct EnvSource(Arc<EnvFn>);

impl EnvSource {
    /// Read from the real process environment.
    pub fn process() -> Self {
        Self(Arc::new(|k| std::env::var(k).ok()))
    }

    /// Use a custom lookup function.
    pub fn from_fn<F>(f: F) -> Self
    where
        F: Fn(&str) -> Option<String> + Send + Sync + 'static,
    {
        Self(Arc::new(f))
    }

    /// Fixed set of variables (everything else is unset).
    pub fn from_pairs<I, K, V>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        let map: std::collections::HashMap<String, String> = pairs
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        Self(Arc::new(move |k| map.get(k).cloned()))
    }

    /// Look up `key`.
    pub fn get(&self, key: &str) -> Option<String> {
        (self.0)(key)
    }
}

impl Default for EnvSource {
    fn default() -> Self {
        Self::process()
    }
}

impl fmt::Debug for EnvSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EnvSource(..)")
    }
}

/// Code signer.
#[derive(Debug, Clone)]
pub struct Signer {
    runner: SharedRunner,
    config: SigningConfig,
    vm: VmConfig,
    bus: EventBus,
    env: EnvSource,
    keychain_password_env: String,
}

impl Signer {
    /// Create a signer.
    pub fn new(runner: SharedRunner, config: SigningConfig, vm: VmConfig, bus: EventBus) -> Self {
        Self {
            runner,
            config,
            vm,
            bus,
            env: EnvSource::process(),
            keychain_password_env: DEFAULT_KEYCHAIN_PASSWORD_ENV.to_string(),
        }
    }

    /// Replace the environment source (tests, or a GUI-provided secret store).
    pub fn with_env_source(mut self, env: EnvSource) -> Self {
        self.env = env;
        self
    }

    /// Name of the env var holding the VM keychain password. When the variable is
    /// unset a random password is generated and the keychain is re-created.
    pub fn with_keychain_password_env(mut self, name: impl Into<String>) -> Self {
        self.keychain_password_env = name.into();
        self
    }

    /// The signing configuration in use.
    pub fn config(&self) -> &SigningConfig {
        &self.config
    }

    /// Sign `ipa` according to [`SigningConfig::mode`]. Publishes `AppEvent::SignProgress`.
    pub async fn sign(&self, ipa: &Path) -> Result<SignedArtifact> {
        self.sign_for_device(ipa, None).await
    }

    /// Like [`Signer::sign`], additionally checking that `device_udid` is included
    /// in the provisioning profile (Zsign / AppleDeveloper modes).
    #[tracing::instrument(skip(self), fields(ipa = %ipa.display(), mode = ?self.config.mode))]
    pub async fn sign_for_device(
        &self,
        ipa: &Path,
        device_udid: Option<&str>,
    ) -> Result<SignedArtifact> {
        let result = match self.config.mode {
            SigningMode::None => self.sign_none(ipa).await,
            SigningMode::Zsign => self.sign_zsign(ipa, device_udid).await,
            SigningMode::Sideloader => self.sign_sideloader(ipa).await,
            SigningMode::AppleDeveloper => self.sign_apple_developer(ipa, device_udid).await,
        };
        match &result {
            Ok(artifact) => self.progress(
                "done",
                format!("signing finished: {}", artifact.ipa_path.display()),
            ),
            Err(err) => {
                tracing::warn!(%err, "signing failed");
                self.progress("failed", err.to_string());
            }
        }
        result
    }

    /// Parse a `.mobileprovision` file (CMS-wrapped plist).
    pub fn parse_profile(path: &Path) -> Result<ProvisioningProfile> {
        let data = std::fs::read(path).map_err(|e| {
            SignError::InvalidProfile(format!("cannot read {}: {e}", path.display()))
        })?;
        parse_profile_bytes(&data)
    }

    /// Async variant of [`Signer::parse_profile`] (non-blocking IO).
    pub async fn parse_profile_async(path: &Path) -> Result<ProvisioningProfile> {
        let data = tokio::fs::read(path).await.map_err(|e| {
            SignError::InvalidProfile(format!("cannot read {}: {e}", path.display()))
        })?;
        parse_profile_bytes(&data)
    }

    /// List identities available in the build container keychain.
    #[tracing::instrument(skip(self))]
    pub async fn list_identities(&self) -> Result<Vec<SigningIdentity>> {
        let spec = remote::ssh_spec(&self.vm, &remote::find_identity_command());
        let out = self.run_redacted(&spec, &[]).await?;
        Ok(parse_find_identity(&out.stdout))
    }

    /// Inject the configured certificate and provisioning profile into the macOS
    /// build host: dedicated `winios.keychain-db` keychain (created / unlocked,
    /// 6 h auto-lock, `.p12` imported for `codesign`, partition list set, added to
    /// the user search list) and `~/Library/MobileDevice/Provisioning
    /// Profiles/<UUID>.mobileprovision`.
    ///
    /// Call this **before** `xcodebuild` so the build can sign with the identity.
    #[tracing::instrument(skip(self))]
    pub async fn provision_build_host(&self) -> Result<ProvisioningProfile> {
        let cert_path = self.certificate_path()?;
        let profile_path = self.profile_path()?;
        let p12_password = self.certificate_password()?;

        self.progress("profile", "reading provisioning profile");
        let profile_bytes = tokio::fs::read(profile_path).await.map_err(|e| {
            SignError::InvalidProfile(format!("cannot read {}: {e}", profile_path.display()))
        })?;
        let profile = parse_profile_bytes(&profile_bytes)?;
        self.check_team(&profile)?;
        if profile.is_expired_at(Utc::now()) {
            return Err(SignError::ProfileExpired(profile.expiration));
        }
        let p12 = tokio::fs::read(cert_path).await.map_err(|e| {
            SignError::NotConfigured(format!(
                "cannot read certificate {}: {e}",
                cert_path.display()
            ))
        })?;

        self.progress(
            "profile",
            format!(
                "installing provisioning profile {} ({})",
                profile.name, profile.uuid
            ),
        );
        let spec = remote::ssh_spec(
            &self.vm,
            &remote::bash_command(&remote::install_profile_script(&profile.uuid)?),
        )
        .stdin(remote::install_profile_stdin(&profile_bytes));
        let out = self.run_redacted(&spec, &[]).await?;
        if !out.stdout.contains(remote::PROFILE_READY_MARKER) {
            return Err(SignError::Provisioning(
                "profile installation did not confirm success".into(),
            ));
        }

        self.progress(
            "keychain",
            format!("importing certificate into {}", remote::KEYCHAIN_NAME),
        );
        let keychain_password = self
            .env
            .get(&self.keychain_password_env)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
        let stdin = remote::keychain_import_stdin(&p12_password, &keychain_password, &p12)?;
        let spec = remote::ssh_spec(
            &self.vm,
            &remote::bash_command(&remote::keychain_import_script()),
        )
        .stdin(stdin);
        let out = self
            .run_redacted(&spec, &[&p12_password, &keychain_password])
            .await?;
        if !out.stdout.contains(remote::KEYCHAIN_READY_MARKER) {
            return Err(SignError::Provisioning(
                "keychain import did not confirm success".into(),
            ));
        }
        self.progress(
            "keychain",
            "certificate imported; keychain unlocked for codesign",
        );
        Ok(profile)
    }

    // ------------------------------------------------------------------
    // modes
    // ------------------------------------------------------------------

    async fn sign_none(&self, ipa: &Path) -> Result<SignedArtifact> {
        self.progress("skip", "signing disabled; using the ipa as-is");
        Ok(SignedArtifact {
            ipa_path: ipa.to_path_buf(),
            bundle_id: self.best_effort_bundle_id(ipa).await,
            profile: None,
        })
    }

    async fn sign_zsign(&self, ipa: &Path, device_udid: Option<&str>) -> Result<SignedArtifact> {
        ensure_ipa_exists(ipa).await?;
        let cert_path = self.certificate_path()?;
        let profile_path = self.profile_path()?;

        self.progress("profile", "validating provisioning profile");
        let profile = Self::parse_profile_async(profile_path).await?;
        self.check_team(&profile)?;
        let bundle_id = match &self.config.bundle_id_override {
            Some(id) => id.clone(),
            None => read_bundle_id(ipa).await?,
        };
        validate_for(&profile, &bundle_id, device_udid, Utc::now())?;
        let password = self.certificate_password()?;

        let output = signed_output_path(ipa);
        let spec = build_zsign_spec(&ZsignArgs {
            certificate: cert_path,
            password: &password,
            profile: profile_path,
            bundle_id: self.config.bundle_id_override.as_deref(),
            output: &output,
            input: ipa,
        });
        self.progress("zsign", format!("re-signing {bundle_id} with zsign"));
        tracing::info!(cmd = %redacted_display(&spec), "running zsign");
        let out = self.run_redacted(&spec, &[&password]).await?;
        for line in out.stdout.lines().filter(|l| !l.trim().is_empty()) {
            tracing::debug!(line = %zsign::scrub(line, &[&password]), "zsign");
        }
        if !tokio::fs::try_exists(&output).await.unwrap_or(false) {
            return Err(SignError::Core(CoreError::CommandFailed {
                command: redacted_display(&spec),
                code: out.code,
                stderr: format!("zsign did not produce {}", output.display()),
            }));
        }
        Ok(SignedArtifact {
            ipa_path: output,
            bundle_id: Some(bundle_id),
            profile: Some(profile),
        })
    }

    async fn sign_sideloader(&self, ipa: &Path) -> Result<SignedArtifact> {
        ensure_ipa_exists(ipa).await?;
        self.progress("sideloader", "looking for Sideloadly / AltServer");
        let env = self.env.clone();
        let found = sideloader::detect_sideloader(move |k| env.get(k))
            .await
            .ok_or(SignError::SideloaderNotFound)?;
        let spec = sideloader::launch_spec(&found, ipa)?;
        self.progress(
            "sideloader",
            format!("launching {}", found.kind.display_name()),
        );
        self.run_redacted(&spec, &[]).await?;
        let message = sideloader::handoff_message(&found, ipa);
        self.bus.publish(AppEvent::Notification(Notification {
            level: NotificationLevel::Info,
            title: format!("Continue in {}", found.kind.display_name()),
            message: message.clone(),
        }));
        self.progress("sideloader", message);
        Ok(SignedArtifact {
            ipa_path: ipa.to_path_buf(),
            bundle_id: self.best_effort_bundle_id(ipa).await,
            profile: None,
        })
    }

    async fn sign_apple_developer(
        &self,
        ipa: &Path,
        device_udid: Option<&str>,
    ) -> Result<SignedArtifact> {
        let bundle_id = match &self.config.bundle_id_override {
            Some(id) => Some(id.clone()),
            None => self.best_effort_bundle_id(ipa).await,
        };
        let profile = self.provision_build_host().await?;
        if let Some(bundle) = &bundle_id {
            validate_for(&profile, bundle, device_udid, Utc::now())?;
        }
        Ok(SignedArtifact {
            ipa_path: ipa.to_path_buf(),
            bundle_id,
            profile: Some(profile),
        })
    }

    // ------------------------------------------------------------------
    // helpers
    // ------------------------------------------------------------------

    fn progress(&self, stage: &str, message: impl Into<String>) {
        let message = message.into();
        tracing::debug!(stage, %message, "sign progress");
        self.bus.publish(AppEvent::SignProgress(SignProgress {
            stage: stage.to_string(),
            message,
        }));
    }

    fn certificate_path(&self) -> Result<&Path> {
        self.config
            .certificate_path
            .as_deref()
            .ok_or_else(|| SignError::NotConfigured("no certificate (.p12) path configured".into()))
    }

    fn profile_path(&self) -> Result<&Path> {
        self.config.provisioning_profile.as_deref().ok_or_else(|| {
            SignError::NotConfigured("no provisioning profile (.mobileprovision) configured".into())
        })
    }

    fn certificate_password(&self) -> Result<String> {
        let name = self
            .config
            .certificate_password_env
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                SignError::NotConfigured(
                    "no certificate password environment variable configured".into(),
                )
            })?;
        self.env
            .get(name)
            .ok_or_else(|| SignError::MissingPassword(name.to_string()))
    }

    fn check_team(&self, profile: &ProvisioningProfile) -> Result<()> {
        match self.config.team_id.as_deref().filter(|t| !t.is_empty()) {
            Some(team) if team != profile.team_id => Err(SignError::TeamMismatch {
                profile: profile.team_id.clone(),
                configured: team.to_string(),
            }),
            _ => Ok(()),
        }
    }

    async fn best_effort_bundle_id(&self, ipa: &Path) -> Option<String> {
        if let Some(id) = &self.config.bundle_id_override {
            return Some(id.clone());
        }
        match read_bundle_id(ipa).await {
            Ok(id) => Some(id),
            Err(err) => {
                tracing::debug!(%err, "could not read bundle id");
                None
            }
        }
    }

    /// Run `spec`, requiring success, with every error message redacted.
    async fn run_redacted(&self, spec: &CommandSpec, secrets: &[&str]) -> Result<CommandOutput> {
        let shown = redacted_display(spec);
        tracing::debug!(cmd = %shown, "running");
        let out = self.runner.run(spec).await.map_err(|e| match e {
            CoreError::Timeout { seconds, .. } => CoreError::Timeout {
                command: shown.clone(),
                seconds,
            },
            CoreError::CommandFailed { code, stderr, .. } => CoreError::CommandFailed {
                command: shown.clone(),
                code,
                stderr: zsign::scrub(&stderr, secrets),
            },
            other => other,
        })?;
        if out.success() {
            return Ok(out);
        }
        let detail = if out.stderr.trim().is_empty() {
            out.stdout.trim()
        } else {
            out.stderr.trim()
        };
        Err(SignError::Core(CoreError::CommandFailed {
            command: shown,
            code: out.code,
            stderr: zsign::scrub(detail, secrets),
        }))
    }
}

async fn ensure_ipa_exists(ipa: &Path) -> Result<()> {
    match tokio::fs::metadata(ipa).await {
        Ok(m) if m.is_file() => Ok(()),
        Ok(_) => Err(SignError::InvalidIpa(format!(
            "{} is not a file",
            ipa.display()
        ))),
        Err(e) => Err(SignError::InvalidIpa(format!(
            "cannot access {}: {e}",
            ipa.display()
        ))),
    }
}
