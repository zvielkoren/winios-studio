//! `.mobileprovision` parsing and validation.
//!
//! A provisioning profile is a CMS / PKCS#7 `SignedData` blob whose
//! encapsulated content is an XML property list. Rather than pulling in an ASN.1
//! / OpenSSL stack we locate the embedded plist by its `<?xml` … `</plist>`
//! delimiters (the content is stored verbatim, unencrypted) and parse it with
//! the `plist` crate. The CMS signature itself is **not** verified — Apple's
//! tooling on the device does that at install time.

use chrono::{DateTime, Utc};
use plist::{Dictionary, Value};

use crate::{ProvisioningProfile, Result, SignError};

const XML_START: &[u8] = b"<?xml";
const PLIST_END: &[u8] = b"</plist>";

/// Locate the embedded XML plist inside a CMS-wrapped `.mobileprovision`.
///
/// Returns the slice from the first `<?xml` up to and including the first
/// `</plist>` that follows it.
pub fn extract_plist_bytes(data: &[u8]) -> Result<&[u8]> {
    let start = find(data, XML_START, 0).ok_or_else(|| {
        SignError::InvalidProfile("no embedded XML plist (`<?xml` not found)".into())
    })?;
    let end = find(data, PLIST_END, start).ok_or_else(|| {
        SignError::InvalidProfile("embedded plist is truncated (`</plist>` not found)".into())
    })?;
    Ok(&data[start..end + PLIST_END.len()])
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from >= haystack.len() || needle.is_empty() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

/// Parse the raw bytes of a `.mobileprovision` (CMS-wrapped or bare XML plist).
pub fn parse_profile_bytes(data: &[u8]) -> Result<ProvisioningProfile> {
    let xml = extract_plist_bytes(data)?;
    let value = Value::from_reader_xml(xml)
        .map_err(|e| SignError::InvalidProfile(format!("embedded plist is malformed: {e}")))?;
    let dict = value
        .as_dictionary()
        .ok_or_else(|| SignError::InvalidProfile("plist root is not a dictionary".into()))?;
    profile_from_dict(dict)
}

fn required_string(dict: &Dictionary, key: &str) -> Result<String> {
    dict.get(key)
        .and_then(Value::as_string)
        .map(str::to_string)
        .ok_or_else(|| SignError::InvalidProfile(format!("missing string key `{key}`")))
}

fn profile_from_dict(dict: &Dictionary) -> Result<ProvisioningProfile> {
    let name = required_string(dict, "Name")?;
    let uuid = required_string(dict, "UUID")?;

    let team_id = dict
        .get("TeamIdentifier")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_string)
        .map(str::to_string)
        .ok_or_else(|| SignError::InvalidProfile("missing `TeamIdentifier[0]`".into()))?;

    let entitlements = dict
        .get("Entitlements")
        .and_then(Value::as_dictionary)
        .ok_or_else(|| SignError::InvalidProfile("missing `Entitlements` dictionary".into()))?;

    let app_id = entitlements
        .get("application-identifier")
        .or_else(|| entitlements.get("com.apple.application-identifier"))
        .and_then(Value::as_string)
        .map(str::to_string)
        .ok_or_else(|| {
            SignError::InvalidProfile("missing `Entitlements.application-identifier`".into())
        })?;

    let get_task_allow = entitlements
        .get("get-task-allow")
        .and_then(Value::as_boolean)
        .unwrap_or(false);

    let expiration: DateTime<Utc> = dict
        .get("ExpirationDate")
        .and_then(Value::as_date)
        .map(|d| DateTime::<Utc>::from(std::time::SystemTime::from(d)))
        .ok_or_else(|| SignError::InvalidProfile("missing `ExpirationDate`".into()))?;

    let provisioned_devices = match dict.get("ProvisionedDevices") {
        None => Vec::new(),
        Some(v) => v
            .as_array()
            .ok_or_else(|| {
                SignError::InvalidProfile("`ProvisionedDevices` is not an array".into())
            })?
            .iter()
            .filter_map(Value::as_string)
            .map(str::to_string)
            .collect(),
    };

    Ok(ProvisioningProfile {
        name,
        uuid,
        team_id,
        app_id,
        expiration,
        provisioned_devices,
        get_task_allow,
    })
}

