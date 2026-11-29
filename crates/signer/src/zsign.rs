//! Local re-signing with [`zsign`](https://github.com/zhlynn/zsign) and secret
//! redaction helpers.
//!
//! The certificate password has to be passed to `zsign` on its command line
//! (`-p`). The spec is therefore built by a pure function and only ever logged
//! through [`redacted_display`].

use std::path::{Path, PathBuf};
use std::time::Duration;

use winios_core::CommandSpec;

/// Replacement text for redacted secrets.
pub const REDACTED: &str = winios_core::process::REDACTED;

/// Default timeout for a `zsign` run.
pub const ZSIGN_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Flags whose following argument is a secret.
const SECRET_FLAGS: &[&str] = &["-p", "-P", "--password", "--pkey_password", "-pw"];
/// `--flag=value` forms whose value is a secret.
const SECRET_PREFIXES: &[&str] = &["--password=", "--pkey_password="];

/// Inputs for a `zsign` invocation.
#[derive(Clone, PartialEq, Eq)]
pub struct ZsignArgs<'a> {
    /// `.p12` certificate (private key + certificate).
    pub certificate: &'a Path,
    /// Certificate password (secret — never log).
    pub password: &'a str,
    /// `.mobileprovision` to embed.
    pub profile: &'a Path,
    /// Optional `CFBundleIdentifier` override.
    pub bundle_id: Option<&'a str>,
    /// Output `.ipa`.
    pub output: &'a Path,
    /// Input `.ipa`.
    pub input: &'a Path,
}

impl std::fmt::Debug for ZsignArgs<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZsignArgs")
            .field("certificate", &self.certificate)
            .field("password", &REDACTED)
            .field("profile", &self.profile)
            .field("bundle_id", &self.bundle_id)
            .field("output", &self.output)
            .field("input", &self.input)
            .finish()
    }
}

/// Build `zsign -k <p12> -p <password> -m <profile> [-b <bundle>] -o <out> <in>`.
pub fn build_zsign_spec(args: &ZsignArgs<'_>) -> CommandSpec {
    let mut spec = CommandSpec::new("zsign")
        .arg("-k")
        .arg(path_arg(args.certificate))
        .arg("-p")
        .arg(args.password)
        .arg("-m")
        .arg(path_arg(args.profile));
    if let Some(bundle) = args.bundle_id {
        spec = spec.arg("-b").arg(bundle);
    }
    spec.arg("-o")
        .arg(path_arg(args.output))
        .arg(path_arg(args.input))
        .timeout(ZSIGN_TIMEOUT)
}

fn path_arg(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Default output path for a signed copy: `<dir>/<stem>-signed.ipa`.
pub fn signed_output_path(input: &Path) -> PathBuf {
    let stem = input
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "app".to_string());
    let name = format!("{stem}-signed.ipa");
    match input.parent() {
        Some(parent) => parent.join(name),
        None => PathBuf::from(name),
    }
}

/// Copy of `spec` with secret arguments, env values and stdin redacted.
pub fn redact_spec(spec: &CommandSpec) -> CommandSpec {
    let mut out = spec.clone();
    let mut redact_next = false;
    for arg in &mut out.args {
        if redact_next {
            *arg = REDACTED.to_string();
            redact_next = false;
            continue;
        }
        if SECRET_FLAGS.contains(&arg.as_str()) {
            redact_next = true;
            continue;
        }
        if let Some(prefix) = SECRET_PREFIXES.iter().find(|p| arg.starts_with(*p)) {
            *arg = format!("{prefix}{REDACTED}");
        }
    }
    for (_, value) in &mut out.env {
        *value = REDACTED.to_string();
    }
    if out.stdin.is_some() {
        out.stdin = Some(REDACTED.to_string());
    }
    out
}

/// Shell-like display string of `spec` with secrets replaced by `********`.
///
/// Safe to log and to embed in error messages.
pub fn redacted_display(spec: &CommandSpec) -> String {
    redact_spec(spec).display()
}

/// Replace every occurrence of each non-empty secret in `text`.
pub fn scrub(text: &str, secrets: &[&str]) -> String {
    let mut out = text.to_string();
    for secret in secrets.iter().filter(|s| !s.is_empty()) {
        out = out.replace(secret, REDACTED);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_path_is_sibling() {
        let p = signed_output_path(Path::new("dir/Runner.ipa"));
        assert_eq!(p, Path::new("dir").join("Runner-signed.ipa"));
    }

    #[test]
    fn redacts_flag_value_and_equals_form() {
        let spec = CommandSpec::new("tool")
            .args(["-p", "s3cret", "--password=s3cret", "-x", "keep"])
            .env("PW", "s3cret")
            .stdin("s3cret");
        let shown = redacted_display(&spec);
        assert!(!shown.contains("s3cret"));
        assert!(shown.contains("keep"));
        let r = redact_spec(&spec);
        assert!(r.env.iter().all(|(_, v)| v == REDACTED));
        assert_eq!(r.stdin.as_deref(), Some(REDACTED));
    }

    #[test]
    fn scrub_ignores_empty_secret() {
        assert_eq!(scrub("abc", &[""]), "abc");
        assert_eq!(scrub("pw=abc", &["abc"]), format!("pw={REDACTED}"));
    }
}
