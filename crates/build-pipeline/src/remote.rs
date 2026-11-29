//! SSH / SCP command construction and remote shell-script helpers.
//!
//! The build host is the macOS guest reachable over SSH (`VmConfig::ssh_*`). This
//! crate deliberately does not depend on `winios-vm-engine`; it builds its own
//! [`CommandSpec`]s:
//!
//! ```text
//! ssh -p <port> -o BatchMode=yes -o ConnectTimeout=20 -o ServerAliveInterval=30
//!     -o StrictHostKeyChecking=accept-new [-i <key> -o IdentitiesOnly=yes]
//!     <user>@<host> -- "/bin/bash -c '<script>'"
//! ```
//!
//! Every remote script is executed by `/bin/bash -c` (not the user's login shell,
//! which is zsh on macOS and aborts on unmatched globs) after a [`preamble`] that
//! sets up `PATH`, a UTF-8 locale (required by CocoaPods) and the dependency cache
//! environment.

use std::path::Path;
use std::time::Duration;

use winios_core::{CommandSpec, VmConfig};

/// Default timeout for short remote housekeeping commands.
pub const SHORT_TIMEOUT: Duration = Duration::from_secs(120);
/// Default timeout for file transfers (`scp`).
pub const TRANSFER_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Remote directory (under `$HOME`) holding persisted dependency caches.
pub const REMOTE_CACHE_DIR: &str = "winios-cache";

/// Quote `s` for a POSIX shell using single quotes.
pub fn sh_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:@%+,".contains(c))
    {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// Shell expression for a remote path. A leading `~/` (or a bare `~`) is expanded
/// to `"$HOME"`; everything else is single-quoted.
pub fn remote_path(path: &str) -> String {
    if path == "~" {
        "\"$HOME\"".to_string()
    } else if let Some(rest) = path.strip_prefix("~/") {
        format!("\"$HOME\"/{}", sh_quote(rest))
    } else {
        sh_quote(path)
    }
}

/// Join two POSIX path fragments with exactly one `/`.
pub fn posix_join(base: &str, rel: &str) -> String {
    let rel = rel.trim_start_matches("./").trim_start_matches('/');
    if rel.is_empty() {
        return base.to_string();
    }
    if base.ends_with('/') {
        format!("{base}{rel}")
    } else {
        format!("{base}/{rel}")
    }
}

fn ssh_common_options(port_flag: &str, vm: &VmConfig) -> Vec<String> {
    let mut args = vec![
        port_flag.to_string(),
        vm.ssh_port.to_string(),
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ConnectTimeout=20".into(),
        "-o".into(),
        "ServerAliveInterval=30".into(),
        "-o".into(),
        "StrictHostKeyChecking=accept-new".into(),
    ];
    args.extend(vm.ssh_transport_options());
    if let Some(key) = &vm.ssh_key_path {
        args.push("-i".into());
        args.push(key.display().to_string());
        args.push("-o".into());
        args.push("IdentitiesOnly=yes".into());
    }
    args
}

/// `user@host` destination.
pub fn ssh_destination(vm: &VmConfig) -> String {
    format!("{}@{}", vm.ssh_user, vm.ssh_host)
}

/// SSH spec running `remote_command` verbatim through the remote login shell.
pub fn ssh_raw_spec(vm: &VmConfig, remote_command: &str) -> CommandSpec {
    CommandSpec::new("ssh")
        .args(ssh_common_options("-p", vm))
        .arg(ssh_destination(vm))
        .arg("--")
        .arg(remote_command)
}

/// SSH spec running `script` under `/bin/bash -c`.
pub fn ssh_spec(vm: &VmConfig, script: &str) -> CommandSpec {
    ssh_raw_spec(vm, &format!("/bin/bash -c {}", sh_quote(script)))
}

/// `scp` upload of `local_file_name` (relative to `local_dir`, which becomes the
/// working directory so Windows drive-letter colons never confuse scp) to
/// `remote_path` on the guest.
pub fn scp_upload_spec(
    vm: &VmConfig,
    local_dir: &Path,
    local_file_name: &str,
    remote_path: &str,
) -> CommandSpec {
    CommandSpec::new("scp")
        .args(ssh_common_options("-P", vm))
        .arg("-q")
        .arg(local_file_name)
        .arg(format!("{}:{remote_path}", ssh_destination(vm)))
        .cwd(local_dir)
        .timeout(TRANSFER_TIMEOUT)
}

/// `scp` download of `remote_path` into `local_dir/local_file_name`.
pub fn scp_download_spec(
    vm: &VmConfig,
    remote_path: &str,
    local_dir: &Path,
    local_file_name: &str,
) -> CommandSpec {
    CommandSpec::new("scp")
        .args(ssh_common_options("-P", vm))
        .arg("-q")
        .arg(format!("{}:{remote_path}", ssh_destination(vm)))
        .arg(local_file_name)
        .cwd(local_dir)
        .timeout(TRANSFER_TIMEOUT)
}

/// Remote cache locations used when `persist_dependency_caches` is enabled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheDirs {
    /// `CP_HOME_DIR` (CocoaPods specs repo + pod cache).
    pub cocoapods: String,
    /// `PUB_CACHE` (Dart / Flutter packages).
    pub pub_cache: String,
    /// `-clonedSourcePackagesDirPath` (Swift Package Manager checkouts).
    pub spm: String,
}

