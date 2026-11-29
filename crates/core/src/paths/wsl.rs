//! Pure, platform-independent conversions between Windows paths and the paths
//! seen from inside WSL2 / Docker Desktop.
//!
//! These functions work on the *textual* form of the path so they behave the
//! same on Windows and on Linux CI (where `std::path` would not understand
//! `C:\`). Both `\` and `/` are accepted as separators on the Windows side.
//!
//! | Windows | WSL (`to_wsl_path`) | Docker Desktop (`to_docker_desktop_path`) |
//! |---|---|---|
//! | `C:\Users\x` | `/mnt/c/Users/x` | `/run/desktop/mnt/host/c/Users/x` |
//! | `\\?\C:\Users\x` | `/mnt/c/Users/x` | `/run/desktop/mnt/host/c/Users/x` |
//! | `\\wsl$\Ubuntu\home\u` | `/home/u` | — |
//! | `\\wsl.localhost\Ubuntu\home\u` | `/home/u` | — |
//! | `\\server\share\x` | — | — |
//! | `relative\x` | — | — |

use std::path::{Path, PathBuf};

/// Default WSL automount root (`[automount] root` in `/etc/wsl.conf`).
pub const DEFAULT_WSL_MOUNT_ROOT: &str = "/mnt/";

/// Mount root under which Docker Desktop exposes Windows drives to containers.
pub const DOCKER_DESKTOP_MOUNT_ROOT: &str = "/run/desktop/mnt/host/";

/// A parsed absolute Windows path.
#[derive(Debug, Clone, PartialEq, Eq)]
enum WinPath {
    /// `C:\a\b` → drive `c`, components `[a, b]`.
    Drive { letter: char, parts: Vec<String> },
    /// `\\wsl$\Distro\a\b` / `\\wsl.localhost\Distro\a\b`.
    WslUnc { distro: String, parts: Vec<String> },
    /// Any other UNC share.
    OtherUnc,
}

/// Split on both separators, dropping empty and `.` components and resolving
/// `..` lexically (never above the root).
fn normalize_components<'a>(segments: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for seg in segments {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s.to_string()),
        }
    }
    out
}

fn split_seps(s: &str) -> impl Iterator<Item = &str> {
    s.split(['\\', '/'])
}

fn parse_drive(s: &str) -> Option<WinPath> {
    let mut chars = s.chars();
    let letter = chars.next()?;
    if !letter.is_ascii_alphabetic() || chars.next()? != ':' {
        return None;
    }
    let rest = &s[2..];
    // `C:` or `C:foo` are drive-relative, not absolute.
    if !(rest.starts_with('\\') || rest.starts_with('/')) {
        return None;
    }
    Some(WinPath::Drive {
        letter: letter.to_ascii_lowercase(),
        parts: normalize_components(split_seps(rest)),
    })
}

fn parse_unc(rest: &str) -> Option<WinPath> {
    // rest = "server\share\..." (leading separators already removed)
    let mut it = split_seps(rest);
    let server = it.next().filter(|s| !s.is_empty())?;
    if server.eq_ignore_ascii_case("wsl$") || server.eq_ignore_ascii_case("wsl.localhost") {
        let distro = it.next().filter(|s| !s.is_empty())?;
        Some(WinPath::WslUnc {
            distro: distro.to_string(),
            parts: normalize_components(it),
        })
    } else {
        Some(WinPath::OtherUnc)
    }
}

fn parse_windows(s: &str) -> Option<WinPath> {
    // Verbatim / device prefixes: \\?\C:\..., \\.\C:\..., \\?\UNC\server\share\...
    for prefix in [r"\\?\", r"\\.\", "//?/", "//./"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            if let Some(head) = rest.get(..4) {
                if head.eq_ignore_ascii_case(r"UNC\") || head.eq_ignore_ascii_case("UNC/") {
                    return parse_unc(&rest[4..]);
                }
            }
            return parse_drive(rest);
        }
    }
    if let Some(rest) = s.strip_prefix(r"\\").or_else(|| s.strip_prefix("//")) {
        return parse_unc(rest);
    }
    parse_drive(s)
}

fn join_unix(root: &str, parts: &[String]) -> String {
    let mut out = String::from(root);
    for (i, p) in parts.iter().enumerate() {
        if i > 0 || !out.ends_with('/') {
            out.push('/');
        }
        out.push_str(p);
    }
    out
}

fn mount_root(root: &str) -> String {
    let trimmed = root.trim_end_matches('/');
    format!("{trimmed}/")
}

