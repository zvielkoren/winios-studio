//! `ssh` command builders for talking to the macOS guest.

use std::time::Duration;

use winios_core::{CommandSpec, VmConfig};

/// Exit code OpenSSH uses for its own (connection / auth) errors.
pub const SSH_ERROR_EXIT: i32 = 255;

fn destination(config: &VmConfig) -> String {
    format!("{}@{}", config.ssh_user, config.ssh_host)
}

fn push_key(spec: CommandSpec, config: &VmConfig) -> CommandSpec {
    match &config.ssh_key_path {
        Some(key) => spec.arg("-i").arg(key.to_string_lossy().into_owned()),
        None => spec,
    }
}

/// `ssh -p <port> -o StrictHostKeyChecking=accept-new -o BatchMode=yes [-i key] user@host -- <cmd>`.
pub fn ssh_command(config: &VmConfig, remote_command: &str) -> CommandSpec {
    let spec = CommandSpec::new("ssh").args([
        "-p".to_string(),
        config.ssh_port.to_string(),
        "-o".into(),
        "StrictHostKeyChecking=accept-new".into(),
        "-o".into(),
        "BatchMode=yes".into(),
    ]);
    push_key(spec.args(config.ssh_transport_options()), config)
        .arg(destination(config))
        .arg("--")
        .arg(remote_command)
}

/// Readiness probe:
/// `ssh -o BatchMode=yes -o ConnectTimeout=<s> -o StrictHostKeyChecking=accept-new -p <port> [-i key] user@host true`.
pub fn ssh_probe_command(config: &VmConfig, connect_timeout: Duration) -> CommandSpec {
    let secs = connect_timeout.as_secs().max(1);
    let spec = CommandSpec::new("ssh").args([
        "-o".to_string(),
        "BatchMode=yes".into(),
        "-o".into(),
        format!("ConnectTimeout={secs}"),
        "-o".into(),
        "StrictHostKeyChecking=accept-new".into(),
        "-p".into(),
        config.ssh_port.to_string(),
    ]);
    push_key(spec.args(config.ssh_transport_options()), config)
        .arg(destination(config))
        .arg("true")
        // Hard upper bound in case the TCP connect succeeds but the handshake hangs.
        .timeout(Duration::from_secs(secs + 10))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn ssh_spec_without_key() {
        let spec = ssh_command(&VmConfig::default(), "sw_vers -productVersion");
        assert_eq!(spec.program, "ssh");
        assert_eq!(
            spec.args,
            [
                "-p",
                "50922",
                "-o",
                "StrictHostKeyChecking=accept-new",
                "-o",
                "BatchMode=yes",
                "user@127.0.0.1",
                "--",
                "sw_vers -productVersion"
            ]
        );
    }

    #[test]
    fn ssh_spec_with_key() {
        let cfg = VmConfig {
            ssh_key_path: Some(PathBuf::from(r"C:\Users\me\.ssh\winios_ed25519")),
            ssh_user: "dev".into(),
            ssh_port: 2222,
            ..VmConfig::default()
        };
        let spec = ssh_command(&cfg, "true");
        let i = spec.args.iter().position(|a| a == "-i").unwrap();
        assert_eq!(spec.args[i + 1], r"C:\Users\me\.ssh\winios_ed25519");
        assert_eq!(spec.args[i + 2], "dev@127.0.0.1");
        assert_eq!(&spec.args[..2], ["-p", "2222"]);
    }

    #[test]
    fn probe_spec() {
        let spec = ssh_probe_command(&VmConfig::default(), Duration::from_secs(3));
        assert_eq!(
            spec.args,
            [
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=3",
                "-o",
                "StrictHostKeyChecking=accept-new",
                "-p",
                "50922",
                "user@127.0.0.1",
                "true"
            ]
        );
        assert_eq!(spec.timeout, Some(Duration::from_secs(13)));
    }
}