impl CacheDirs {
    /// Cache dirs under `~/winios-cache`.
    pub fn default_remote() -> Self {
        Self {
            cocoapods: format!("~/{REMOTE_CACHE_DIR}/cocoapods"),
            pub_cache: format!("~/{REMOTE_CACHE_DIR}/pub"),
            spm: format!("~/{REMOTE_CACHE_DIR}/spm"),
        }
    }
}

/// Common script header: strict mode, PATH, locale, non-interactive tooling and
/// (optionally) the persisted dependency caches.
pub fn preamble(caches: Option<&CacheDirs>) -> String {
    let mut s = String::from(
        "set -e\n\
         if [ -x /usr/libexec/path_helper ]; then eval \"$(/usr/libexec/path_helper -s)\"; fi\n\
         export PATH=\"$HOME/flutter/bin:$HOME/development/flutter/bin:$HOME/fvm/default/bin:$HOME/.pub-cache/bin:/opt/homebrew/bin:/opt/homebrew/sbin:/usr/local/bin:$HOME/.rbenv/shims:$HOME/.gem/bin:$PATH\"\n\
         export LANG=en_US.UTF-8 LC_ALL=en_US.UTF-8\n\
         export CI=true FLUTTER_SUPPRESS_ANALYTICS=true COCOAPODS_DISABLE_STATS=true\n",
    );
    if let Some(c) = caches {
        s.push_str(&format!(
            "export CP_HOME_DIR={cp} PUB_CACHE={pubc}\nmkdir -p \"$CP_HOME_DIR\" \"$PUB_CACHE\" {spm}\n",
            cp = remote_path(&c.cocoapods),
            pubc = remote_path(&c.pub_cache),
            spm = remote_path(&c.spm),
        ));
    }
    s
}

/// Script line recording the shell's PID (== process-group id, because sshd
/// `setsid()`s the session) so a later [`kill_group_script`] can stop the whole
/// remote tree.
pub fn pidfile_line(pidfile: &str) -> String {
    format!("echo $$ > {}\n", sh_quote(pidfile))
}

/// Best-effort script that terminates the process group recorded in `pidfile`.
pub fn kill_group_script(pidfile: &str) -> String {
    let p = sh_quote(pidfile);
    format!(
        "if [ -f {p} ]; then PGID=$(cat {p}); if [ -n \"$PGID\" ]; then kill -TERM -- -\"$PGID\" 2>/dev/null || true; sleep 2; kill -KILL -- -\"$PGID\" 2>/dev/null || true; fi; rm -f {p}; fi\n"
    )
}

/// Directory names never synced to the build host (they are host- or
/// guest-specific build products and caches). Matched at any depth.
pub const SYNC_EXCLUDES: [&str; 5] = ["build", ".dart_tool", "Pods", ".git", ".winios-staging"];

/// Local `tar` (bsdtar ships with Windows 10+) creating a gzip archive of
/// `project_dir` at `archive_path`, excluding [`SYNC_EXCLUDES`].
pub fn tar_create_spec(project_dir: &Path, archive_path: &Path) -> CommandSpec {
    let mut spec = CommandSpec::new("tar")
        .arg("-c")
        .arg("-z")
        .arg("-f")
        .arg(archive_path.display().to_string());
    for ex in SYNC_EXCLUDES {
        spec = spec.arg(format!("--exclude={ex}"));
    }
    spec.arg(".").cwd(project_dir).timeout(TRANSFER_TIMEOUT)
}