/// Convert a Windows path to the path seen inside WSL2, using the default
/// `/mnt/` automount root.
///
/// * `C:\Users\x` → `/mnt/c/Users/x` (drive letter lower-cased, `C:\` → `/mnt/c`)
/// * `\\?\C:\x` → `/mnt/c/x`
/// * `\\wsl$\Ubuntu\home\u` and `\\wsl.localhost\Ubuntu\home\u` → `/home/u`
///   (the distro name is dropped; see [`wsl_unc_distro`])
/// * a path that already starts with `/` is assumed to be a Linux path and is
///   returned with `\` converted to `/`
/// * relative paths, drive-relative paths (`C:foo`), other UNC shares and
///   non-UTF-8 paths → `None`
///
/// `.` components are removed and `..` is resolved lexically.
///
/// ```
/// use std::path::Path;
/// use winios_core::paths::to_wsl_path;
/// assert_eq!(to_wsl_path(Path::new(r"C:\Users\x")).as_deref(), Some("/mnt/c/Users/x"));
/// assert_eq!(to_wsl_path(Path::new(r"\\wsl$\Ubuntu\home\u")).as_deref(), Some("/home/u"));
/// ```
pub fn to_wsl_path(path: &Path) -> Option<String> {
    to_wsl_path_with_root(path, DEFAULT_WSL_MOUNT_ROOT)
}

/// [`to_wsl_path`] with a custom automount root (e.g. `"/"` or `"/win/"`).
pub fn to_wsl_path_with_root(path: &Path, mount_root_dir: &str) -> Option<String> {
    let s = path.to_str()?;
    if s.starts_with('/') && !s.starts_with("//") {
        let parts = normalize_components(split_seps(s));
        return Some(join_unix("/", &parts));
    }
    match parse_windows(s)? {
        WinPath::Drive { letter, parts } => {
            let root = format!("{}{letter}", mount_root(mount_root_dir));
            Some(join_unix(&root, &parts))
        }
        WinPath::WslUnc { parts, .. } => Some(join_unix("/", &parts)),
        WinPath::OtherUnc => None,
    }
}

/// For a `\\wsl$\<distro>\...` or `\\wsl.localhost\<distro>\...` path, return the
/// distro name; `None` for anything else.
pub fn wsl_unc_distro(path: &Path) -> Option<String> {
    match parse_windows(path.to_str()?)? {
        WinPath::WslUnc { distro, .. } => Some(distro),
        _ => None,
    }
}

/// Convert a WSL path under the default `/mnt/` automount root back to a Windows
/// path: `/mnt/c/Users/x` → `C:\Users\x`, `/mnt/d` → `D:\`.
///
/// Returns `None` for paths outside `/mnt/<letter>` (use
/// [`from_wsl_path_in_distro`] for those) and for relative paths.
///
/// ```
/// use std::path::PathBuf;
/// use winios_core::paths::from_wsl_path;
/// assert_eq!(from_wsl_path("/mnt/c/Users/x"), Some(PathBuf::from(r"C:\Users\x")));
/// assert_eq!(from_wsl_path("/home/u"), None);
/// ```
pub fn from_wsl_path(path: &str) -> Option<PathBuf> {
    from_wsl_path_with_root(path, DEFAULT_WSL_MOUNT_ROOT)
}

/// [`from_wsl_path`] with a custom automount root.
pub fn from_wsl_path_with_root(path: &str, mount_root_dir: &str) -> Option<PathBuf> {
    if !path.starts_with('/') {
        return None;
    }
    let root = mount_root(mount_root_dir);
    let rest = if root == "/" {
        &path[1..]
    } else {
        path.strip_prefix(root.as_str())
            .or_else(|| (path == root.trim_end_matches('/')).then_some(""))?
    };
    let mut segs = rest.split('/');
    let drive = segs.next()?;
    let mut dchars = drive.chars();
    let letter = dchars.next()?;
    if !letter.is_ascii_alphabetic() || dchars.next().is_some() {
        return None;
    }
    let parts = normalize_components(segs);
    let mut out = format!("{}:\\", letter.to_ascii_uppercase());
    out.push_str(&parts.join("\\"));
    Some(PathBuf::from(out))
}

