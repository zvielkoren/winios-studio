//! `usbipd-win` (≥ 4.x) command building and output parsing.
//!
//! Everything in this module is pure: command specs are built by functions and tool
//! output is parsed by functions, so the whole surface is unit-testable on fixtures.

use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use serde::Deserialize;
use winios_core::{CommandOutput, CommandSpec, CoreError, UsbLinkState};

use crate::UsbipdDevice;

/// Name of the usbipd-win executable.
pub const USBIPD: &str = "usbipd";

/// Timeout for read-only usbipd queries (`list`, `state`).
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(15);

/// Timeout for `bind` / `attach` / `detach` (attach may start the WSL2 VM).
pub const MUTATE_TIMEOUT: Duration = Duration::from_secs(90);

/// `usbipd list`.
pub fn list_spec() -> CommandSpec {
    CommandSpec::new(USBIPD).arg("list").timeout(QUERY_TIMEOUT)
}

/// `usbipd state` (machine-readable JSON, usbipd-win ≥ 4.0).
pub fn state_spec() -> CommandSpec {
    CommandSpec::new(USBIPD).arg("state").timeout(QUERY_TIMEOUT)
}

/// `usbipd bind --busid <busid>` (requires administrator rights once per device).
pub fn bind_spec(busid: &str) -> CommandSpec {
    CommandSpec::new(USBIPD)
        .args(["bind", "--busid", busid])
        .timeout(MUTATE_TIMEOUT)
}

/// Whether `busid` looks like a usbipd bus id (`1-9`, `2-1.3`).
pub fn is_valid_busid(busid: &str) -> bool {
    let mut parts = busid.splitn(2, '-');
    let (Some(bus), Some(port)) = (parts.next(), parts.next()) else {
        return false;
    };
    !bus.is_empty()
        && bus.chars().all(|c| c.is_ascii_digit())
        && !port.is_empty()
        && port
            .split('.')
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

/// `usbipd bind --busid <busid>` run through a Windows UAC prompt
/// (`Start-Process -Verb RunAs -Wait`). Returns `None` for a malformed bus id.
/// Exits non-zero when the user declines the prompt.
pub fn bind_elevated_spec(busid: &str) -> Option<CommandSpec> {
    if !is_valid_busid(busid) {
        return None;
    }
    let script = format!(
        "$p = Start-Process -FilePath usbipd -ArgumentList 'bind','--busid','{busid}' -Verb RunAs -Wait -PassThru -WindowStyle Hidden; exit $p.ExitCode"
    );
    Some(
        CommandSpec::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg(script)
            .timeout(Duration::from_secs(300)),
    )
}

/// `usbipd attach --wsl --busid <busid>`.
///
/// usbipd-win 4.x attaches to the single WSL2 utility VM shared by every distro, so
/// no distribution name is passed.
pub fn attach_spec(busid: &str) -> CommandSpec {
    CommandSpec::new(USBIPD)
        .args(["attach", "--wsl", "--busid", busid])
        .timeout(MUTATE_TIMEOUT)
}

/// `usbipd detach --busid <busid>`.
pub fn detach_spec(busid: &str) -> CommandSpec {
    CommandSpec::new(USBIPD)
        .args(["detach", "--busid", busid])
        .timeout(MUTATE_TIMEOUT)
}

fn list_row_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    crate::cached_regex(
        &RE,
        r"^(?P<busid>\d+-[\d.]+)\s+(?P<vid>[0-9A-Fa-f]{4}):(?P<pid>[0-9A-Fa-f]{4})\s+(?P<desc>.*?)\s+(?P<state>Not shared|Shared \(forced\)|Shared|Attached(?: - \S.*)?)\s*$",
    )
}

