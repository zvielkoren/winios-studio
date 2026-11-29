//! Windows ↔ macOS shared-folder plumbing.
//!
//! ## Chosen approach: 9p / virtfs through Docker-OSX `EXTRA`
//!
//! The shared folder travels through three layers:
//!
//! 1. **Windows → Docker Desktop VM.** The Windows directory (`C:\Users\me\proj`) is
//!    bind-mounted into the container using Docker Desktop's host mount namespace
//!    (`/run/desktop/mnt/host/c/Users/me/proj`, see [`docker_desktop_path`]) at
//!    [`CONTAINER_SHARE_DIR`].
//! 2. **Container → QEMU guest.** Docker-OSX appends the `EXTRA` environment
//!    variable to its QEMU command line, so we add
//!    `-virtfs local,path=/mnt/winios-shared,mount_tag=winios-shared,security_model=none,id=winios-shared`
//!    (see [`virtfs_qemu_args`]). `security_model=none` is used because QEMU runs
//!    as the unprivileged `arch` user inside Docker-OSX.
//! 3. **Guest.** macOS ships `mount_9p`, which mounts the tag at
//!    `/Volumes/winios-shared`. [`mount_script`] mounts it (via passwordless
//!    `sudo -n`) and symlinks `VmConfig::shared_guest_dir` to that volume so build
//!    tooling sees a stable path.
//!
//! sshfs was rejected because it requires macFUSE (a kernel extension that needs
//! interactive approval in Recovery) and an SSH server on the Windows side.

use std::path::Path;

/// 9p mount tag shared between QEMU and the guest.
pub const SHARE_MOUNT_TAG: &str = "winios-shared";

/// Path inside the Docker-OSX container where the Windows directory is bind-mounted.
pub const CONTAINER_SHARE_DIR: &str = "/mnt/winios-shared";

/// Path inside the Docker-OSX container where the cached recovery image directory
/// is bind-mounted (read-only).
pub const CONTAINER_RECOVERY_DIR: &str = "/winios/recovery";

/// Where macOS mounts the 9p share (`mount_9p <tag>` mounts at `/Volumes/<tag>`).
pub fn guest_volume_path() -> String {
    format!("/Volumes/{SHARE_MOUNT_TAG}")
}

/// Split `C:\foo\bar` (optionally `\\?\`-prefixed, either slash style) into
/// `('c', "foo/bar")`. Returns `None` for anything that is not a drive-letter path.
fn split_drive_path(raw: &str) -> Option<(char, String)> {
    let s = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix("//?/"))
        .unwrap_or(raw);
    let mut chars = s.chars();
    let drive = chars.next()?;
    if !drive.is_ascii_alphabetic() || chars.next()? != ':' {
        return None;
    }
    let rest: String = chars.collect();
    if !(rest.is_empty() || rest.starts_with('\\') || rest.starts_with('/')) {
        // `C:foo` is drive-relative; we cannot resolve it reliably.
        return None;
    }
    let rest = rest
        .split(['\\', '/'])
        .filter(|seg| !seg.is_empty())
        .collect::<Vec<_>>()
        .join("/");
    Some((drive.to_ascii_lowercase(), rest))
}

fn join_root(root: &str, drive: char, rest: &str) -> String {
    if rest.is_empty() {
        format!("{root}/{drive}")
    } else {
        format!("{root}/{drive}/{rest}")
    }
}

/// Convert a Windows path to the path Docker Desktop (WSL2 backend) resolves for
/// bind mounts: `C:\x\y` → `/run/desktop/mnt/host/c/x/y`.
///
/// Paths that are already POSIX (start with `/`) are returned unchanged; other
/// non-drive paths (UNC shares, relative paths) are returned with backslashes
/// replaced by forward slashes, which Docker Desktop also accepts.
pub fn docker_desktop_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if raw.starts_with('/') && !raw.starts_with("//?/") {
        return raw.into_owned();
    }
    match split_drive_path(&raw) {
        Some((drive, rest)) => join_root("/run/desktop/mnt/host", drive, &rest),
        None => raw.replace('\\', "/"),
    }
}

/// Convert a Windows path to its WSL2 mount path: `C:\x\y` → `/mnt/c/x/y`.
///
/// Returns `None` for non drive-letter paths. POSIX paths are returned unchanged.
pub fn wsl_path(path: &Path) -> Option<String> {
    let raw = path.to_string_lossy();
    if raw.starts_with('/') && !raw.starts_with("//?/") {
        return Some(raw.into_owned());
    }
    split_drive_path(&raw).map(|(drive, rest)| join_root("/mnt", drive, &rest))
}