/// Convert any absolute WSL path to a Windows path: `/mnt/<letter>/...` maps to
/// the drive, everything else to `\\wsl.localhost\<distro>\...`.
///
/// ```
/// use std::path::PathBuf;
/// use winios_core::paths::from_wsl_path_in_distro;
/// assert_eq!(
///     from_wsl_path_in_distro("/home/u/app", "Ubuntu"),
///     Some(PathBuf::from(r"\\wsl.localhost\Ubuntu\home\u\app"))
/// );
/// ```
pub fn from_wsl_path_in_distro(path: &str, distro: &str) -> Option<PathBuf> {
    if let Some(p) = from_wsl_path(path) {
        return Some(p);
    }
    if !path.starts_with('/') || distro.is_empty() || distro.contains(['\\', '/']) {
        return None;
    }
    let parts = normalize_components(path.split('/'));
    let mut out = format!(r"\\wsl.localhost\{distro}\");
    out.push_str(&parts.join("\\"));
    Some(PathBuf::from(out))
}

/// Convert a Windows drive path to the path under which Docker Desktop (WSL2
/// backend) exposes it to containers: `C:\x` → `/run/desktop/mnt/host/c/x`.
///
/// Returns `None` for relative paths, UNC paths (including `\\wsl$`) and
/// non-UTF-8 paths.
pub fn to_docker_desktop_path(path: &Path) -> Option<String> {
    match parse_windows(path.to_str()?)? {
        WinPath::Drive { letter, parts } => Some(join_unix(
            &format!("{DOCKER_DESKTOP_MOUNT_ROOT}{letter}"),
            &parts,
        )),
        _ => None,
    }
}

/// Quote a string for safe use as a single argument in a POSIX shell command
/// line (e.g. a path passed through `wsl.exe -- sh -c` or `ssh`).
///
/// ```
/// use winios_core::paths::shell_quote;
/// assert_eq!(shell_quote("/mnt/c/My Projects/it's"), r#"'/mnt/c/My Projects/it'\''s'"#);
/// ```
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | ':' | '=' | '+' | ',')
        })
    {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str(r"'\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wsl(p: &str) -> Option<String> {
        to_wsl_path(Path::new(p))
    }

    #[test]
    fn drive_paths() {
        assert_eq!(wsl(r"C:\Users\x").as_deref(), Some("/mnt/c/Users/x"));
        assert_eq!(
            wsl(r"d:\Projects\My App\ios").as_deref(),
            Some("/mnt/d/Projects/My App/ios")
        );
        assert_eq!(wsl("C:/Users/x/").as_deref(), Some("/mnt/c/Users/x"));
        assert_eq!(wsl(r"C:\").as_deref(), Some("/mnt/c"));
        assert_eq!(wsl("C:/").as_deref(), Some("/mnt/c"));
        assert_eq!(wsl(r"C:\a\\b\.\c\..\d").as_deref(), Some("/mnt/c/a/b/d"));
        assert_eq!(wsl(r"C:\..\..\x").as_deref(), Some("/mnt/c/x"));
        assert_eq!(
            wsl(r"C:\Users\Zvi\Données").as_deref(),
            Some("/mnt/c/Users/Zvi/Données")
        );
    }

    #[test]
    fn verbatim_paths() {
        assert_eq!(wsl(r"\\?\C:\Users\x").as_deref(), Some("/mnt/c/Users/x"));
        assert_eq!(wsl(r"\\.\E:\data").as_deref(), Some("/mnt/e/data"));
        assert_eq!(
            wsl(r"\\?\UNC\wsl$\Ubuntu\home\u").as_deref(),
            Some("/home/u")
        );
        assert_eq!(wsl(r"\\?\UNC\server\share\x"), None);
    }

    #[test]
    fn wsl_unc_paths() {
        assert_eq!(wsl(r"\\wsl$\Ubuntu\home\u").as_deref(), Some("/home/u"));
        assert_eq!(
            wsl(r"\\wsl.localhost\Ubuntu-22.04\home\u\app").as_deref(),
            Some("/home/u/app")
        );
        assert_eq!(wsl(r"\\WSL.LOCALHOST\Ubuntu").as_deref(), Some("/"));
        assert_eq!(wsl(r"\\wsl$\Ubuntu\").as_deref(), Some("/"));
        assert_eq!(wsl("//wsl$/Ubuntu/etc").as_deref(), Some("/etc"));
        assert_eq!(wsl(r"\\wsl$"), None);
        assert_eq!(
            wsl_unc_distro(Path::new(r"\\wsl.localhost\Debian\x")).as_deref(),
            Some("Debian")
        );
        assert_eq!(wsl_unc_distro(Path::new(r"C:\x")), None);
    }

    #[test]
    fn unsupported_paths() {
        assert_eq!(wsl(r"\\server\share\x"), None);
        assert_eq!(wsl(r"relative\x"), None);
        assert_eq!(wsl("x"), None);
        assert_eq!(wsl("C:foo"), None);
        assert_eq!(wsl("C:"), None);
        assert_eq!(wsl(""), None);
        assert_eq!(wsl("1:\\x"), None);
    }

    #[test]
    fn linux_paths_pass_through() {
        assert_eq!(wsl("/home/u/./app/").as_deref(), Some("/home/u/app"));
        assert_eq!(wsl("/").as_deref(), Some("/"));
    }

    #[test]
    fn custom_mount_root() {
        assert_eq!(
            to_wsl_path_with_root(Path::new(r"C:\x"), "/").as_deref(),
            Some("/c/x")
        );
        assert_eq!(
            to_wsl_path_with_root(Path::new(r"C:\x"), "/win").as_deref(),
            Some("/win/c/x")
        );
        assert_eq!(
            from_wsl_path_with_root("/c/x", "/"),
            Some(PathBuf::from(r"C:\x"))
        );
        assert_eq!(
            from_wsl_path_with_root("/win/c/x", "/win/"),
            Some(PathBuf::from(r"C:\x"))
        );
        assert_eq!(from_wsl_path_with_root("/home/x", "/"), None);
    }

    #[test]
    fn from_wsl() {
        assert_eq!(
            from_wsl_path("/mnt/c/Users/x"),
            Some(PathBuf::from(r"C:\Users\x"))
        );
        assert_eq!(from_wsl_path("/mnt/d"), Some(PathBuf::from(r"D:\")));
        assert_eq!(from_wsl_path("/mnt/d/"), Some(PathBuf::from(r"D:\")));
        assert_eq!(
            from_wsl_path("/mnt/c/a//b/../c"),
            Some(PathBuf::from(r"C:\a\c"))
        );
        assert_eq!(from_wsl_path("/mnt/cdrom/x"), None);
        assert_eq!(from_wsl_path("/mnt"), None);
        assert_eq!(from_wsl_path("/mnt/"), None);
        assert_eq!(from_wsl_path("/home/u"), None);
        assert_eq!(from_wsl_path("mnt/c/x"), None);
        assert_eq!(from_wsl_path("/mnt/1/x"), None);
    }

    #[test]
    fn round_trip() {
        for p in [
            r"C:\Users\x",
            r"D:\Projects\My App\ios\Runner.xcworkspace",
            r"E:\",
        ] {
            let w = to_wsl_path(Path::new(p)).unwrap();
            assert_eq!(from_wsl_path(&w), Some(PathBuf::from(p)), "{p} via {w}");
        }
    }

    #[test]
    fn distro_paths() {
        assert_eq!(
            from_wsl_path_in_distro("/home/u/app", "Ubuntu"),
            Some(PathBuf::from(r"\\wsl.localhost\Ubuntu\home\u\app"))
        );
        assert_eq!(
            from_wsl_path_in_distro("/mnt/c/x", "Ubuntu"),
            Some(PathBuf::from(r"C:\x"))
        );
        assert_eq!(
            from_wsl_path_in_distro("/", "Ubuntu"),
            Some(PathBuf::from(r"\\wsl.localhost\Ubuntu\"))
        );
        assert_eq!(from_wsl_path_in_distro("rel", "Ubuntu"), None);
        assert_eq!(from_wsl_path_in_distro("/x", ""), None);
        assert_eq!(from_wsl_path_in_distro("/x", r"a\b"), None);
        // Distro round trip through the UNC form.
        let unc = from_wsl_path_in_distro("/home/u", "Ubuntu").unwrap();
        assert_eq!(to_wsl_path(&unc).as_deref(), Some("/home/u"));
    }

    #[test]
    fn docker_desktop() {
        let d = |p: &str| to_docker_desktop_path(Path::new(p));
        assert_eq!(d(r"C:\x").as_deref(), Some("/run/desktop/mnt/host/c/x"));
        assert_eq!(
            d(r"D:\a b\c").as_deref(),
            Some("/run/desktop/mnt/host/d/a b/c")
        );
        assert_eq!(d(r"C:\").as_deref(), Some("/run/desktop/mnt/host/c"));
        assert_eq!(d(r"\\?\C:\x").as_deref(), Some("/run/desktop/mnt/host/c/x"));
        assert_eq!(d(r"\\wsl$\Ubuntu\x"), None);
        assert_eq!(d("/home/x"), None);
        assert_eq!(d("rel"), None);
    }

    #[test]
    fn quoting() {
        assert_eq!(shell_quote("/mnt/c/x"), "/mnt/c/x");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("$(rm -rf /)"), "'$(rm -rf /)'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
    }
}
