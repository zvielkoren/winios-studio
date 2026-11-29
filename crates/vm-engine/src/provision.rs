//! Guided first-run setup of the macOS guest.
//!
//! What can be automated after the user installs macOS (over the VNC console)
//! and turns on Remote Login:
//!
//! 1. [`classify_probe`] tells "no sshd yet" apart from "sshd up, key not
//!    authorized" so the UI can show the right next step.
//! 2. [`keygen_spec`] creates a WinIOS SSH key on Windows.
//! 3. [`password_ssh_spec`] + [`authorize_script`] use the macOS password
//!    **once** (held in memory only, handed to `ssh` through `SSH_ASKPASS` and to
//!    `sudo -S` through stdin) to install that key and, optionally, passwordless
//!    `sudo` inside the VM.
//! 4. [`GUEST_STEPS`] installs Command Line Tools, Homebrew, CocoaPods and
//!    Flutter, then configures Xcode once the user installed it from the App
//!    Store (Apple ID sign-in cannot be automated).
//!
//! Everything here is a pure function; [`crate::VmEngine`] runs the commands.

use std::path::Path;

use winios_core::{CommandSpec, VmConfig};

/// Environment variable carrying the guest password to the askpass helper.
/// Set only on the single `ssh` child process; never stored or logged.
pub const PASSWORD_ENV: &str = "WINIOS_GUEST_PASSWORD";

/// File name of the WinIOS SSH private key (in `%LOCALAPPDATA%\WinIOS-Studio\ssh`).
pub const KEY_FILE_NAME: &str = "winios_ed25519";

/// Askpass helper written next to the key. It contains no secret: it prints
/// [`PASSWORD_ENV`] from its own environment.
pub const ASKPASS_FILE_NAME: &str = "askpass.cmd";

/// Contents of the askpass helper.
pub const ASKPASS_SCRIPT: &str = "@powershell -NoProfile -NonInteractive -Command \"[Console]::Out.Write($env:WINIOS_GUEST_PASSWORD)\"\r\n";

/// What an SSH probe says about the guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GuestSshStatus {
    /// Nothing answers SSH yet (macOS still installing, or Remote Login off).
    Unreachable,
    /// macOS answers SSH but our key is not authorized yet.
    NeedsKey,
    /// Key-based SSH works.
    Ready,
}

/// Classify a `BatchMode=yes` SSH probe.
pub fn classify_probe(code: Option<i32>, stderr: &str) -> GuestSshStatus {
    if code == Some(0) {
        return GuestSshStatus::Ready;
    }
    let s = stderr.to_ascii_lowercase();
    if s.contains("permission denied")
        || s.contains("too many authentication failures")
        || s.contains("no supported authentication methods")
    {
        GuestSshStatus::NeedsKey
    } else {
        GuestSshStatus::Unreachable
    }
}

/// `ssh-keygen -t ed25519 -N "" -C winios-studio -q -f <key>`.
pub fn keygen_spec(key: &Path) -> CommandSpec {
    CommandSpec::new("ssh-keygen")
        .args(["-t", "ed25519", "-N", "", "-C", "winios-studio", "-q", "-f"])
        .arg(key.to_string_lossy().into_owned())
}

/// Whether `pubkey` is a single, well-formed OpenSSH public key line that is
/// safe to embed in single quotes.
pub fn is_valid_public_key(pubkey: &str) -> bool {
    let mut parts = pubkey.split_whitespace();
    let (Some(kind), Some(body)) = (parts.next(), parts.next()) else {
        return false;
    };
    kind.starts_with("ssh-")
        && !pubkey.contains(['\'', '\n', '\r', '\\', '"', '$', '`'])
        && body
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='))
}