/// QEMU arguments that expose [`CONTAINER_SHARE_DIR`] to the guest as a 9p share.
pub fn virtfs_qemu_args() -> String {
    format!(
        "-virtfs local,path={CONTAINER_SHARE_DIR},mount_tag={SHARE_MOUNT_TAG},security_model=none,id={SHARE_MOUNT_TAG}"
    )
}

/// Quote `s` for a POSIX shell using single quotes.
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:@%+,".contains(c))
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Exit code used by [`mount_script`] when `guest_dir` is occupied by a non-empty
/// directory or a regular file.
pub const MOUNT_TARGET_OCCUPIED_EXIT: i32 = 3;

/// POSIX `sh` script (run inside macOS) that ensures the 9p share is mounted and
/// `guest_dir` is a symlink to it. Idempotent.
pub fn mount_script(guest_dir: &str) -> String {
    let vol = guest_volume_path();
    let target = shell_quote(guest_dir);
    let tag = shell_quote(SHARE_MOUNT_TAG);
    let vol_q = shell_quote(&vol);
    let occupied = MOUNT_TARGET_OCCUPIED_EXIT;
    format!(
        r#"set -e
tag={tag}
vol={vol_q}
target={target}
if ! mount | grep -q " on $vol "; then
  sudo -n mount_9p "$tag"
fi
mkdir -p "$(dirname "$target")"
if [ -L "$target" ]; then
  rm -f "$target"
elif [ -d "$target" ]; then
  rmdir "$target" 2>/dev/null || {{ echo "winios: $target is a non-empty directory" >&2; exit {occupied}; }}
elif [ -e "$target" ]; then
  echo "winios: $target exists and is not a directory" >&2; exit {occupied}
fi
ln -s "$vol" "$target"
echo "winios: $vol -> $target"
"#
    )
}

/// Remote command that runs [`mount_script`] under `/bin/sh` regardless of the
/// user's login shell.
pub fn mount_remote_command(guest_dir: &str) -> String {
    format!("/bin/sh -c {}", shell_quote(&mount_script(guest_dir)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn docker_desktop_paths() {
        let cases = [
            (r"C:\Users\me\proj", "/run/desktop/mnt/host/c/Users/me/proj"),
            (r"D:\", "/run/desktop/mnt/host/d"),
            (r"C:", "/run/desktop/mnt/host/c"),
            (r"c:/Users/me/", "/run/desktop/mnt/host/c/Users/me"),
            (r"\\?\E:\Work\My App", "/run/desktop/mnt/host/e/Work/My App"),
            ("/home/me/proj", "/home/me/proj"),
            (r"\\server\share\x", "//server/share/x"),
        ];
        for (input, want) in cases {
            assert_eq!(docker_desktop_path(&PathBuf::from(input)), want, "{input}");
        }
    }

    #[test]
    fn wsl_paths() {
        assert_eq!(
            wsl_path(&PathBuf::from(r"C:\Users\me\proj")).as_deref(),
            Some("/mnt/c/Users/me/proj")
        );
        assert_eq!(wsl_path(&PathBuf::from(r"Z:\")).as_deref(), Some("/mnt/z"));
        assert_eq!(
            wsl_path(&PathBuf::from("/srv/x")).as_deref(),
            Some("/srv/x")
        );
        assert_eq!(wsl_path(&PathBuf::from(r"C:relative")), None);
        assert_eq!(wsl_path(&PathBuf::from(r"\\server\share")), None);
    }

    #[test]
    fn quoting() {
        assert_eq!(shell_quote("/Users/user/x"), "/Users/user/x");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("$(rm -rf /)"), "'$(rm -rf /)'");
    }

    #[test]
    fn virtfs_args_reference_container_dir_and_tag() {
        let a = virtfs_qemu_args();
        assert!(a.starts_with("-virtfs local,"));
        assert!(a.contains("path=/mnt/winios-shared"));
        assert!(a.contains("mount_tag=winios-shared"));
    }

    #[test]
    fn mount_script_is_quoted_and_idempotent() {
        let s = mount_script("/Users/user/my shared");
        assert!(s.contains("target='/Users/user/my shared'"));
        assert!(s.contains("sudo -n mount_9p \"$tag\""));
        assert!(s.contains("ln -s \"$vol\" \"$target\""));
        let cmd = mount_remote_command("/Users/user/x");
        assert!(cmd.starts_with("/bin/sh -c '"));
    }
}
