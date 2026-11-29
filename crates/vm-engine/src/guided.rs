//! [`VmEngine`] operations for the guided first-run setup (see [`crate::provision`]).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use tokio_util::sync::CancellationToken;
use winios_core::{CommandSpec, CoreError, StreamLine, VmPhase};

use crate::docker::GUEST_VNC_PORT;
use crate::provision::{
    self, classify_probe, GuestSshStatus, ProvisionReport, ProvisionStepResult, StepAction,
    StepOutcome, ASKPASS_FILE_NAME, ASKPASS_SCRIPT, GUEST_STEPS, KEY_FILE_NAME, STEP_PRELUDE,
};
use crate::{ssh, Result, SetupOptions, VmEngine, VmError, DOCKER_START_TIMEOUT, DOCKER_TIMEOUT};

/// Lines of output kept for a failed step's error message.
const FAIL_TAIL: usize = 12;

/// The WinIOS SSH key pair on Windows.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshKeyPair {
    /// Private key file (store this in `vm.sshKeyPath`).
    pub private_key: PathBuf,
    /// One-line OpenSSH public key.
    pub public_key: String,
}

/// Directory holding the WinIOS SSH key and askpass helper.
pub fn ssh_dir() -> Result<PathBuf> {
    Ok(winios_core::paths::local_data_dir()?.join("ssh"))
}

impl VmEngine {
    /// Use `key` for SSH (after [`VmEngine::ensure_ssh_key`]).
    pub fn with_ssh_key(mut self, key: PathBuf) -> Self {
        self.config.ssh_key_path = Some(key);
        self
    }

    /// Probe SSH and say what the guest needs next. A stale host key from a
    /// recreated container is removed from `known_hosts` automatically.
    #[tracing::instrument(skip(self))]
    pub async fn guest_ssh_status(&self) -> Result<GuestSshStatus> {
        for attempt in 0..2 {
            let spec =
                ssh::ssh_probe_command(&self.config, self.settings.boot.probe_connect_timeout);
            let out = match self.runner.run(&spec).await {
                Ok(out) => out,
                Err(e @ CoreError::BinaryNotFound(_)) => return Err(e.into()),
                Err(e) => {
                    tracing::debug!(%e, "ssh probe failed");
                    return Ok(GuestSshStatus::Unreachable);
                }
            };
            let host_changed = out
                .stderr
                .to_ascii_lowercase()
                .contains("remote host identification has changed");
            if host_changed && self.config.is_remote() {
                // Over the internet a changed host key may be an interception; never
                // drop the old key automatically there.
                let host = format!("[{}]:{}", self.config.ssh_host, self.config.ssh_port);
                return Err(VmError::Ssh(format!(
                    "the remote Mac's SSH host key changed. If you did not reinstall macOS, \
                     someone may be intercepting the connection. If you did, trust the new key \
                     with: ssh-keygen -R \"{host}\""
                )));
            }
            if host_changed && attempt == 0 {
                let host = format!("[{}]:{}", self.config.ssh_host, self.config.ssh_port);
                tracing::info!(%host, "removing stale SSH host key (container was recreated)");
                let _ = self
                    .runner
                    .run(&CommandSpec::new("ssh-keygen").args(["-R", host.as_str()]))
                    .await;
                continue;
            }
            return Ok(classify_probe(out.code, &out.stderr));
        }
        Ok(GuestSshStatus::Unreachable)
    }

    /// Whether the container publishes the VNC console (`None` = no container).
    #[tracing::instrument(skip(self))]
    pub async fn console_published(&self) -> Result<Option<bool>> {
        if self.config.is_remote() {
            return Ok(None);
        }
        if self.container_state().await?.is_none() {
            return Ok(None);
        }
        let out = self
            .docker(Self::docker_spec(
                provision::port_bindings_args(&self.config.container_name),
                DOCKER_TIMEOUT,
            ))
            .await?;
        Ok(Some(provision::console_port_published(
            &out.stdout,
            GUEST_VNC_PORT,
        )))
    }

    /// Delete the container, create it again with the VNC console and start it.
    ///
    /// The macOS disk lives in the [`docker::disk_volume_name`] volume and is kept;
    /// only containers created before 1.0.6 (disk inside the container) lose it.
    ///
    /// [`docker::disk_volume_name`]: crate::docker::disk_volume_name
    #[tracing::instrument(skip(self, cancel))]
    pub async fn recreate_container(&self, cancel: CancellationToken) -> Result<()> {
        if self.config.is_remote() {
            return Err(self.remote_only_error("reinstall"));
        }
        if self.container_state().await?.is_some() {
            self.publish_state(VmPhase::Stopping, Some("removing the old VM".into()));
            self.docker(Self::docker_spec(
                ["rm", "-f", self.config.container_name.as_str()],
                DOCKER_START_TIMEOUT,
            ))
            .await?;
        }
        self.setup_with_cancel(SetupOptions::default(), cancel)
            .await?;
        self.boot_for_install().await
    }