/// Map a usbipd state column (`Not shared`, `Shared`, `Shared (forced)`, `Attached`,
/// legacy `Attached - Ubuntu`) to [`UsbLinkState`].
pub fn parse_link_state(s: &str) -> Option<UsbLinkState> {
    let s = s.trim();
    if s.eq_ignore_ascii_case("not shared") || s.eq_ignore_ascii_case("not attached") {
        Some(UsbLinkState::NotShared)
    } else if s.to_ascii_lowercase().starts_with("shared") {
        Some(UsbLinkState::Shared)
    } else if s.to_ascii_lowercase().starts_with("attached") {
        Some(UsbLinkState::Attached)
    } else {
        None
    }
}

/// Parse the `Connected:` table of `usbipd list` (v4 format). The `Persisted:`
/// section and any warnings are ignored. VID/PID are normalised to lowercase.
pub fn parse_usbipd_list(output: &str) -> Vec<UsbipdDevice> {
    #[derive(PartialEq)]
    enum Section {
        Preamble,
        Connected,
        Other,
    }
    let mut section = Section::Preamble;
    let mut devices = Vec::new();
    for raw in output.lines() {
        let line = raw.trim_end();
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.eq_ignore_ascii_case("connected:") {
            section = Section::Connected;
            continue;
        }
        if trimmed.ends_with(':') && !trimmed.contains(' ') {
            // `Persisted:` or any future section header.
            section = Section::Other;
            continue;
        }
        // Older usbipd builds print the table without a `Connected:` header.
        if section == Section::Other {
            continue;
        }
        if let Some(c) = list_row_re().and_then(|re| re.captures(trimmed)) {
            let state = parse_link_state(&c["state"]).unwrap_or(UsbLinkState::NotShared);
            devices.push(UsbipdDevice {
                busid: c["busid"].to_string(),
                vid: c["vid"].to_ascii_lowercase(),
                pid: c["pid"].to_ascii_lowercase(),
                description: c["desc"].trim().to_string(),
                state,
            });
        }
    }
    devices
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StateDoc {
    #[serde(default)]
    devices: Vec<StateDevice>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StateDevice {
    bus_id: Option<String>,
    #[serde(rename = "ClientIPAddress")]
    client_ip_address: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    instance_id: Option<String>,
    #[serde(default)]
    persisted_guid: Option<String>,
}

/// Extract `(vid, pid)` (lowercase) from a Windows instance id such as
/// `USB\VID_05AC&PID_12A8\00008110...`.
pub fn vid_pid_from_instance_id(instance_id: &str) -> Option<(String, String)> {
    let upper = instance_id.to_ascii_uppercase();
    let hex4 = |key: &str| -> Option<String> {
        let start = upper.find(key)? + key.len();
        let v = upper.get(start..start + 4)?;
        v.chars()
            .all(|c| c.is_ascii_hexdigit())
            .then(|| v.to_ascii_lowercase())
    };
    Some((hex4("VID_")?, hex4("PID_")?))
}

/// Parse the JSON document printed by `usbipd state`. Devices that are only
/// persisted (no `BusId`, i.e. not currently connected) are skipped.
pub fn parse_usbipd_state(json: &str) -> Result<Vec<UsbipdDevice>, CoreError> {
    let doc: StateDoc = serde_json::from_str(json)
        .map_err(|e| CoreError::parse("usbipd state JSON", e.to_string()))?;
    Ok(doc
        .devices
        .into_iter()
        .filter_map(|d| {
            let busid = d.bus_id.filter(|b| !b.trim().is_empty())?;
            let (vid, pid) = d
                .instance_id
                .as_deref()
                .and_then(vid_pid_from_instance_id)
                .unwrap_or_default();
            let state = if d.client_ip_address.is_some() {
                UsbLinkState::Attached
            } else if d.persisted_guid.is_some() {
                UsbLinkState::Shared
            } else {
                UsbLinkState::NotShared
            };
            Some(UsbipdDevice {
                busid,
                vid,
                pid,
                description: d.description.unwrap_or_default(),
                state,
            })
        })
        .collect())
}

/// Human readable error text from a failed usbipd invocation: the `usbipd: error:`
/// lines if any, otherwise stderr (or stdout) trimmed.
pub fn usbipd_error_message(output: &CommandOutput) -> String {
    let all = format!("{}\n{}", output.stderr, output.stdout);
    let errors: Vec<&str> = all
        .lines()
        .filter_map(|l| {
            let l = l.trim();
            l.strip_prefix("usbipd: error:").map(str::trim)
        })
        .collect();
    if !errors.is_empty() {
        return errors.join("; ");
    }
    let s = output.stderr.trim();
    if s.is_empty() {
        output.stdout.trim().to_string()
    } else {
        s.to_string()
    }
}

/// Whether a usbipd failure is caused by missing administrator rights.
pub fn is_access_denied(output: &CommandOutput) -> bool {
    let all = format!("{}\n{}", output.stderr, output.stdout).to_ascii_lowercase();
    all.contains("access denied")
        || all.contains("administrator")
        || all.contains("elevat")
        || all.contains("0x80070005")
}

/// Whether usbipd reports the device is already bound/shared (treated as success).
pub fn is_already_shared(output: &CommandOutput) -> bool {
    let all = format!("{}\n{}", output.stderr, output.stdout).to_ascii_lowercase();
    all.contains("already shared") || all.contains("already bound")
}

/// Whether usbipd reports the device is already attached (treated as success).
pub fn is_already_attached(output: &CommandOutput) -> bool {
    let all = format!("{}\n{}", output.stderr, output.stdout).to_ascii_lowercase();
    all.contains("already attached")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elevated_bind_spec() {
        assert!(is_valid_busid("1-9"));
        assert!(is_valid_busid("2-1.3"));
        assert!(!is_valid_busid("1-9'; calc"));
        assert!(!is_valid_busid("x-1"));
        assert!(!is_valid_busid("1-"));
        let spec = bind_elevated_spec("1-9").unwrap();
        assert_eq!(spec.program, "powershell");
        let script = spec.args.last().unwrap();
        assert!(script.contains("'bind','--busid','1-9'"));
        assert!(script.contains("-Verb RunAs"));
        assert!(bind_elevated_spec("1-9;x").is_none());
    }

    const LIST: &str = include_str!("../tests/fixtures/usbipd_list_v4.txt");
    const STATE: &str = include_str!("../tests/fixtures/usbipd_state.json");

    #[test]
    fn parses_v4_list_fixture() {
        let devs = parse_usbipd_list(LIST);
        assert_eq!(devs.len(), 5, "{devs:#?}");
        assert_eq!(devs[0].busid, "1-3");
        assert_eq!(devs[0].vid, "046d");
        assert_eq!(devs[0].state, UsbLinkState::NotShared);
        assert_eq!(
            devs[0].description,
            "Logitech USB Input Device, USB Input Device"
        );
        assert_eq!(devs[1].state, UsbLinkState::Shared, "Shared (forced)");
        let apple = &devs[2];
        assert_eq!(apple.busid, "2-4");
        assert_eq!((apple.vid.as_str(), apple.pid.as_str()), ("05ac", "12a8"));
        assert_eq!(apple.state, UsbLinkState::Shared);
        assert!(apple.is_apple());
        assert!(apple
            .description
            .starts_with("Apple Mobile Device USB Composite Device"));
        assert_eq!(devs[4].vid, "05ac", "vid lowercased");
        assert_eq!(devs[4].state, UsbLinkState::Attached);
        // Persisted section is ignored.
        assert!(devs.iter().all(|d| !d.busid.contains('c')));
    }

    #[test]
    fn parses_legacy_and_headerless_rows() {
        let out = "BUSID  VID:PID    DEVICE              STATE\n\
                   2-4    05ac:12a8  Apple Mobile Device  Attached - Ubuntu\n\
                   2-5    05ac:12ab  Shared thing         Not shared\n";
        let devs = parse_usbipd_list(out);
        assert_eq!(devs.len(), 2);
        assert_eq!(devs[0].state, UsbLinkState::Attached);
        assert_eq!(devs[1].description, "Shared thing");
        assert_eq!(devs[1].state, UsbLinkState::NotShared);
    }

    #[test]
    fn empty_and_garbage_lists() {
        assert!(parse_usbipd_list("").is_empty());
        assert!(
            parse_usbipd_list("Connected:\nBUSID  VID:PID  DEVICE  STATE\n\nPersisted:\n")
                .is_empty()
        );
        assert!(parse_usbipd_list("usbipd: warning: something odd\n").is_empty());
    }

    #[test]
    fn parses_state_json_fixture() {
        let devs = parse_usbipd_state(STATE).unwrap();
        assert_eq!(devs.len(), 3, "persisted-only device skipped");
        assert_eq!(devs[0].state, UsbLinkState::NotShared);
        assert_eq!(devs[0].vid, "046d");
        assert_eq!(devs[1].busid, "2-4");
        assert_eq!(devs[1].state, UsbLinkState::Shared);
        assert_eq!(
            (devs[1].vid.as_str(), devs[1].pid.as_str()),
            ("05ac", "12a8")
        );
        assert_eq!(devs[2].state, UsbLinkState::Attached);
        assert!(parse_usbipd_state("not json").is_err());
        assert!(parse_usbipd_state("{}").unwrap().is_empty());
    }

    #[test]
    fn instance_id_parsing() {
        assert_eq!(
            vid_pid_from_instance_id(r"USB\VID_05AC&PID_12A8\0000"),
            Some(("05ac".into(), "12a8".into()))
        );
        assert_eq!(
            vid_pid_from_instance_id(r"USB\Vid_80ee&Pid_cafe\x")
                .unwrap()
                .0,
            "80ee"
        );
        assert_eq!(vid_pid_from_instance_id("garbage"), None);
        assert_eq!(vid_pid_from_instance_id("VID_ZZZZ&PID_0000"), None);
    }

    #[test]
    fn link_state_mapping() {
        assert_eq!(
            parse_link_state("Not shared"),
            Some(UsbLinkState::NotShared)
        );
        assert_eq!(
            parse_link_state("Shared (forced)"),
            Some(UsbLinkState::Shared)
        );
        assert_eq!(parse_link_state("Attached"), Some(UsbLinkState::Attached));
        assert_eq!(parse_link_state("???"), None);
    }

    #[test]
    fn specs() {
        assert_eq!(bind_spec("2-4").display(), "usbipd bind --busid 2-4");
        assert_eq!(
            attach_spec("2-4").display(),
            "usbipd attach --wsl --busid 2-4"
        );
        assert_eq!(detach_spec("2-4").display(), "usbipd detach --busid 2-4");
        assert_eq!(list_spec().display(), "usbipd list");
        assert_eq!(state_spec().display(), "usbipd state");
    }

    #[test]
    fn error_classification() {
        let denied = CommandOutput::failed(
            1,
            "usbipd: error: Access denied; this operation requires administrator privileges.",
        );
        assert!(is_access_denied(&denied));
        assert_eq!(
            usbipd_error_message(&denied),
            "Access denied; this operation requires administrator privileges."
        );
        let no_wsl = CommandOutput::failed(
            1,
            "usbipd: info: Using WSL distribution 'Ubuntu' to attach.\nusbipd: error: There is no WSL 2 distribution running.",
        );
        assert!(!is_access_denied(&no_wsl));
        assert_eq!(
            usbipd_error_message(&no_wsl),
            "There is no WSL 2 distribution running."
        );
        assert!(is_already_attached(&CommandOutput::failed(
            1,
            "usbipd: error: Device is already attached to a client."
        )));
        assert!(is_already_shared(&CommandOutput::failed(
            1,
            "usbipd: warning: Device is already shared."
        )));
        assert_eq!(
            usbipd_error_message(&CommandOutput::failed(3, " plain ")),
            "plain"
        );
    }
}
