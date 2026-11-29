//! Apple Developer certificate + profile injection into the macOS build host.
//!
//! Everything runs over `ssh` (configured by [`VmConfig`]). Secrets (the `.p12`
//! password, the keychain password and the certificate itself) travel **only on
//! stdin**; the remote scripts passed as command-line arguments contain no
//! secrets and are safe to log.

use std::time::Duration;

use winios_core::{CommandSpec, VmConfig};

use crate::{Result, SignError};

/// File name of the dedicated keychain in `~/Library/Keychains`.
pub const KEYCHAIN_NAME: &str = "winios.keychain-db";

/// Keychain auto-lock timeout in seconds (6 h).
pub const KEYCHAIN_LOCK_TIMEOUT_SECS: u32 = 21_600;

/// Marker printed by the keychain script on success.
pub const KEYCHAIN_READY_MARKER: &str = "WINIOS_KEYCHAIN_READY";

/// Marker printed by the profile script on success.
pub const PROFILE_READY_MARKER: &str = "WINIOS_PROFILE_INSTALLED";

/// Timeout for each ssh call.
pub const SSH_TIMEOUT: Duration = Duration::from_secs(120);

fn null_device() -> &'static str {
    if cfg!(windows) {
        "NUL"
    } else {
        "/dev/null"
    }
}

/// POSIX single-quote `s` for a remote shell.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r#"'"'"'"#))
}

/// `ssh … user@host <remote_command>` for the build VM.
///
/// For the local VM, host keys are not persisted (Docker-OSX regenerates them on
/// every container re-creation). A remote Mac is reached over a network WinIOS
/// does not control, so its host key is checked against `known_hosts` (recorded
/// on first connect, like the rest of WinIOS). `BatchMode` prevents interactive
/// password prompts.
pub fn ssh_spec(vm: &VmConfig, remote_command: &str) -> CommandSpec {
    let mut spec = CommandSpec::new("ssh")
        .arg("-p")
        .arg(vm.ssh_port.to_string())
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "LogLevel=ERROR",
            "-o",
            "ConnectTimeout=15",
        ]);
    spec = if vm.is_remote() {
        spec.args(["-o", "StrictHostKeyChecking=accept-new"])
    } else {
        spec.args(["-o", "StrictHostKeyChecking=no"])
            .arg("-o")
            .arg(format!("UserKnownHostsFile={}", null_device()))
    };
    spec = spec.args(vm.ssh_transport_options());
    if let Some(key) = &vm.ssh_key_path {
        spec = spec
            .arg("-i")
            .arg(key.to_string_lossy().into_owned())
            .args(["-o", "IdentitiesOnly=yes"]);
    }
    spec.arg(format!("{}@{}", vm.ssh_user, vm.ssh_host))
        .arg(remote_command)
        .timeout(SSH_TIMEOUT)
}

/// Wrap a bash script as a remote command: `/bin/bash -c '<script>'`.
pub fn bash_command(script: &str) -> String {
    format!("/bin/bash -c {}", sh_quote(script))
}

/// Whether `uuid` is safe to use as a file name (hex digits and dashes only).
pub fn is_safe_uuid(uuid: &str) -> bool {
    !uuid.is_empty() && uuid.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// Script that reads one base64 line from stdin and installs it as
/// `~/Library/MobileDevice/Provisioning Profiles/<UUID>.mobileprovision`.
pub fn install_profile_script(uuid: &str) -> Result<String> {
    if !is_safe_uuid(uuid) {
        return Err(SignError::InvalidProfile(format!(
            "profile UUID `{uuid}` contains unexpected characters"
        )));
    }
    Ok(format!(
        r#"set -euo pipefail
IFS= read -r PROFILE_B64
DIR="$HOME/Library/MobileDevice/Provisioning Profiles"
mkdir -p "$DIR"
printf '%s' "$PROFILE_B64" | /usr/bin/base64 -D > "$DIR/{uuid}.mobileprovision"
echo {PROFILE_READY_MARKER}
"#
    ))
}

/// Stdin payload for [`install_profile_script`].
pub fn install_profile_stdin(profile_bytes: &[u8]) -> String {
    use base64::Engine as _;
    format!(
        "{}\n",
        base64::engine::general_purpose::STANDARD.encode(profile_bytes)
    )
}

/// Script that creates / unlocks the dedicated keychain and imports a `.p12`.
///
/// Reads three lines from stdin: p12 password, keychain password, base64 `.p12`.
/// The `.p12` is written to a private temp dir that is removed on exit.
pub fn keychain_import_script() -> String {
    format!(
        r#"set -euo pipefail
IFS= read -r P12_PASS
IFS= read -r KC_PASS
IFS= read -r P12_B64
KC="$HOME/Library/Keychains/{KEYCHAIN_NAME}"
umask 077
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
printf '%s' "$P12_B64" | /usr/bin/base64 -D > "$TMP/cert.p12"
if [ -f "$KC" ] && /usr/bin/security unlock-keychain -p "$KC_PASS" "$KC" >/dev/null 2>&1; then
  :
else
  /usr/bin/security delete-keychain "$KC" >/dev/null 2>&1 || true
  /usr/bin/security create-keychain -p "$KC_PASS" "$KC"
fi
/usr/bin/security set-keychain-settings -lut {KEYCHAIN_LOCK_TIMEOUT_SECS} "$KC"
/usr/bin/security unlock-keychain -p "$KC_PASS" "$KC"
if ! OUT="$(/usr/bin/security import "$TMP/cert.p12" -k "$KC" -P "$P12_PASS" -T /usr/bin/codesign -T /usr/bin/security 2>&1)"; then
  case "$OUT" in
    *"already exists"*) ;;
    *) echo "security import failed: $OUT" >&2; exit 1 ;;
  esac
fi
/usr/bin/security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$KC_PASS" "$KC" >/dev/null
KCS=("$KC")
while IFS= read -r line; do
  line="${{line#"${{line%%[![:space:]]*}}"}}"
  line="${{line#\"}}"
  line="${{line%\"}}"
  [ -n "$line" ] || continue
  [ "$line" = "$KC" ] && continue
  KCS+=("$line")
done < <(/usr/bin/security list-keychains -d user)
/usr/bin/security list-keychains -d user -s "${{KCS[@]}}"
echo {KEYCHAIN_READY_MARKER}
"#
    )
}