    /// Start the container without waiting for SSH (macOS may still need to be
    /// installed over the VNC console).
    #[tracing::instrument(skip(self))]
    pub async fn boot_for_install(&self) -> Result<()> {
        if self.config.is_remote() {
            return Err(self.remote_only_error("start"));
        }
        let state = self.container_state().await?.ok_or(VmError::NotInstalled)?;
        if !(state.running && !state.paused) {
            self.publish_state(VmPhase::Starting, None);
            let verb = if state.paused { "unpause" } else { "start" };
            self.docker(Self::docker_spec(
                [verb, self.config.container_name.as_str()],
                DOCKER_START_TIMEOUT,
            ))
            .await?;
        }
        self.publish_state(
            VmPhase::Booting,
            Some(format!(
                "macOS console: VNC {}",
                crate::docker::vnc_address()
            )),
        );
        Ok(())
    }

    /// Open a VNC viewer on the console. Returns the viewer used, or `None`
    /// when no known viewer is installed.
    #[tracing::instrument(skip(self))]
    pub async fn open_console(&self) -> Result<Option<String>> {
        for viewer in provision::VNC_VIEWERS {
            if tokio::fs::try_exists(viewer).await.unwrap_or(false) {
                let spec = CommandSpec::new("cmd")
                    .args(["/C", "start", ""])
                    .arg(*viewer)
                    .args(provision::vnc_viewer_args(viewer));
                self.runner.run_checked(&spec).await?;
                return Ok(Some((*viewer).to_string()));
            }
        }
        Ok(None)
    }

    /// Create the WinIOS SSH key (and askpass helper) in `dir` unless present.
    #[tracing::instrument(skip(self))]
    pub async fn ensure_ssh_key(&self, dir: &Path) -> Result<SshKeyPair> {
        tokio::fs::create_dir_all(dir).await?;
        let private_key = dir.join(KEY_FILE_NAME);
        let public_path = dir.join(format!("{KEY_FILE_NAME}.pub"));
        if !tokio::fs::try_exists(&private_key).await.unwrap_or(false) {
            self.runner
                .run_checked(&provision::keygen_spec(&private_key))
                .await?;
        }
        tokio::fs::write(dir.join(ASKPASS_FILE_NAME), ASKPASS_SCRIPT).await?;
        let public_key = tokio::fs::read_to_string(&public_path)
            .await?
            .trim()
            .to_string();
        if !provision::is_valid_public_key(&public_key) {
            return Err(VmError::Ssh(format!(
                "unexpected public key format in {}",
                public_path.display()
            )));
        }
        Ok(SshKeyPair {
            private_key,
            public_key,
        })
    }

    /// Use the macOS password once to authorize `key` (and optionally grant
    /// passwordless `sudo`), then verify key-based login. The password is
    /// passed to `ssh` through the environment/stdin and never stored.
    #[tracing::instrument(skip(self, password))]
    pub async fn authorize_guest(
        &self,
        password: &str,
        key: &SshKeyPair,
        grant_sudo: bool,
    ) -> Result<()> {
        let script =
            provision::authorize_script(&key.public_key, &self.config.ssh_user, grant_sudo)
                .ok_or_else(|| VmError::Ssh("invalid SSH user name or public key".into()))?;
        let askpass = key
            .private_key
            .parent()
            .map(|d| d.join(ASKPASS_FILE_NAME))
            .ok_or_else(|| VmError::Ssh("SSH key has no parent directory".into()))?;
        let spec = provision::password_ssh_spec(&self.config, &askpass, password, &script);
        let out = self.runner.run(&spec).await?;
        if !out.success() {
            let err = out.stderr.trim();
            let lower = err.to_ascii_lowercase();
            return Err(VmError::Ssh(
                if lower.contains("permission denied") || lower.contains("incorrect password") {
                    format!(
                        "macOS rejected the password for user `{}` (check the account name in Settings → VM)",
                        self.config.ssh_user
                    )
                } else if err.is_empty() {
                    format!("authorizing the key failed (exit {:?})", out.code)
                } else {
                    err.lines().rev().take(4).collect::<Vec<_>>().join(" | ")
                },
            ));
        }
        let with_key = self.clone().with_ssh_key(key.private_key.clone());
        match with_key.guest_ssh_status().await? {
            GuestSshStatus::Ready => {}
            other => {
                return Err(VmError::Ssh(format!(
                    "key was installed but key login still fails ({other:?})"
                )))
            }
        }
        if self.config.is_remote() {
            // A remote Mac's SSH is reachable from the internet: now that the key
            // works, stop accepting passwords.
            let spec = provision::password_ssh_spec(
                &self.config,
                &askpass,
                password,
                provision::DISABLE_PASSWORD_LOGIN_SCRIPT,
            );
            let out = self.runner.run(&spec).await?;
            if !out.success() {
                return Err(VmError::Ssh(format!(
                    "the key works, but turning off password login failed ({}); \
                     run Connect again or disable it in /etc/ssh/sshd_config.d on the Mac",
                    out.stderr.trim().lines().last().unwrap_or("no output")
                )));
            }
        }
        Ok(())
    }

