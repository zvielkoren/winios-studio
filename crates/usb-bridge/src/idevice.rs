//! Pure parsers for libimobiledevice tool output (`idevice_id`, `ideviceinfo`,
//! `ideviceinstaller`, `idevicepair`, `idevicedebug`).

use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use winios_core::{CoreError, DeviceInfo};

use crate::InstalledApp;

/// `idevice_id`.
pub const IDEVICE_ID: &str = "idevice_id";
/// `ideviceinfo`.
pub const IDEVICEINFO: &str = "ideviceinfo";
/// `ideviceinstaller`.
pub const IDEVICEINSTALLER: &str = "ideviceinstaller";
/// `idevicepair`.
pub const IDEVICEPAIR: &str = "idevicepair";
/// `idevicedebug`.
pub const IDEVICEDEBUG: &str = "idevicedebug";

/// Timeout for quick device queries.
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(30);
/// Timeout for `ideviceinstaller -l` / `-U`.
pub const APP_OP_TIMEOUT: Duration = Duration::from_secs(180);

fn udid_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    crate::cached_regex(
        &RE,
        r"^(?:[0-9A-Fa-f]{8}-[0-9A-Fa-f]{16}|[0-9A-Fa-f]{40}|[0-9A-Fa-f]{24,25})$",
    )
}

/// Whether `s` looks like an iOS UDID (40-hex legacy or `XXXXXXXX-XXXXXXXXXXXXXXXX`).
pub fn is_udid(s: &str) -> bool {
    udid_re().is_some_and(|re| re.is_match(s))
}

/// Parse `idevice_id -l` output into UDIDs (deduplicated, order preserved).
/// Lines such as `ERROR: Unable to retrieve device list!` are ignored; newer
/// versions may append ` (USB)` / ` (Network)` which is stripped.
pub fn parse_idevice_id_list(output: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in output.lines() {
        let Some(token) = line.split_whitespace().next() else {
            continue;
        };
        if is_udid(token) && !out.iter().any(|u| u == token) {
            out.push(token.to_string());
        }
    }
    out
}

/// Whether `idevice_id -l` failed only because no device / usbmuxd is available.
pub fn is_empty_device_list_error(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    t.contains("unable to retrieve device list") || t.contains("no device found")
}

/// Parse `ideviceinfo` `Key: value` output. Only top-level (non-indented) keys are
/// read; nested dictionaries are skipped. `udid` is used when `UniqueDeviceID` is
/// absent (e.g. simple-mode output).
pub fn parse_ideviceinfo(udid: &str, output: &str) -> Result<DeviceInfo, CoreError> {
    let mut info = DeviceInfo {
        udid: udid.to_string(),
        ..DeviceInfo::default()
    };
    let mut keys = 0usize;
    for line in output.lines() {
        if line.starts_with([' ', '\t']) {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() || key.contains(' ') || key.eq_ignore_ascii_case("error") {
            continue;
        }
        keys += 1;
        let value = value.trim().to_string();
        match key {
            "UniqueDeviceID" if !value.is_empty() => info.udid = value,
            "DeviceName" => info.name = value,
            "ProductType" => info.product_type = value,
            "ProductVersion" => info.product_version = value,
            "BuildVersion" => info.build_version = value,
            "DeviceClass" => info.device_class = value,
            "SerialNumber" if !value.is_empty() => info.serial_number = Some(value),
            _ => {}
        }
    }
    if keys == 0 {
        let detail = output.trim();
        return Err(CoreError::parse(
            "ideviceinfo output",
            if detail.is_empty() {
                "empty output".to_string()
            } else {
                detail.chars().take(300).collect()
            },
        ));
    }
    Ok(info)
}

/// Device-level failure recognised in libimobiledevice output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockdownError {
    /// Lockdown/pairing failure: untrusted host, pending trust dialog, passcode…
    NotPaired,
    /// The device disappeared or the UDID is unknown.
    NoDevice,
}