/// Whether `user` is a plain macOS short user name.
pub fn is_valid_user(user: &str) -> bool {
    !user.is_empty()
        && user.len() <= 64
        && user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// Remote script that authorizes `pubkey` and optionally grants the SSH user
/// passwordless `sudo` (`/etc/sudoers.d/winios`, validated with `visudo -c`).
/// `sudo -S` reads the password from stdin.
pub fn authorize_script(pubkey: &str, user: &str, grant_sudo: bool) -> Option<String> {
    if !is_valid_public_key(pubkey) || !is_valid_user(user) {
        return None;
    }
    let key = pubkey.trim();
    let mut s = format!(
        "set -e; umask 077; mkdir -p ~/.ssh; touch ~/.ssh/authorized_keys; \
         grep -qxF '{key}' ~/.ssh/authorized_keys || echo '{key}' >> ~/.ssh/authorized_keys; \
         chmod 700 ~/.ssh; chmod 600 ~/.ssh/authorized_keys"
    );
    if grant_sudo {
        s.push_str(&format!(
            "; sudo -S -p '' /bin/sh -c 'printf \"%s\\n\" \"{user} ALL=(ALL) NOPASSWD: ALL\" > /tmp/winios.sudoers \
             && /usr/sbin/visudo -cf /tmp/winios.sudoers >/dev/null \
             && install -m 0440 -o root -g wheel /tmp/winios.sudoers /etc/sudoers.d/winios; rm -f /tmp/winios.sudoers'"
        ));
    }
    Some(s)
}

/// Turns off password and keyboard-interactive SSH login on macOS (run with the
/// password on stdin for `sudo -S`). The file sorts before macOS's own
/// `100-macos.conf`, and sshd keeps the first value it reads. Each new connection
/// starts a fresh sshd, so no restart is needed.
pub const DISABLE_PASSWORD_LOGIN_SCRIPT: &str = "sudo -S -p '' /bin/sh -c '\
printf \"%s\\n\" \"# Added by WinIOS Studio: key-only login for a Mac reachable from the internet\" \
\"PasswordAuthentication no\" \"KbdInteractiveAuthentication no\" > /tmp/winios-sshd.conf \
&& install -m 0644 -o root -g wheel /tmp/winios-sshd.conf /etc/ssh/sshd_config.d/000-winios.conf \
&& rm -f /tmp/winios-sshd.conf && /usr/sbin/sshd -t'";

/// One-off password-authenticated `ssh` (keys disabled). The password reaches
/// `ssh` via `SSH_ASKPASS` and the remote `sudo -S` via stdin.
pub fn password_ssh_spec(
    config: &VmConfig,
    askpass: &Path,
    password: &str,
    remote_command: &str,
) -> CommandSpec {
    CommandSpec::new("ssh")
        .args([
            "-p".to_string(),
            config.ssh_port.to_string(),
            "-o".into(),
            "StrictHostKeyChecking=accept-new".into(),
            "-o".into(),
            "PubkeyAuthentication=no".into(),
            "-o".into(),
            "PreferredAuthentications=password,keyboard-interactive".into(),
            "-o".into(),
            "NumberOfPasswordPrompts=1".into(),
            "-o".into(),
            "ConnectTimeout=15".into(),
        ])
        .args(config.ssh_transport_options())
        .args([
            format!("{}@{}", config.ssh_user, config.ssh_host),
            "--".into(),
            remote_command.to_string(),
        ])
        .env("SSH_ASKPASS", askpass.to_string_lossy().into_owned())
        .env("SSH_ASKPASS_REQUIRE", "force")
        .env("DISPLAY", "winios:0")
        .env(PASSWORD_ENV, password)
        .stdin(format!("{password}\n"))
        .timeout(std::time::Duration::from_secs(60))
}

/// Shell prelude for provisioning steps: Homebrew and Flutter on `PATH`
/// (matches the build pipeline's remote `PATH`).
pub const STEP_PRELUDE: &str = "export PATH=\"$HOME/development/flutter/bin:/usr/local/bin:/opt/homebrew/bin:$PATH\"; \
     export HOMEBREW_NO_ANALYTICS=1 HOMEBREW_NO_ENV_HINTS=1 NONINTERACTIVE=1 CI=1 LANG=en_US.UTF-8; ";

/// How a step is completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepAction {
    /// Run this script (prefixed with [`STEP_PRELUDE`]).
    Install(&'static str),
    /// Cannot be automated; tell the user this.
    Manual(&'static str),
}

/// One provisioning step inside macOS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuestStep {
    /// Stable id (`InstallProgress.component` is `guest-<id>`).
    pub id: &'static str,
    /// Human title.
    pub title: &'static str,
    /// Exits 0 when the step is already done.
    pub check: &'static str,
    /// What to do otherwise.
    pub action: StepAction,
    /// Skip unless this step id is done (e.g. Xcode configuration needs Xcode).
    pub requires: Option<&'static str>,
}

/// Ordered provisioning steps.
pub const GUEST_STEPS: &[GuestStep] = &[
    GuestStep {
        id: "clt",
        title: "Xcode Command Line Tools",
        check: "xcode-select -p >/dev/null 2>&1 && /usr/bin/git --version >/dev/null 2>&1",
        action: StepAction::Install(
            "touch /tmp/.com.apple.dt.CommandLineTools.installondemand.in-progress; \
             PROD=$(softwareupdate -l 2>/dev/null | grep -E '\\* Label: Command Line Tools' | tail -n1 | sed 's/^.*Label: //'); \
             if [ -z \"$PROD\" ]; then echo 'Command Line Tools not offered by Software Update' >&2; exit 1; fi; \
             sudo -n softwareupdate -i \"$PROD\" --verbose; \
             rm -f /tmp/.com.apple.dt.CommandLineTools.installondemand.in-progress",
        ),
        requires: None,
    },
    GuestStep {
        id: "homebrew",
        title: "Homebrew",
        check: "command -v brew >/dev/null 2>&1",
        action: StepAction::Install(
            "/bin/bash -c \"$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)\"",
        ),
        requires: Some("clt"),
    },
    GuestStep {
        id: "cocoapods",
        title: "CocoaPods",
        check: "command -v pod >/dev/null 2>&1",
        action: StepAction::Install("brew install cocoapods"),
        requires: Some("homebrew"),
    },
    GuestStep {
        id: "flutter",
        title: "Flutter SDK (stable)",
        check: "test -x \"$HOME/development/flutter/bin/flutter\"",
        action: StepAction::Install(
            "mkdir -p \"$HOME/development\" && \
             git clone --depth 1 -b stable https://github.com/flutter/flutter.git \"$HOME/development/flutter\" && \
             (grep -q 'development/flutter/bin' \"$HOME/.zprofile\" 2>/dev/null || \
              echo 'export PATH=\"$HOME/development/flutter/bin:$PATH\"' >> \"$HOME/.zprofile\") && \
             flutter --disable-analytics >/dev/null 2>&1; flutter --version",
        ),
        requires: Some("clt"),
    },
    GuestStep {
        id: "xcode",
        title: "Xcode",
        check: "ls -d /Applications/Xcode*.app >/dev/null 2>&1",
        action: StepAction::Manual(
            "Open the App Store inside the VM (VNC console), sign in with your Apple ID and install Xcode, then run setup again.",
        ),
        requires: None,
    },
    GuestStep {
        id: "xcode-config",
        title: "Xcode license & first launch",
        check: "xcode-select -p 2>/dev/null | grep -q '/Applications/Xcode' && xcodebuild -checkFirstLaunchStatus >/dev/null 2>&1",
        action: StepAction::Install(
            "X=$(ls -d /Applications/Xcode*.app | head -n1); \
             sudo -n xcode-select -s \"$X/Contents/Developer\" && \
             sudo -n xcodebuild -license accept && \
             sudo -n xcodebuild -runFirstLaunch",
        ),
        requires: Some("xcode"),
    },
    GuestStep {
        id: "flutter-ios",
        title: "Flutter iOS artifacts",
        check: "test -d \"$HOME/development/flutter/bin/cache/artifacts/engine/ios\"",
        action: StepAction::Install("flutter precache --ios"),
        requires: Some("xcode-config"),
    },
];

/// Outcome of one provisioning step.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", tag = "state", content = "detail")]
pub enum StepOutcome {
    /// Was already in place.
    AlreadyDone,
    /// Installed now.
    Installed,
    /// Needs the user (message says what to do).
    NeedsUser(String),
    /// Skipped because a prerequisite is missing.
    Blocked(String),
    /// Failed (last output lines).
    Failed(String),
}

impl StepOutcome {
    /// Whether the step is satisfied.
    pub fn is_done(&self) -> bool {
        matches!(self, Self::AlreadyDone | Self::Installed)
    }
}

/// Result of [`crate::VmEngine::provision_guest`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvisionReport {
    /// `(step id, title, outcome)` in order.
    pub steps: Vec<ProvisionStepResult>,
}