    /// Install/verify the macOS toolchain step by step ([`GUEST_STEPS`]),
    /// publishing `InstallProgress` (component `guest-<id>`) as it goes.
    #[tracing::instrument(skip(self, cancel))]
    pub async fn provision_guest(&self, cancel: CancellationToken) -> Result<ProvisionReport> {
        let mut steps: Vec<ProvisionStepResult> = Vec::new();
        for step in GUEST_STEPS {
            if cancel.is_cancelled() {
                return Err(CoreError::Cancelled.into());
            }
            let component = format!("guest-{}", step.id);
            let blocked = step.requires.and_then(|req| {
                steps
                    .iter()
                    .find(|s| s.id == req && !s.outcome.is_done())
                    .map(|s| s.title.clone())
            });
            let outcome = if let Some(missing) = blocked {
                StepOutcome::Blocked(format!("needs {missing}"))
            } else if self.guest_check(step.check).await? {
                StepOutcome::AlreadyDone
            } else {
                match step.action {
                    StepAction::Manual(msg) => StepOutcome::NeedsUser(msg.to_string()),
                    StepAction::Install(script) => {
                        self.publish_progress(
                            &component,
                            format!("Installing {}…", step.title),
                            None,
                            false,
                        );
                        match self.guest_stream(&component, script, &cancel).await? {
                            Ok(()) if self.guest_check(step.check).await? => StepOutcome::Installed,
                            Ok(()) => {
                                StepOutcome::Failed("finished but the check still fails".into())
                            }
                            Err(tail) => StepOutcome::Failed(tail),
                        }
                    }
                }
            };
            let msg = match &outcome {
                StepOutcome::AlreadyDone => format!("{} ✓", step.title),
                StepOutcome::Installed => format!("{} installed", step.title),
                StepOutcome::NeedsUser(m) => format!("{}: {m}", step.title),
                StepOutcome::Blocked(m) => format!("{}: {m}", step.title),
                StepOutcome::Failed(m) => format!("{} failed: {m}", step.title),
            };
            self.publish_progress(&component, msg, Some(100.0), true);
            steps.push(ProvisionStepResult {
                id: step.id.to_string(),
                title: step.title.to_string(),
                outcome,
            });
        }
        Ok(ProvisionReport { steps })
    }

    fn guest_script_spec(&self, script: &str) -> CommandSpec {
        self.ssh_spec("/bin/bash -s")
            .stdin(format!("{STEP_PRELUDE}\n{script}\n"))
    }

    /// Run a check script; `true` on exit 0. SSH failures are errors.
    async fn guest_check(&self, script: &str) -> Result<bool> {
        let out = self.runner.run(&self.guest_script_spec(script)).await?;
        if out.code == Some(ssh::SSH_ERROR_EXIT) {
            return Err(VmError::Ssh(out.stderr.trim().to_string()));
        }
        Ok(out.success())
    }

    /// Stream an install script. `Ok(Err(tail))` = the script failed.
    async fn guest_stream(
        &self,
        component: &str,
        script: &str,
        cancel: &CancellationToken,
    ) -> Result<std::result::Result<(), String>> {
        let mut stream = self.runner.stream(&self.guest_script_spec(script)).await?;
        let mut tail: VecDeque<String> = VecDeque::with_capacity(FAIL_TAIL);
        loop {
            let line = tokio::select! {
                l = stream.next_line() => l,
                () = cancel.cancelled() => {
                    stream.cancel();
                    return Err(CoreError::Cancelled.into());
                }
            };
            match line {
                Some(StreamLine::Stdout(l) | StreamLine::Stderr(l)) => {
                    let l = l.trim().to_string();
                    if l.is_empty() {
                        continue;
                    }
                    let shown: String = l.chars().take(160).collect();
                    self.publish_progress(component, shown, None, false);
                    if tail.len() == FAIL_TAIL {
                        tail.pop_front();
                    }
                    tail.push_back(l);
                }
                Some(StreamLine::Exit(Some(0))) => return Ok(Ok(())),
                Some(StreamLine::Exit(Some(ssh::SSH_ERROR_EXIT))) => {
                    return Err(VmError::Ssh(
                        tail.iter().cloned().collect::<Vec<_>>().join(" | "),
                    ))
                }
                Some(StreamLine::Exit(code)) => {
                    let mut t: Vec<String> = tail.into_iter().collect();
                    t.push(format!("(exit {code:?})"));
                    return Ok(Err(t.join("\n")));
                }
                None => return Ok(Err(tail.into_iter().collect::<Vec<_>>().join("\n"))),
            }
        }
    }
}
