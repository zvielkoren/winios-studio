//! Where libimobiledevice runs (natively on Windows or inside a WSL2 distro) and
//! the pure helpers that build commands / paths for that location.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use winios_core::CommandSpec;

/// The WSL launcher executable.
pub const WSL: &str = "wsl";

/// Where the libimobiledevice tools (`idevice_id`, `ideviceinfo`, `ideviceinstaller`,
/// `idevicepair`, `idevicedebug`) are executed.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ToolLocation {
    /// Win32 builds run directly on Windows (from `general.bin_dir` or `PATH`).
    /// They talk to Apple's usbmuxd (Apple Mobile Device Service), so the iPhone must
    /// **not** be attached to WSL in this mode.
    Native,
    /// Linux builds inside a WSL2 distro: `wsl -d <distro> --exec <tool> ...`. The
    /// iPhone must be attached with usbipd and `usbmuxd` must run in the distro.
    Wsl {
        /// WSL distribution name, e.g. `Ubuntu`.
        distro: String,
    },
}

impl ToolLocation {
    /// WSL location for `distro`.
    pub fn wsl(distro: impl Into<String>) -> Self {
        Self::Wsl {
            distro: distro.into(),
        }
    }

    /// Whether tools run inside WSL.
    pub fn is_wsl(&self) -> bool {
        matches!(self, Self::Wsl { .. })
    }
}

impl std::fmt::Display for ToolLocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Native => f.write_str("native Windows"),
            Self::Wsl { distro } => write!(f, "WSL distro `{distro}`"),
        }
    }
}

/// Program path for a native tool: `<dir>\<tool>.exe` when a directory is given,
/// otherwise the bare tool name (resolved via the runner's search path / `PATH`).
pub fn native_program(dir: Option<&Path>, tool: &str) -> String {
    match dir {
        Some(dir) => dir
            .join(format!("{tool}{}", std::env::consts::EXE_SUFFIX))
            .to_string_lossy()
            .into_owned(),
        None => tool.to_string(),
    }
}

/// Build the [`CommandSpec`] that runs `tool args...` at `location`.
///
/// WSL commands use `wsl -d <distro> --exec <tool> <args>`: `--exec` bypasses the
/// Linux shell so arguments (e.g. paths with spaces) are passed verbatim.
pub fn tool_spec<I, S>(
    location: &ToolLocation,
    native_dir: Option<&Path>,
    tool: &str,
    args: I,
) -> CommandSpec
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    match location {
        ToolLocation::Native => CommandSpec::new(native_program(native_dir, tool)).args(args),
        ToolLocation::Wsl { distro } => CommandSpec::new(WSL)
            .args(["-d", distro.as_str(), "--exec", tool])
            .args(args),
    }
}

/// Probe spec that checks whether `tool` exists in a WSL distro.
pub fn wsl_probe_spec(distro: &str, tool: &str, timeout: Duration) -> CommandSpec {
    CommandSpec::new(WSL)
        .args(["-d", distro, "--exec", "sh", "-c"])
        .arg(format!("command -v {tool}"))
        .timeout(timeout)
}

/// Convert a Windows path to its WSL equivalent.
///
/// * `C:\Users\dev\app.ipa` / `C:/Users/dev/app.ipa` → `/mnt/c/Users/dev/app.ipa`
/// * `\\?\C:\x` (verbatim) → `/mnt/c/x`
/// * `\\wsl$\Ubuntu\home\u\x` / `\\wsl.localhost\Ubuntu\home\u\x` → `/home/u/x`
/// * an already-POSIX absolute path (`/home/u/x`) is returned unchanged
///
/// Returns `None` for relative paths and non-WSL UNC shares, which have no
/// stable mount inside WSL.
pub fn windows_to_wsl_path(path: &Path) -> Option<String> {
    let raw = path.to_string_lossy();
    if raw.starts_with('/') && !raw.starts_with("//") {
        return Some(raw.into_owned());
    }
    let mut s = raw.replace('/', "\\");
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        s = format!(r"\\{rest}");
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        s = rest.to_string();
    }

    let join = |parts: &mut dyn Iterator<Item = &str>| -> String {
        parts
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("/")
    };

    if let Some(unc) = s.strip_prefix(r"\\") {
        let mut parts = unc.split('\\');
        let host = parts.next()?;
        let _distro = parts.next()?;
        if host.eq_ignore_ascii_case("wsl$") || host.eq_ignore_ascii_case("wsl.localhost") {
            return Some(format!("/{}", join(&mut parts)));
        }
        return None;
    }

    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let rest = join(&mut s[2..].split('\\'));
        return Some(if rest.is_empty() {
            format!("/mnt/{drive}")
        } else {
            format!("/mnt/{drive}/{rest}")
        });
    }
    None
}

