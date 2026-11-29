//! Parsing of `security find-identity -v -p codesigning` output.

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;

use crate::SigningIdentity;

fn identity_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"^\s*\d+\)\s+([0-9A-Fa-f]{40})\s+"(.+)"(?:\s+\(.*\))?\s*$"#).ok()
    })
    .as_ref()
}

fn team_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\(([A-Z0-9]{10})\)\s*$").ok())
        .as_ref()
}

/// Extract the 10-character team id from a common name such as
/// `Apple Development: Jane Doe (TEAMID1234)`.
pub fn team_id_from_common_name(common_name: &str) -> Option<String> {
    team_re()?
        .captures(common_name)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

/// Parse `security find-identity -v -p codesigning` output.
///
/// Lines look like `  1) ABCDEF… "Apple Development: Jane Doe (TEAMID1234)"`;
/// summary lines (`1 valid identities found`) and policy headers are ignored.
/// Duplicate SHA-1 hashes (the same identity in several keychains) are dropped.
pub fn parse_find_identity(output: &str) -> Vec<SigningIdentity> {
    let Some(re) = identity_re() else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for line in output.lines() {
        let Some(caps) = re.captures(line) else {
            continue;
        };
        let (Some(sha1), Some(name)) = (caps.get(1), caps.get(2)) else {
            continue;
        };
        let sha1 = sha1.as_str().to_ascii_uppercase();
        if !seen.insert(sha1.clone()) {
            continue;
        }
        let common_name = name.as_str().to_string();
        out.push(SigningIdentity {
            team_id: team_id_from_common_name(&common_name),
            common_name,
            sha1: Some(sha1),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_line() {
        let out = "  1) ABCDEF0123456789ABCDEF0123456789ABCDEF01 \"Apple Development: Jane Doe (TEAMID1234)\"\n     1 valid identities found\n";
        let ids = parse_find_identity(out);
        assert_eq!(ids.len(), 1);
        assert_eq!(
            ids[0].common_name,
            "Apple Development: Jane Doe (TEAMID1234)"
        );
        assert_eq!(ids[0].team_id.as_deref(), Some("TEAMID1234"));
        assert_eq!(
            ids[0].sha1.as_deref(),
            Some("ABCDEF0123456789ABCDEF0123456789ABCDEF01")
        );
    }

    #[test]
    fn empty_output() {
        assert!(parse_find_identity("     0 valid identities found\n").is_empty());
    }
}
