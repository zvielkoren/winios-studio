//! `ExportOptions.plist` generation for `xcodebuild -exportArchive`.

use serde::{Deserialize, Serialize};

/// Export methods accepted by `xcodebuild -exportArchive` (legacy and Xcode 15.4+
/// names).
pub const KNOWN_EXPORT_METHODS: [&str; 10] = [
    "development",
    "ad-hoc",
    "app-store",
    "enterprise",
    "debugging",
    "release-testing",
    "app-store-connect",
    "validation",
    "developer-id",
    "package",
];

/// Whether `method` is a known export method.
pub fn is_known_export_method(method: &str) -> bool {
    KNOWN_EXPORT_METHODS.contains(&method)
}

/// Code signing style used during export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SigningStyle {
    /// Let Xcode pick / create profiles.
    #[default]
    Automatic,
    /// Use the profiles embedded in the archive.
    Manual,
}

/// Contents of an `ExportOptions.plist`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportOptions {
    /// development | ad-hoc | app-store | enterprise | ...
    pub method: String,
    pub team_id: Option<String>,
    pub signing_style: SigningStyle,
    pub strip_swift_symbols: bool,
    pub compile_bitcode: bool,
    /// App thinning variant (`<none>` disables thinning).
    pub thinning: String,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self::new("development")
    }
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

impl ExportOptions {
    /// Options for `method` with sensible defaults (automatic signing, no thinning).
    pub fn new(method: impl Into<String>) -> Self {
        Self {
            method: method.into(),
            team_id: None,
            signing_style: SigningStyle::Automatic,
            strip_swift_symbols: true,
            compile_bitcode: false,
            thinning: "<none>".into(),
        }
    }

    /// Set the team id.
    pub fn with_team_id(mut self, team_id: Option<String>) -> Self {
        self.team_id = team_id.filter(|t| !t.trim().is_empty());
        self
    }

    /// Render as an XML property list.
    pub fn to_plist_xml(&self) -> String {
        let mut s = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\">\n<dict>\n",
        );
        let mut string = |k: &str, v: &str| {
            s.push_str(&format!(
                "\t<key>{}</key>\n\t<string>{}</string>\n",
                xml_escape(k),
                xml_escape(v)
            ));
        };
        string("method", &self.method);
        string(
            "signingStyle",
            match self.signing_style {
                SigningStyle::Automatic => "automatic",
                SigningStyle::Manual => "manual",
            },
        );
        if let Some(team) = &self.team_id {
            string("teamID", team);
        }
        string("thinning", &self.thinning);
        let bool_tag = |b: bool| if b { "<true/>" } else { "<false/>" };
        s.push_str(&format!(
            "\t<key>compileBitcode</key>\n\t{}\n\t<key>stripSwiftSymbols</key>\n\t{}\n",
            bool_tag(self.compile_bitcode),
            bool_tag(self.strip_swift_symbols)
        ));
        s.push_str("</dict>\n</plist>\n");
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_valid_plist() {
        let xml = ExportOptions::new("ad-hoc")
            .with_team_id(Some("ABCDE12345".into()))
            .to_plist_xml();
        let value: plist::Value = plist::from_bytes(xml.as_bytes()).unwrap();
        let dict = value.as_dictionary().unwrap();
        assert_eq!(
            dict.get("method").and_then(|v| v.as_string()),
            Some("ad-hoc")
        );
        assert_eq!(
            dict.get("teamID").and_then(|v| v.as_string()),
            Some("ABCDE12345")
        );
        assert_eq!(
            dict.get("signingStyle").and_then(|v| v.as_string()),
            Some("automatic")
        );
        assert_eq!(
            dict.get("thinning").and_then(|v| v.as_string()),
            Some("<none>")
        );
        assert_eq!(
            dict.get("compileBitcode").and_then(|v| v.as_boolean()),
            Some(false)
        );
        assert_eq!(
            dict.get("stripSwiftSymbols").and_then(|v| v.as_boolean()),
            Some(true)
        );
    }

    #[test]
    fn omits_empty_team_and_escapes() {
        let mut o = ExportOptions::default().with_team_id(Some("  ".into()));
        assert!(o.team_id.is_none());
        o.method = "a&b<c>".into();
        o.signing_style = SigningStyle::Manual;
        let xml = o.to_plist_xml();
        assert!(!xml.contains("teamID"));
        assert!(xml.contains("<string>a&amp;b&lt;c&gt;</string>"));
        let value: plist::Value = plist::from_bytes(xml.as_bytes()).unwrap();
        let dict = value.as_dictionary().unwrap();
        assert_eq!(
            dict.get("method").and_then(|v| v.as_string()),
            Some("a&b<c>")
        );
        assert_eq!(
            dict.get("signingStyle").and_then(|v| v.as_string()),
            Some("manual")
        );
    }

    #[test]
    fn known_methods() {
        assert!(is_known_export_method("development"));
        assert!(is_known_export_method("app-store-connect"));
        assert!(!is_known_export_method("dev"));
    }
}