/// Strip the `TEAMID.` / `PREFIX.` component from an `application-identifier`.
pub fn app_id_bundle_pattern(app_id: &str) -> &str {
    match app_id.split_once('.') {
        Some((_, rest)) => rest,
        None => app_id,
    }
}

/// Whether `bundle_id` is covered by the profile's `application-identifier`.
///
/// Supports explicit ids (`TEAMID.com.example.app`), suffix wildcards
/// (`TEAMID.com.example.*`, which requires at least one further component) and
/// the full wildcard (`TEAMID.*`). Comparison is case-sensitive, like Apple's.
pub fn app_id_matches(app_id: &str, bundle_id: &str) -> bool {
    if bundle_id.is_empty() {
        return false;
    }
    let pattern = app_id_bundle_pattern(app_id);
    if pattern == "*" {
        return true;
    }
    match pattern.strip_suffix('*') {
        // `com.example.*` → bundle must start with `com.example.` and have a non-empty remainder.
        Some(prefix) => bundle_id.len() > prefix.len() && bundle_id.starts_with(prefix),
        None => pattern == bundle_id,
    }
}

/// Validate that `profile` can sign `bundle_id` for `device_udid` at `now`.
///
/// * fails with [`SignError::ProfileExpired`] when `now >= expiration`;
/// * fails with [`SignError::BundleIdMismatch`] when the app id does not cover `bundle_id`;
/// * fails with [`SignError::DeviceNotProvisioned`] when `device_udid` is given, the
///   profile carries a device list, and the UDID is not in it (case-insensitive).
///   Profiles without `ProvisionedDevices` (App Store / enterprise) accept any device.
pub fn validate_for(
    profile: &ProvisioningProfile,
    bundle_id: &str,
    device_udid: Option<&str>,
    now: DateTime<Utc>,
) -> Result<()> {
    if now >= profile.expiration {
        return Err(SignError::ProfileExpired(profile.expiration));
    }
    if !app_id_matches(&profile.app_id, bundle_id) {
        return Err(SignError::BundleIdMismatch {
            bundle_id: bundle_id.to_string(),
            app_id: profile.app_id.clone(),
        });
    }
    if let Some(udid) = device_udid {
        if !profile.provisioned_devices.is_empty()
            && !profile
                .provisioned_devices
                .iter()
                .any(|d| d.eq_ignore_ascii_case(udid))
        {
            return Err(SignError::DeviceNotProvisioned(udid.to_string()));
        }
    }
    Ok(())
}

impl ProvisioningProfile {
    /// Method form of [`validate_for`].
    pub fn validate_for(
        &self,
        bundle_id: &str,
        device_udid: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        validate_for(self, bundle_id, device_udid, now)
    }

    /// Whether the profile has expired at `now`.
    pub fn is_expired_at(&self, now: DateTime<Utc>) -> bool {
        now >= self.expiration
    }

    /// Whether the app id is a wildcard (`*` suffix).
    pub fn is_wildcard(&self) -> bool {
        self.app_id.ends_with('*')
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_matching() {
        assert!(app_id_matches("TEAMID1234.*", "com.anything.app"));
        assert!(app_id_matches(
            "TEAMID1234.com.example.*",
            "com.example.app"
        ));
        assert!(app_id_matches(
            "TEAMID1234.com.example.*",
            "com.example.app.widget"
        ));
        assert!(!app_id_matches("TEAMID1234.com.example.*", "com.example"));
        assert!(!app_id_matches(
            "TEAMID1234.com.example.*",
            "com.examplex.app"
        ));
        assert!(!app_id_matches(
            "TEAMID1234.com.example.*",
            "org.example.app"
        ));
        assert!(app_id_matches(
            "TEAMID1234.com.example.app",
            "com.example.app"
        ));
        assert!(!app_id_matches(
            "TEAMID1234.com.example.app",
            "com.example.App"
        ));
        assert!(!app_id_matches(
            "TEAMID1234.com.example.app",
            "com.example.app2"
        ));
        assert!(!app_id_matches("TEAMID1234.*", ""));
    }

    #[test]
    fn extract_rejects_missing_markers() {
        assert!(extract_plist_bytes(b"junk only").is_err());
        assert!(extract_plist_bytes(b"\x30\x82<?xml version=\"1.0\"?><plist>").is_err());
    }
}
