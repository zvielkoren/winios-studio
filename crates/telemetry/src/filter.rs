//! User-facing syslog filters and their compiled form.

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use winios_core::{LogLevel, SyslogEntry};

use crate::{Result, TelemetryError};

/// Maximum compiled size of a user-supplied filter regex (guards against
/// pathological patterns such as huge counted repetitions).
pub const MAX_FILTER_REGEX_SIZE: usize = 1 << 20;

/// User-supplied syslog filter.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogFilter {
    /// Exact (case-insensitive) process name.
    pub process: Option<String>,
    /// Regex matched against the message.
    pub pattern: Option<String>,
    /// Minimum severity.
    pub min_level: Option<LogLevel>,
}

impl LogFilter {
    /// Compile regexes.
    ///
    /// The pattern is compiled case-insensitively with a size limit of
    /// [`MAX_FILTER_REGEX_SIZE`]; invalid or oversized patterns yield
    /// [`TelemetryError::InvalidRegex`]. Blank `process` / `pattern` values are
    /// treated as "no constraint".
    pub fn compile(&self) -> Result<CompiledFilter> {
        let process = self
            .process
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_string);
        let regex = match self.pattern.as_deref().filter(|p| !p.trim().is_empty()) {
            Some(p) => Some(
                RegexBuilder::new(p)
                    .case_insensitive(true)
                    .size_limit(MAX_FILTER_REGEX_SIZE)
                    .dfa_size_limit(MAX_FILTER_REGEX_SIZE * 2)
                    .build()
                    .map_err(|e| TelemetryError::InvalidRegex(e.to_string()))?,
            ),
            None => None,
        };
        Ok(CompiledFilter {
            filter: self.clone(),
            process,
            regex,
            min_level: self.min_level,
        })
    }

    /// Filter that only constrains the process name.
    pub fn for_process(process: impl Into<String>) -> Self {
        Self {
            process: Some(process.into()),
            ..Self::default()
        }
    }

    /// Whether this filter constrains the process name.
    pub fn has_process(&self) -> bool {
        self.process
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty())
    }
}

/// A filter with pre-compiled regexes.
///
/// [`CompiledFilter::matches`] never allocates.
#[derive(Debug, Clone)]
pub struct CompiledFilter {
    filter: LogFilter,
    process: Option<String>,
    regex: Option<Regex>,
    min_level: Option<LogLevel>,
}

impl CompiledFilter {
    /// Whether `entry` passes the filter.
    pub fn matches(&self, entry: &SyslogEntry) -> bool {
        if !self.matches_process(&entry.process) {
            return false;
        }
        if let Some(min) = self.min_level {
            if entry.level < min {
                return false;
            }
        }
        match &self.regex {
            Some(re) => re.is_match(&entry.message),
            None => true,
        }
    }

    /// Whether `process` satisfies the process constraint alone.
    pub fn matches_process(&self, process: &str) -> bool {
        match self.process.as_deref() {
            Some(p) => p.eq_ignore_ascii_case(process),
            None => true,
        }
    }

    /// A filter that accepts everything.
    pub fn match_all() -> Self {
        Self {
            filter: LogFilter::default(),
            process: None,
            regex: None,
            min_level: None,
        }
    }

    /// The source filter this was compiled from.
    pub fn filter(&self) -> &LogFilter {
        &self.filter
    }

    /// Whether the filter accepts every entry.
    pub fn is_match_all(&self) -> bool {
        self.process.is_none() && self.regex.is_none() && self.min_level.is_none()
    }

    /// Same filter restricted to its process constraint (pattern and level dropped).
    pub fn process_only(&self) -> Self {
        Self {
            filter: LogFilter {
                process: self.process.clone(),
                ..LogFilter::default()
            },
            process: self.process.clone(),
            regex: None,
            min_level: None,
        }
    }
}

impl Default for CompiledFilter {
    fn default() -> Self {
        Self::match_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn entry(process: &str, level: LogLevel, message: &str) -> SyslogEntry {
        SyslogEntry {
            seq: 1,
            timestamp: Utc::now(),
            device_name: "iPhone".into(),
            process: process.into(),
            subsystem: None,
            pid: Some(1),
            level,
            message: message.into(),
        }
    }

    #[test]
    fn empty_filter_matches_everything() {
        let f = LogFilter::default().compile().unwrap();
        assert!(f.is_match_all());
        assert!(f.matches(&entry("x", LogLevel::Debug, "")));
    }

    #[test]
    fn process_is_exact_and_case_insensitive() {
        let f = LogFilter::for_process("runner").compile().unwrap();
        assert!(f.matches(&entry("Runner", LogLevel::Info, "m")));
        assert!(!f.matches(&entry("RunnerHelper", LogLevel::Info, "m")));
        assert!(!f.matches(&entry("SpringBoard", LogLevel::Info, "m")));
    }

    #[test]
    fn min_level_uses_ordering() {
        let f = LogFilter {
            min_level: Some(LogLevel::Warning),
            ..LogFilter::default()
        }
        .compile()
        .unwrap();
        assert!(!f.matches(&entry("a", LogLevel::Notice, "m")));
        assert!(f.matches(&entry("a", LogLevel::Warning, "m")));
        assert!(f.matches(&entry("a", LogLevel::Fault, "m")));
    }

    #[test]
    fn pattern_is_case_insensitive_regex() {
        let f = LogFilter {
            pattern: Some(r"peak\s*\(db\)".into()),
            ..LogFilter::default()
        }
        .compile()
        .unwrap();
        assert!(f.matches(&entry("a", LogLevel::Notice, "Peak (dB): -1")));
        assert!(!f.matches(&entry("a", LogLevel::Notice, "RMS (dB): -1")));
    }

    #[test]
    fn combined_constraints() {
        let f = LogFilter {
            process: Some("Runner".into()),
            pattern: Some("error".into()),
            min_level: Some(LogLevel::Error),
        }
        .compile()
        .unwrap();
        assert!(f.matches(&entry("Runner", LogLevel::Error, "an ERROR")));
        assert!(!f.matches(&entry("Runner", LogLevel::Notice, "an ERROR")));
        assert!(!f.matches(&entry("Other", LogLevel::Error, "an ERROR")));
        let p = f.process_only();
        assert!(p.matches(&entry("Runner", LogLevel::Debug, "nothing")));
    }

    #[test]
    fn invalid_regex_is_reported() {
        let err = LogFilter {
            pattern: Some("(unclosed".into()),
            ..LogFilter::default()
        }
        .compile()
        .unwrap_err();
        assert!(matches!(err, TelemetryError::InvalidRegex(_)));
    }

    #[test]
    fn oversized_regex_is_rejected() {
        let err = LogFilter {
            pattern: Some(r"\w{1000}\w{1000}\w{1000}".into()),
            ..LogFilter::default()
        }
        .compile()
        .unwrap_err();
        assert!(matches!(err, TelemetryError::InvalidRegex(_)));
    }

    #[test]
    fn blank_values_are_ignored() {
        let f = LogFilter {
            process: Some("  ".into()),
            pattern: Some(String::new()),
            min_level: None,
        };
        assert!(!f.has_process());
        assert!(f.compile().unwrap().is_match_all());
    }

    #[test]
    fn serde_is_camel_case() {
        let f = LogFilter {
            process: None,
            pattern: None,
            min_level: Some(LogLevel::Error),
        };
        let json = serde_json::to_string(&f).unwrap();
        assert!(json.contains("\"minLevel\":\"error\""), "{json}");
    }
}