/// One row of a [`ProvisionReport`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvisionStepResult {
    pub id: String,
    pub title: String,
    pub outcome: StepOutcome,
}

impl ProvisionReport {
    /// Whether every step is satisfied (the guest can build iOS apps).
    pub fn complete(&self) -> bool {
        self.steps.iter().all(|s| s.outcome.is_done())
    }
}

/// `"PortBindings"` JSON (`{{json .HostConfig.PortBindings}}`) publishes the
/// VNC console port.
pub fn console_port_published(port_bindings_json: &str, guest_port: u16) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(port_bindings_json.trim()) else {
        return false;
    };
    v.get(format!("{guest_port}/tcp"))
        .and_then(|b| b.as_array())
        .is_some_and(|a| !a.is_empty())
}

/// `docker inspect --format "{{json .HostConfig.PortBindings}}" <name>`.
pub fn port_bindings_args(container: &str) -> Vec<String> {
    [
        "inspect",
        "--type",
        "container",
        "--format",
        "{{json .HostConfig.PortBindings}}",
        container,
    ]
    .map(String::from)
    .to_vec()
}

/// Known install locations of a VNC viewer (TigerVNC, RealVNC, UltraVNC).
pub const VNC_VIEWERS: &[&str] = &[
    r"C:\Program Files\TigerVNC\vncviewer.exe",
    r"C:\Program Files (x86)\TigerVNC\vncviewer.exe",
    r"C:\Program Files\RealVNC\VNC Viewer\vncviewer.exe",
    r"C:\Program Files\uvnc bvba\UltraVNC\vncviewer.exe",
];