/// Classify common libimobiledevice error text (`Could not connect to lockdownd`,
/// pairing errors, `No device found`).
pub fn classify_lockdown_error(text: &str) -> Option<LockdownError> {
    let t = text.to_ascii_lowercase();
    if t.contains("no device found")
        || t.contains("device not found")
        || (t.contains("device") && t.contains("not found!"))
        || t.contains("muxer error")
    {
        return Some(LockdownError::NoDevice);
    }
    if t.contains("lockdownd")
        || t.contains("invalid hostid")
        || t.contains("not paired")
        || t.contains("pairing dialog")
        || t.contains("user denied pairing")
        || t.contains("password protected")
        || t.contains("trust dialog")
        || t.contains("pairing")
    {
        return Some(LockdownError::NotPaired);
    }
    None
}

/// Pairing state from `idevicepair validate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PairStatus {
    /// Host and device are paired and the record validated.
    Paired,
    /// No (valid) pairing record exists.
    NotPaired,
    /// The "Trust This Computer?" dialog is showing on the device.
    TrustPending,
    /// The user tapped "Don't Trust".
    TrustDenied,
    /// The device is locked with a passcode; unlock it first.
    PasscodeRequired,
}

impl PairStatus {
    /// Whether the device is usable.
    pub fn is_paired(self) -> bool {
        self == Self::Paired
    }
}

/// Classify `idevicepair validate` output. `None` = unrecognised failure.
pub fn parse_pair_validate(success: bool, text: &str) -> Option<PairStatus> {
    let t = text.to_ascii_lowercase();
    if t.contains("success") && t.contains("validated pairing") {
        return Some(PairStatus::Paired);
    }
    if t.contains("passcode") || t.contains("password protected") {
        return Some(PairStatus::PasscodeRequired);
    }
    if t.contains("denied") {
        return Some(PairStatus::TrustDenied);
    }
    if t.contains("trust dialog") || t.contains("pairing dialog") {
        return Some(PairStatus::TrustPending);
    }
    if t.contains("not paired") || t.contains("invalid hostid") || t.contains("no pairing record") {
        return Some(PairStatus::NotPaired);
    }
    if success {
        return Some(PairStatus::Paired);
    }
    None
}

/// One interpreted line of `ideviceinstaller` output.
#[derive(Debug, Clone, PartialEq)]
pub enum InstallerLine {
    /// `Install: <Status> (<n>%)`.
    Progress {
        /// Raw status, e.g. `VerifyingApplication`.
        status: String,
        /// Percentage if reported.
        percent: Option<f32>,
    },
    /// `Install: Complete` / `Uninstall: Complete` / `Complete`.
    Complete,
    /// `ERROR: …` (message without the prefix).
    Error(String),
    /// Any other non-empty informational line (`Copying …`, `Installing '…'`, warnings).
    Info(String),
}

fn progress_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    crate::cached_regex(
        &RE,
        r"^(?:Install|Uninstall|Upgrade|Archive|Restore|Remove)\s*:\s*(?P<status>[A-Za-z][A-Za-z0-9_]*)\s*(?:\((?P<pct>\d+(?:\.\d+)?)%\))?",
    )
}

/// Parse one `ideviceinstaller` line. Empty lines → `None`.
pub fn parse_installer_line(line: &str) -> Option<InstallerLine> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    if line.eq_ignore_ascii_case("complete") || line.eq_ignore_ascii_case("done") {
        return Some(InstallerLine::Complete);
    }
    if let Some(rest) = line
        .strip_prefix("ERROR:")
        .or_else(|| line.strip_prefix("Error:"))
    {
        return Some(InstallerLine::Error(rest.trim().to_string()));
    }
    if let Some(c) = progress_re().and_then(|re| re.captures(line)) {
        let status = c["status"].to_string();
        if status.eq_ignore_ascii_case("complete") {
            return Some(InstallerLine::Complete);
        }
        let percent = c.name("pct").and_then(|m| m.as_str().parse::<f32>().ok());
        return Some(InstallerLine::Progress { status, percent });
    }
    Some(InstallerLine::Info(line.to_string()))
}

