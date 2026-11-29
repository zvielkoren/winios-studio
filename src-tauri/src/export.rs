//! Syslog export rendering (`.log` text in `idevicesyslog` style, or JSON).

use serde::{Deserialize, Serialize};
use winios_core::{LogLevel, SyslogEntry};

/// Export file format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExportFormat {
    /// One line per entry.
    Log,
    /// Pretty-printed JSON array of [`SyslogEntry`] (camelCase, same schema as the IPC).
    Json,
}

fn level_tag(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Debug => "Debug",
        LogLevel::Info => "Info",
        LogLevel::Notice => "Notice",
        LogLevel::Warning => "Warning",
        LogLevel::Error => "Error",
        LogLevel::Fault => "Fault",
    }
}

/// `2026-11-28T10:00:00.000Z iPhone Runner(sub)[412] <Notice>: message`
pub fn format_log_line(e: &SyslogEntry) -> String {
    let ts = e.timestamp.format("%Y-%m-%dT%H:%M:%S%.3fZ");
    let process = match &e.subsystem {
        Some(sub) => format!("{}({sub})", e.process),
        None => e.process.clone(),
    };
    let pid = e.pid.map(|p| format!("[{p}]")).unwrap_or_default();
    format!(
        "{ts} {} {process}{pid} <{}>: {}",
        e.device_name,
        level_tag(e.level),
        e.message
    )
}

/// Render `entries` in `format`.
pub fn render(entries: &[SyslogEntry], format: ExportFormat) -> serde_json::Result<Vec<u8>> {
    match format {
        ExportFormat::Json => serde_json::to_vec_pretty(entries),
        ExportFormat::Log => {
            let mut out = String::with_capacity(entries.len() * 96);
            for e in entries {
                out.push_str(&format_log_line(e));
                out.push('\n');
            }
            Ok(out.into_bytes())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn entry() -> SyslogEntry {
        SyslogEntry {
            seq: 1,
            timestamp: chrono::Utc
                .with_ymd_and_hms(2026, 11, 28, 10, 0, 0)
                .single()
                .unwrap(),
            device_name: "iPhone".into(),
            process: "Runner".into(),
            subsystem: Some("com.x".into()),
            pid: Some(412),
            level: LogLevel::Notice,
            message: "Peak (dB): -12.4".into(),
        }
    }

    #[test]
    fn log_lines_match_ui_format() {
        assert_eq!(
            format_log_line(&entry()),
            "2026-11-28T10:00:00.000Z iPhone Runner(com.x)[412] <Notice>: Peak (dB): -12.4"
        );
        let mut e = entry();
        e.subsystem = None;
        e.pid = None;
        e.level = LogLevel::Fault;
        assert!(format_log_line(&e).contains(" Runner <Fault>: "));
    }

    #[test]
    fn renders_both_formats() {
        let entries = vec![entry(), entry()];
        let text = String::from_utf8(render(&entries, ExportFormat::Log).unwrap()).unwrap();
        assert_eq!(text.lines().count(), 2);
        let json: serde_json::Value =
            serde_json::from_slice(&render(&entries, ExportFormat::Json).unwrap()).unwrap();
        assert_eq!(json[0]["deviceName"], "iPhone");
        assert_eq!(json.as_array().map(Vec::len), Some(2));
    }

    #[test]
    fn format_deserializes_from_ui_strings() {
        let f: ExportFormat = serde_json::from_str("\"json\"").unwrap();
        assert_eq!(f, ExportFormat::Json);
        let f: ExportFormat = serde_json::from_str("\"log\"").unwrap();
        assert_eq!(f, ExportFormat::Log);
    }
}