/// The path argument to hand to a tool at `location`: unchanged for native tools,
/// converted with [`windows_to_wsl_path`] for WSL.
pub fn device_path_arg(location: &ToolLocation, path: &Path) -> Option<String> {
    match location {
        ToolLocation::Native => Some(path.to_string_lossy().into_owned()),
        ToolLocation::Wsl { .. } => windows_to_wsl_path(path),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn wsl_paths() {
        let cases = [
            (r"C:\Users\dev\app.ipa", Some("/mnt/c/Users/dev/app.ipa")),
            (
                "D:/build/out/Runner.ipa",
                Some("/mnt/d/build/out/Runner.ipa"),
            ),
            (
                r"C:\Users\John Doe\My App.ipa",
                Some("/mnt/c/Users/John Doe/My App.ipa"),
            ),
            (r"C:\", Some("/mnt/c")),
            ("C:", Some("/mnt/c")),
            (r"\\?\E:\x\\y", Some("/mnt/e/x/y")),
            (r"\\wsl$\Ubuntu\home\u\a.ipa", Some("/home/u/a.ipa")),
            (
                r"\\wsl.localhost\Ubuntu\home\u\a.ipa",
                Some("/home/u/a.ipa"),
            ),
            (r"\\?\UNC\wsl.localhost\Ubuntu\tmp", Some("/tmp")),
            ("/home/u/a.ipa", Some("/home/u/a.ipa")),
            (r"\\server\share\a.ipa", None),
            (r"relative\a.ipa", None),
        ];
        for (input, expected) in cases {
            assert_eq!(
                windows_to_wsl_path(&PathBuf::from(input)).as_deref(),
                expected,
                "{input}"
            );
        }
    }

    #[test]
    fn specs_per_location() {
        let wsl = ToolLocation::wsl("Ubuntu");
        let spec = tool_spec(&wsl, None, "idevice_id", ["-l"]);
        assert_eq!(spec.display(), "wsl -d Ubuntu --exec idevice_id -l");

        let spec = tool_spec(&ToolLocation::Native, None, "ideviceinfo", ["-u", "abc"]);
        assert_eq!(spec.display(), "ideviceinfo -u abc");

        let dir = PathBuf::from(r"C:\tools\imd");
        let spec = tool_spec(&ToolLocation::Native, Some(&dir), "idevice_id", ["-l"]);
        assert!(spec.program.starts_with(r"C:\tools\imd"));
        assert!(spec.program.contains("idevice_id"));

        let probe = wsl_probe_spec("Debian", "idevice_id", Duration::from_secs(5));
        assert_eq!(
            probe.args,
            [
                "-d",
                "Debian",
                "--exec",
                "sh",
                "-c",
                "command -v idevice_id"
            ]
        );
    }

    #[test]
    fn device_paths() {
        let p = PathBuf::from(r"C:\a\b.ipa");
        assert_eq!(
            device_path_arg(&ToolLocation::Native, &p).as_deref(),
            Some(r"C:\a\b.ipa")
        );
        assert_eq!(
            device_path_arg(&ToolLocation::wsl("U"), &p).as_deref(),
            Some("/mnt/c/a/b.ipa")
        );
    }

    #[test]
    fn location_serde_and_display() {
        let json = serde_json::to_string(&ToolLocation::wsl("Ubuntu")).unwrap();
        assert_eq!(json, r#"{"kind":"wsl","distro":"Ubuntu"}"#);
        assert_eq!(
            serde_json::to_string(&ToolLocation::Native).unwrap(),
            r#"{"kind":"native"}"#
        );
        assert_eq!(ToolLocation::wsl("U").to_string(), "WSL distro `U`");
        assert!(ToolLocation::wsl("U").is_wsl());
        assert!(!ToolLocation::Native.is_wsl());
    }
}