/// `CreatingStagingDirectory` → `Creating staging directory`.
pub fn humanize_status(status: &str) -> String {
    let chars: Vec<char> = status.chars().collect();
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 && c.is_uppercase() {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
            if prev.is_lowercase() || prev.is_ascii_digit() || (prev.is_uppercase() && next_lower) {
                words.push(std::mem::take(&mut cur));
            }
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
        .iter()
        .enumerate()
        .map(|(i, w)| {
            if i == 0 || !w.chars().any(char::is_lowercase) {
                w.clone()
            } else {
                w.to_lowercase()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Split one CSV record honouring double quotes (`""` escapes a quote).
pub fn split_csv_record(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if in_quotes && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                fields.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    fields.push(cur.trim().to_string());
    fields
}

/// Parse `ideviceinstaller -l` CSV output
/// (`CFBundleIdentifier, CFBundleShortVersionString, CFBundleDisplayName`).
/// Column order is taken from the header when present; `CFBundleVersion` /
/// `CFBundleName` are accepted as fallbacks.
pub fn parse_app_list(output: &str) -> Vec<InstalledApp> {
    let (mut id_col, mut ver_col, mut name_col) = (0usize, 1usize, 2usize);
    let mut apps = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty()
            || line.starts_with("Total:")
            || line.starts_with("ERROR")
            || line.starts_with("WARNING")
        {
            continue;
        }
        let fields = split_csv_record(line);
        if fields
            .first()
            .is_some_and(|f| f.eq_ignore_ascii_case("CFBundleIdentifier"))
        {
            let find = |names: &[&str]| {
                names
                    .iter()
                    .find_map(|n| fields.iter().position(|f| f == n))
            };
            id_col = find(&["CFBundleIdentifier"]).unwrap_or(0);
            ver_col = find(&["CFBundleShortVersionString", "CFBundleVersion"]).unwrap_or(1);
            name_col = find(&["CFBundleDisplayName", "CFBundleName"]).unwrap_or(2);
            continue;
        }
        let get = |i: usize| fields.get(i).cloned().unwrap_or_default();
        let bundle_id = get(id_col);
        if bundle_id.is_empty() || bundle_id.contains(' ') {
            continue;
        }
        apps.push(InstalledApp {
            bundle_id,
            name: get(name_col),
            version: get(ver_col),
        });
    }
    apps
}

/// Hint appended to launch failures caused by missing developer services.
pub const IOS17_LAUNCH_HINT: &str =
    "launching apps needs the debugserver service: on iOS ≤ 16 mount the \
Developer Disk Image (ideviceimagemounter) and enable Developer Mode; on iOS 17+ Apple replaced \
it with a CoreDevice/RemoteXPC tunnel that libimobiledevice's idevicedebug does not support yet — \
use a tunnel-capable tool (e.g. pymobiledevice3 / go-ios) or launch the app manually";

/// Inspect one `idevicedebug` output line for a launch failure.
pub fn classify_launch_line(line: &str) -> Option<String> {
    let l = line.trim();
    let t = l.to_ascii_lowercase();
    if t.contains("debugserver") && (t.contains("could not") || t.contains("failed")) {
        return Some(format!("{l} — {IOS17_LAUNCH_HINT}"));
    }
    if t.contains("developer disk image") || t.contains("developer mode") {
        return Some(format!("{l} — {IOS17_LAUNCH_HINT}"));
    }
    if t.contains("could not determine container path")
        || t.contains("could not find app")
        || t.contains("not installed")
    {
        return Some(format!("{l} (is the app installed?)"));
    }
    if t.starts_with("error") || t.starts_with("could not") {
        return Some(l.to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFO: &str = include_str!("../tests/fixtures/ideviceinfo_iphone.txt");
    const NOT_PAIRED: &str = include_str!("../tests/fixtures/ideviceinfo_not_paired.txt");
    const INSTALL: &str = include_str!("../tests/fixtures/ideviceinstaller_install.txt");
    const INSTALL_ERR: &str = include_str!("../tests/fixtures/ideviceinstaller_install_error.txt");
    const LIST: &str = include_str!("../tests/fixtures/ideviceinstaller_list.txt");

    #[test]
    fn udid_list() {
        let out = "00008110-001A2B3C0E12801E\n0123456789abcdef0123456789abcdef01234567 (USB)\n\
                   00008110-001A2B3C0E12801E\nERROR: Unable to retrieve device list!\n\n";
        assert_eq!(
            parse_idevice_id_list(out),
            vec![
                "00008110-001A2B3C0E12801E".to_string(),
                "0123456789abcdef0123456789abcdef01234567".to_string()
            ]
        );
        assert!(parse_idevice_id_list("").is_empty());
        assert!(is_empty_device_list_error(
            "ERROR: Unable to retrieve device list!"
        ));
        assert!(!is_udid("hello"));
    }

    #[test]
    fn ideviceinfo_fixture() {
        let info = parse_ideviceinfo("fallback", INFO).unwrap();
        assert_eq!(info.udid, "00008110-001A2B3C0E12801E");
        assert_eq!(info.name, "Zvi's iPhone");
        assert_eq!(info.product_type, "iPhone15,2");
        assert_eq!(info.product_version, "17.5.1");
        assert_eq!(info.build_version, "21F90");
        assert_eq!(info.device_class, "iPhone");
        assert_eq!(info.serial_number.as_deref(), Some("F2LXK0ABCD12"));
    }

    #[test]
    fn ideviceinfo_errors() {
        assert!(parse_ideviceinfo("x", "").is_err());
        assert!(parse_ideviceinfo("x", NOT_PAIRED).is_err());
        let simple = parse_ideviceinfo("abc", "ProductType: iPhone12,1\nDeviceName: X\n").unwrap();
        assert_eq!(simple.udid, "abc");
        assert_eq!(simple.serial_number, None);
    }

    #[test]
    fn lockdown_classification() {
        use LockdownError::*;
        let cases = [
            (NOT_PAIRED, Some(NotPaired)),
            (
                "ERROR: Could not connect to lockdownd: Pairing dialog response pending (-19)",
                Some(NotPaired),
            ),
            (
                "ERROR: Could not connect to lockdownd: Password protected (-17)",
                Some(NotPaired),
            ),
            (
                "ERROR: Could not connect to lockdownd: User denied pairing (-18)",
                Some(NotPaired),
            ),
            ("Could not connect to lockdownd. Exiting.", Some(NotPaired)),
            (
                "ERROR: Could not connect to lockdownd: Muxer error (-8)",
                Some(NoDevice),
            ),
            (
                "No device found with udid 0000, is it plugged in?",
                Some(NoDevice),
            ),
            ("ERROR: Device 0000 not found!", Some(NoDevice)),
            ("Install: Complete", None),
        ];
        for (text, expected) in cases {
            assert_eq!(classify_lockdown_error(text), expected, "{text}");
        }
    }

    #[test]
    fn pair_validate() {
        use PairStatus::*;
        assert_eq!(
            parse_pair_validate(true, "SUCCESS: Validated pairing with device 0000"),
            Some(Paired)
        );
        assert_eq!(
            parse_pair_validate(false, "ERROR: Device 0000 is not paired with this host"),
            Some(NotPaired)
        );
        assert_eq!(
            parse_pair_validate(false, "ERROR: Please accept the trust dialog on the screen of device 0000, then attempt to pair again."),
            Some(TrustPending)
        );
        assert_eq!(
            parse_pair_validate(
                false,
                "ERROR: Device 0000 said that the user denied the trust dialog."
            ),
            Some(TrustDenied)
        );
        assert_eq!(
            parse_pair_validate(false, "ERROR: Could not validate with device 0000 because a passcode is set. Please enter the passcode on the device and retry."),
            Some(PasscodeRequired)
        );
        assert_eq!(parse_pair_validate(false, "weird"), None);
        assert!(Paired.is_paired());
    }

    #[test]
    fn installer_progress_fixture() {
        let lines: Vec<_> = INSTALL.lines().filter_map(parse_installer_line).collect();
        assert!(matches!(lines[0], InstallerLine::Info(ref s) if s.starts_with("WARNING")));
        assert_eq!(
            lines[3],
            InstallerLine::Progress {
                status: "CreatingStagingDirectory".into(),
                percent: Some(5.0)
            }
        );
        assert_eq!(lines.last(), Some(&InstallerLine::Complete));
        let percents: Vec<f32> = lines
            .iter()
            .filter_map(|l| match l {
                InstallerLine::Progress { percent, .. } => *percent,
                _ => None,
            })
            .collect();
        assert_eq!(percents.len(), 12);
        assert!(percents.windows(2).all(|w| w[0] <= w[1]));
    }

    #[test]
    fn installer_error_fixture() {
        let err = INSTALL_ERR
            .lines()
            .filter_map(parse_installer_line)
            .find_map(|l| match l {
                InstallerLine::Error(e) => Some(e),
                _ => None,
            })
            .unwrap();
        assert!(err.starts_with("Install failed. Got error \"ApplicationVerificationFailed\""));
        assert_eq!(
            parse_installer_line("Complete"),
            Some(InstallerLine::Complete)
        );
        assert_eq!(
            parse_installer_line("Uninstall: Complete"),
            Some(InstallerLine::Complete)
        );
        assert_eq!(
            parse_installer_line("Uninstall: RemovingApplication (50%)"),
            Some(InstallerLine::Progress {
                status: "RemovingApplication".into(),
                percent: Some(50.0)
            })
        );
        assert_eq!(parse_installer_line("   "), None);
    }

    #[test]
    fn humanize() {
        assert_eq!(
            humanize_status("CreatingStagingDirectory"),
            "Creating staging directory"
        );
        assert_eq!(
            humanize_status("VerifyingApplication"),
            "Verifying application"
        );
        assert_eq!(humanize_status("Complete"), "Complete");
        assert_eq!(humanize_status("IPAExtract"), "IPA extract");
    }

    #[test]
    fn csv_and_app_list() {
        assert_eq!(
            split_csv_record(r#"a, "b, c", "d ""q""""#),
            vec!["a", "b, c", r#"d "q""#]
        );
        let apps = parse_app_list(LIST);
        assert_eq!(apps.len(), 4);
        assert_eq!(
            apps[0],
            InstalledApp {
                bundle_id: "com.example.runner".into(),
                name: "Runner".into(),
                version: "1.4.2".into()
            }
        );
        assert_eq!(apps[3].name, "Acme, Tools & More");

        // Legacy header with CFBundleVersion and swapped columns.
        let legacy = "CFBundleIdentifier, CFBundleDisplayName, CFBundleVersion\ncom.a.b, \"App\", \"42\"\nTotal: 1 apps\n";
        let apps = parse_app_list(legacy);
        assert_eq!(
            apps,
            vec![InstalledApp {
                bundle_id: "com.a.b".into(),
                name: "App".into(),
                version: "42".into()
            }]
        );
        assert!(parse_app_list("").is_empty());
    }

    #[test]
    fn launch_classification() {
        assert!(
            classify_launch_line("Could not start com.apple.debugserver!")
                .unwrap()
                .contains("iOS 17+")
        );
        assert!(classify_launch_line(
            "Could not determine container path for bundle identifier com.x."
        )
        .unwrap()
        .contains("installed"));
        assert!(classify_launch_line("ERROR: something").is_some());
        assert_eq!(classify_launch_line("Hello from app"), None);
    }
}