/// Remote script: unpack `archive` into a staging dir, mirror it into
/// `workspace` with `rsync --delete` (excluded dirs such as `build/` and `Pods/`
/// are preserved so incremental builds and pod caches survive), then clean up.
pub fn extract_script(archive: &str, workspace: &str, staging: &str) -> String {
    let a = remote_path(archive);
    let w = remote_path(workspace);
    let s = remote_path(staging);
    let excludes: String = SYNC_EXCLUDES
        .iter()
        .map(|e| format!(" --exclude {}", sh_quote(&format!("{e}/"))))
        .collect();
    format!(
        "set -e\n\
         rm -rf {s}\n\
         mkdir -p {w} {s}\n\
         tar -xzf {a} -C {s}\n\
         if command -v rsync >/dev/null 2>&1; then\n  rsync -a --delete{excludes} {s}/ {w}/\n\
         else\n  cp -R {s}/. {w}/\nfi\n\
         rm -rf {s} {a}\n\
         echo \"winios: sources synced to {wd}\"\n",
        wd = workspace.replace('"', "")
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(sh_quote("abc/def.txt"), "abc/def.txt");
        assert_eq!(sh_quote("a b"), "'a b'");
        assert_eq!(sh_quote("it's"), "'it'\\''s'");
        assert_eq!(sh_quote(""), "''");
        assert_eq!(sh_quote("$HOME"), "'$HOME'");
        assert_eq!(remote_path("~/x y"), "\"$HOME\"/'x y'");
        assert_eq!(remote_path("~"), "\"$HOME\"");
        assert_eq!(remote_path("/Users/u/ws"), "/Users/u/ws");
    }

    #[test]
    fn join() {
        assert_eq!(posix_join("/a", "b"), "/a/b");
        assert_eq!(posix_join("/a/", "./b"), "/a/b");
        assert_eq!(posix_join("/a", ""), "/a");
    }

    #[test]
    fn ssh_spec_shape() {
        let vm = VmConfig::default();
        let spec = ssh_spec(&vm, "echo 'hi'");
        assert_eq!(spec.program, "ssh");
        assert_eq!(
            spec.args,
            vec![
                "-p",
                "50922",
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=20",
                "-o",
                "ServerAliveInterval=30",
                "-o",
                "StrictHostKeyChecking=accept-new",
                "user@127.0.0.1",
                "--",
                "/bin/bash -c 'echo '\\''hi'\\'''",
            ]
        );
    }

    #[test]
    fn ssh_spec_with_key() {
        let vm = VmConfig {
            ssh_key_path: Some(PathBuf::from(r"C:\Users\me\.ssh\id_ed25519")),
            ssh_user: "builder".into(),
            ssh_host: "10.0.0.5".into(),
            ssh_port: 2222,
            ..VmConfig::default()
        };
        let spec = ssh_raw_spec(&vm, "true");
        let i = spec.args.iter().position(|a| a == "-i").unwrap();
        assert_eq!(spec.args[i + 1], r"C:\Users\me\.ssh\id_ed25519");
        assert!(spec.args.contains(&"IdentitiesOnly=yes".to_string()));
        assert_eq!(spec.args[1], "2222");
        assert!(spec.args.contains(&"builder@10.0.0.5".to_string()));
        assert_eq!(spec.args.last().unwrap(), "true");
    }

    #[test]
    fn scp_specs_use_cwd_and_uppercase_port() {
        let vm = VmConfig::default();
        let dir = PathBuf::from(r"C:\stage");
        let up = scp_upload_spec(&vm, &dir, "b1.tgz", "/tmp/b1.tgz");
        assert_eq!(up.program, "scp");
        assert_eq!(up.args[0], "-P");
        assert_eq!(up.cwd.as_deref(), Some(dir.as_path()));
        assert_eq!(
            &up.args[up.args.len() - 2..],
            ["b1.tgz", "user@127.0.0.1:/tmp/b1.tgz"]
        );
        let down = scp_download_spec(&vm, "/ws/x.ipa", &dir, "x.ipa");
        assert_eq!(
            &down.args[down.args.len() - 2..],
            ["user@127.0.0.1:/ws/x.ipa", "x.ipa"]
        );
        assert!(down.timeout.is_some());
    }

    #[test]
    fn tar_spec_excludes() {
        let spec = tar_create_spec(Path::new("proj"), Path::new("out.tgz"));
        assert_eq!(spec.program, "tar");
        for ex in [
            "--exclude=build",
            "--exclude=.dart_tool",
            "--exclude=Pods",
            "--exclude=.git",
        ] {
            assert!(spec.args.contains(&ex.to_string()), "{ex}");
        }
        assert_eq!(spec.args.last().unwrap(), ".");
        assert_eq!(spec.cwd.as_deref(), Some(Path::new("proj")));
    }

    #[test]
    fn extract_script_preserves_excluded_dirs() {
        let s = extract_script("/tmp/a.tgz", "/Users/u/ws", "/tmp/stg");
        assert!(s.contains("rsync -a --delete --exclude build/ --exclude .dart_tool/ --exclude Pods/ --exclude .git/"));
        assert!(s.contains("tar -xzf /tmp/a.tgz -C /tmp/stg"));
        assert!(s.contains("rm -rf /tmp/stg /tmp/a.tgz"));
    }

    #[test]
    fn preamble_caches() {
        assert!(!preamble(None).contains("CP_HOME_DIR"));
        let p = preamble(Some(&CacheDirs::default_remote()));
        assert!(p.contains("export CP_HOME_DIR=\"$HOME\"/winios-cache/cocoapods PUB_CACHE=\"$HOME\"/winios-cache/pub"));
        assert!(p.contains("LANG=en_US.UTF-8"));
    }

    #[test]
    fn kill_script_targets_group() {
        let s = kill_group_script("/tmp/winios-build-x.pid");
        assert!(s.contains("kill -TERM -- -\"$PGID\""));
        assert!(s.contains("rm -f /tmp/winios-build-x.pid"));
    }
}