/// Arguments for launching `viewer` on the console.
///
/// TigerVNC connects exclusively by default, which makes QEMU drop every other
/// client (a second viewer, or WinIOS's own console checks), so it is started
/// with `-Shared=1`.
pub fn vnc_viewer_args(viewer: &str) -> Vec<String> {
    let mut args = Vec::new();
    if viewer.to_ascii_lowercase().contains("tigervnc") {
        args.push("-Shared=1".to_string());
    }
    args.push(crate::docker::vnc_address());
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn tigervnc_opens_shared() {
        assert_eq!(
            vnc_viewer_args(VNC_VIEWERS[0]),
            vec!["-Shared=1".to_string(), "localhost:5999".to_string()]
        );
        assert_eq!(
            vnc_viewer_args(r"C:\Program Files\RealVNC\VNC Viewer\vncviewer.exe"),
            vec!["localhost:5999".to_string()]
        );
    }

    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGq2y0d+X/abc= winios-studio";

    #[test]
    fn probe_classification() {
        assert_eq!(classify_probe(Some(0), ""), GuestSshStatus::Ready);
        assert_eq!(
            classify_probe(
                Some(255),
                "user@127.0.0.1: Permission denied (publickey,password,keyboard-interactive)."
            ),
            GuestSshStatus::NeedsKey
        );
        assert_eq!(
            classify_probe(Some(255), "Connection closed by 127.0.0.1 port 50922"),
            GuestSshStatus::Unreachable
        );
        assert_eq!(classify_probe(None, ""), GuestSshStatus::Unreachable);
    }

    #[test]
    fn key_and_user_validation() {
        assert!(is_valid_public_key(KEY));
        assert!(!is_valid_public_key("ssh-ed25519 AAA' ; rm -rf ~ '"));
        assert!(!is_valid_public_key("not a key"));
        assert!(!is_valid_public_key("ssh-ed25519 AAAA$(id)"));
        assert!(is_valid_user("user"));
        assert!(!is_valid_user("us er"));
        assert!(!is_valid_user("a;b"));
    }

    #[test]
    fn authorize_script_shapes() {
        let s = authorize_script(KEY, "user", false).unwrap();
        assert!(s.contains("grep -qxF 'ssh-ed25519"));
        assert!(!s.contains("sudo"));
        let s = authorize_script(KEY, "user", true).unwrap();
        assert!(s.contains("sudo -S -p ''"));
        assert!(s.contains("user ALL=(ALL) NOPASSWD: ALL"));
        assert!(s.contains("visudo -cf"));
        assert!(authorize_script("bad", "user", true).is_none());
        assert!(authorize_script(KEY, "x y", true).is_none());
    }

    #[test]
    fn password_spec_keeps_secret_out_of_args() {
        let spec = password_ssh_spec(
            &VmConfig::default(),
            &PathBuf::from(r"C:\x\askpass.cmd"),
            "hunter2",
            "true",
        );
        assert!(spec.args.iter().all(|a| !a.contains("hunter2")));
        assert!(spec.args.contains(&"PubkeyAuthentication=no".to_string()));
        assert!(spec
            .env
            .iter()
            .any(|(k, v)| k == PASSWORD_ENV && v == "hunter2"));
        assert!(spec
            .env
            .iter()
            .any(|(k, v)| k == "SSH_ASKPASS_REQUIRE" && v == "force"));
        assert_eq!(spec.stdin.as_deref(), Some("hunter2\n"));
        assert!(!spec.display().contains("hunter2"));
    }

    #[test]
    fn keygen_has_empty_passphrase() {
        let spec = keygen_spec(Path::new(r"C:\k\winios_ed25519"));
        assert_eq!(spec.program, "ssh-keygen");
        let i = spec.args.iter().position(|a| a == "-N").unwrap();
        assert_eq!(spec.args[i + 1], "");
        assert_eq!(spec.args.last().unwrap(), r"C:\k\winios_ed25519");
    }

    #[test]
    fn steps_are_ordered_and_prereqs_exist() {
        for (i, step) in GUEST_STEPS.iter().enumerate() {
            if let Some(req) = step.requires {
                let j = GUEST_STEPS.iter().position(|s| s.id == req).unwrap();
                assert!(j < i, "{} requires later step {req}", step.id);
            }
        }
        assert!(GUEST_STEPS
            .iter()
            .any(|s| s.id == "xcode" && matches!(s.action, StepAction::Manual(_))));
    }

    #[test]
    fn console_port_detection() {
        let with = r#"{"10022/tcp":[{"HostIp":"","HostPort":"50922"}],"5999/tcp":[{"HostIp":"127.0.0.1","HostPort":"5999"}]}"#;
        let without = r#"{"10022/tcp":[{"HostIp":"","HostPort":"50922"}]}"#;
        assert!(console_port_published(with, 5999));
        assert!(!console_port_published(without, 5999));
        assert!(!console_port_published("null", 5999));
    }

    #[test]
    fn report_completion() {
        let r = ProvisionReport {
            steps: vec![
                ProvisionStepResult {
                    id: "a".into(),
                    title: "A".into(),
                    outcome: StepOutcome::AlreadyDone,
                },
                ProvisionStepResult {
                    id: "b".into(),
                    title: "B".into(),
                    outcome: StepOutcome::NeedsUser("x".into()),
                },
            ],
        };
        assert!(!r.complete());
    }
}