/// Stdin payload for [`keychain_import_script`].
pub fn keychain_import_stdin(
    p12_password: &str,
    keychain_password: &str,
    p12: &[u8],
) -> Result<String> {
    use base64::Engine as _;
    if p12_password.contains(['\n', '\r']) || keychain_password.contains(['\n', '\r']) {
        return Err(SignError::NotConfigured(
            "passwords must not contain line breaks".into(),
        ));
    }
    Ok(format!(
        "{p12_password}\n{keychain_password}\n{}\n",
        base64::engine::general_purpose::STANDARD.encode(p12)
    ))
}

/// Remote command listing code signing identities.
pub fn find_identity_command() -> String {
    "/usr/bin/security find-identity -v -p codesigning".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(sh_quote("a b"), "'a b'");
        assert_eq!(sh_quote("it's"), r#"'it'"'"'s'"#);
    }

    #[test]
    fn ssh_spec_shape() {
        let vm = VmConfig {
            ssh_key_path: Some("C:/keys/id_ed25519".into()),
            ..VmConfig::default()
        };
        let spec = ssh_spec(&vm, "true");
        assert_eq!(spec.program, "ssh");
        assert!(spec.args.windows(2).any(|w| w == ["-p", "50922"]));
        assert!(spec.args.iter().any(|a| a == "-i"));
        assert_eq!(spec.args[spec.args.len() - 2], "user@127.0.0.1");
        assert_eq!(spec.args.last().map(String::as_str), Some("true"));
    }

    #[test]
    fn remote_mac_checks_host_keys_and_uses_the_tunnel() {
        let local = VmConfig {
            mode: Some(winios_core::VmMode::Local),
            ..VmConfig::default()
        };
        let spec = ssh_spec(&local, "true");
        assert!(spec.args.iter().any(|a| a == "StrictHostKeyChecking=no"));

        let remote = VmConfig {
            mode: Some(winios_core::VmMode::Remote),
            ssh_host: "mac-ssh.example.com".into(),
            ssh_transport: winios_core::SshTransport::CloudflareTunnel,
            ..VmConfig::default()
        };
        let spec = ssh_spec(&remote, "true");
        assert!(spec
            .args
            .iter()
            .any(|a| a == "StrictHostKeyChecking=accept-new"));
        assert!(!spec
            .args
            .iter()
            .any(|a| a.starts_with("UserKnownHostsFile=")));
        assert!(spec
            .args
            .iter()
            .any(|a| a == "ProxyCommand=cloudflared access ssh --hostname %h"));
    }

    #[test]
    fn scripts_have_no_secret_placeholders_filled() {
        let s = keychain_import_script();
        assert!(s.contains("set-keychain-settings -lut 21600"));
        assert!(s.contains("set-key-partition-list -S apple-tool:,apple:,codesign:"));
        assert!(s.contains("-T /usr/bin/codesign"));
        assert!(s.contains(KEYCHAIN_NAME));
        assert!(install_profile_script("ABC-123").is_ok());
        assert!(install_profile_script("../etc").is_err());
        assert!(keychain_import_stdin("a\nb", "k", b"x").is_err());
    }
}
