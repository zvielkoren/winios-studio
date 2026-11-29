//! AltServer / Sideloadly detection and hand-off.
//!
//! **Limitations** (inherent to free Apple IDs, not to WinIOS Studio):
//! * certificates issued to a free Apple ID expire after **7 days** — the app must be
//!   re-sideloaded (AltServer can auto-refresh while running on the same network);
//! * at most **3 sideloaded apps** may be active per device, and 10 App IDs per week;
//! * many entitlements (push notifications, iCloud, app groups beyond the basics…)
//!   are unavailable;
//! * the actual signing and install happen inside the third-party GUI: WinIOS Studio
//!   only launches it and cannot observe the result, so the returned artifact is the
//!   *unsigned input* `.ipa`.

use std::path::{Path, PathBuf};

use winios_core::CommandSpec;

use crate::{Result, SignError};

/// A supported third-party sideloading tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SideloaderKind {
    /// Sideloadly — accepts the `.ipa` as a command-line argument.
    Sideloadly,
    /// AltServer — a tray app; the user picks "Sideload .ipa…" from its menu.
    AltServer,
}

impl SideloaderKind {
    /// Human-readable name.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Sideloadly => "Sideloadly",
            Self::AltServer => "AltServer",
        }
    }

    /// Whether the tool accepts the ipa path on its command line.
    pub fn accepts_ipa_argument(self) -> bool {
        matches!(self, Self::Sideloadly)
    }
}

/// A detected sideloader installation.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sideloader {
    pub kind: SideloaderKind,
    pub executable: PathBuf,
}

/// Candidate install locations in preference order (Sideloadly first, since it can
/// be handed the ipa directly). `env` resolves environment variables.
pub fn sideloader_candidates<F>(env: F) -> Vec<Sideloader>
where
    F: Fn(&str) -> Option<String>,
{
    let mut out = Vec::new();
    if let Some(pf) = env("ProgramFiles").filter(|s| !s.is_empty()) {
        out.push(Sideloader {
            kind: SideloaderKind::Sideloadly,
            executable: PathBuf::from(&pf).join("Sideloadly").join("sideloadly.exe"),
        });
    }
    if let Some(pf86) = env("ProgramFiles(x86)").filter(|s| !s.is_empty()) {
        out.push(Sideloader {
            kind: SideloaderKind::Sideloadly,
            executable: PathBuf::from(&pf86)
                .join("Sideloadly")
                .join("sideloadly.exe"),
        });
        out.push(Sideloader {
            kind: SideloaderKind::AltServer,
            executable: PathBuf::from(&pf86).join("AltServer").join("AltServer.exe"),
        });
    }
    if let Some(pf) = env("ProgramFiles").filter(|s| !s.is_empty()) {
        out.push(Sideloader {
            kind: SideloaderKind::AltServer,
            executable: PathBuf::from(&pf).join("AltServer").join("AltServer.exe"),
        });
    }
    out
}

/// First candidate whose executable exists.
pub async fn detect_sideloader<F>(env: F) -> Option<Sideloader>
where
    F: Fn(&str) -> Option<String>,
{
    for candidate in sideloader_candidates(env) {
        if tokio::fs::metadata(&candidate.executable)
            .await
            .map(|m| m.is_file())
            .unwrap_or(false)
        {
            return Some(candidate);
        }
    }
    None
}

/// Characters `cmd.exe` would interpret inside the `start` command line.
const CMD_METACHARACTERS: &[char] = &['&', '|', '<', '>', '^', '%', '"', '\n', '\r'];

fn check_cmd_safe(p: &Path) -> Result<String> {
    let s = p.to_string_lossy().into_owned();
    if s.contains(CMD_METACHARACTERS) {
        return Err(SignError::InvalidIpa(format!(
            "path contains characters that cannot be passed to the sideloader safely: {s}"
        )));
    }
    Ok(s)
}

/// Build a detached launch: `cmd /C start "" <exe> [<ipa>]`.
///
/// `start` returns immediately, so the GUI keeps running after the runner call
/// completes (a direct spawn would be killed when its handle is dropped).
pub fn launch_spec(sideloader: &Sideloader, ipa: &Path) -> Result<CommandSpec> {
    let exe = check_cmd_safe(&sideloader.executable)?;
    let mut spec = CommandSpec::new("cmd").args(["/C", "start", ""]).arg(exe);
    if sideloader.kind.accepts_ipa_argument() {
        spec = spec.arg(check_cmd_safe(ipa)?);
    }
    Ok(spec.timeout(std::time::Duration::from_secs(30)))
}

/// User-facing hand-off instructions.
pub fn handoff_message(sideloader: &Sideloader, ipa: &Path) -> String {
    let limits = "Free Apple ID limits: certificates expire after 7 days and at most 3 sideloaded apps can be active per device.";
    match sideloader.kind {
        SideloaderKind::Sideloadly => format!(
            "Sideloadly was opened with {}. Sign in with your Apple ID and press Start to sign and install. {limits}",
            ipa.display()
        ),
        SideloaderKind::AltServer => format!(
            "AltServer was started. Use its tray icon → \"Sideload .ipa…\" and choose {} to sign and install. {limits}",
            ipa.display()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_from_env() {
        let env = |k: &str| match k {
            "ProgramFiles" => Some(r"C:\Program Files".to_string()),
            "ProgramFiles(x86)" => Some(r"C:\Program Files (x86)".to_string()),
            _ => None,
        };
        let c = sideloader_candidates(env);
        assert_eq!(c[0].kind, SideloaderKind::Sideloadly);
        assert!(c[0].executable.ends_with("sideloadly.exe"));
        assert!(c.iter().any(|s| s.kind == SideloaderKind::AltServer
            && s.executable
                == PathBuf::from(r"C:\Program Files (x86)")
                    .join("AltServer")
                    .join("AltServer.exe")));
        assert!(sideloader_candidates(|_| None).is_empty());
    }

    #[test]
    fn launch_spec_shapes() {
        let s = Sideloader {
            kind: SideloaderKind::Sideloadly,
            executable: PathBuf::from("C:/SL/sideloadly.exe"),
        };
        let spec = launch_spec(&s, Path::new("C:/out/app.ipa")).unwrap();
        assert_eq!(spec.program, "cmd");
        assert_eq!(&spec.args[..3], &["/C", "start", ""]);
        assert_eq!(spec.args.len(), 5);

        let a = Sideloader {
            kind: SideloaderKind::AltServer,
            executable: PathBuf::from("C:/AS/AltServer.exe"),
        };
        assert_eq!(launch_spec(&a, Path::new("x.ipa")).unwrap().args.len(), 4);
        assert!(launch_spec(&s, Path::new("C:/a&b/app.ipa")).is_err());
    }
}
