//! Parsing of `docker stats --no-stream --format "{{json .}}"` samples.

use chrono::{DateTime, Utc};
use serde::Deserialize;
use winios_core::{CoreError, VmTelemetry};

/// Raw JSON object emitted by `docker stats --format "{{json .}}"`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct RawDockerStats {
    pub name: String,
    #[serde(rename = "ID")]
    pub id: String,
    #[serde(rename = "CPUPerc")]
    pub cpu_perc: String,
    pub mem_usage: String,
    pub mem_perc: String,
    #[serde(rename = "NetIO")]
    pub net_io: String,
    #[serde(rename = "BlockIO")]
    pub block_io: String,
    #[serde(rename = "PIDs")]
    pub pids: String,
}

fn is_placeholder(s: &str) -> bool {
    let t = s.trim();
    t.is_empty() || t == "--" || t.eq_ignore_ascii_case("n/a")
}

/// Parse a docker percentage such as `"12.34%"` (`"--"` → 0).
pub fn parse_percent(s: &str) -> Result<f64, CoreError> {
    if is_placeholder(s) {
        return Ok(0.0);
    }
    let t = s.trim().trim_end_matches('%').trim();
    t.parse::<f64>()
        .map_err(|e| CoreError::parse("docker stats percentage", format!("{s:?}: {e}")))
}

/// Parse a docker human-readable size (`"0B"`, `"1.2kB"`, `"3.1GiB"`, `"512 MiB"`)
/// into bytes. Decimal units (`kB`/`KB`/`MB`/`GB`/`TB`/`PB`) use powers of 1000,
/// binary units (`KiB`/`MiB`/`GiB`/`TiB`/`PiB`) powers of 1024. `"--"` → 0.
pub fn parse_size(s: &str) -> Result<u64, CoreError> {
    if is_placeholder(s) {
        return Ok(0);
    }
    let t = s.trim();
    let split = t
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(t.len());
    let (num, unit) = t.split_at(split);
    let value: f64 = num
        .parse()
        .map_err(|e| CoreError::parse("docker stats size", format!("{s:?}: {e}")))?;
    let multiplier: f64 = match unit.trim() {
        "" | "B" | "b" => 1.0,
        "kB" | "KB" | "kb" | "k" | "K" => 1e3,
        "MB" | "mB" | "M" => 1e6,
        "GB" | "gB" | "G" => 1e9,
        "TB" | "T" => 1e12,
        "PB" | "P" => 1e15,
        "KiB" | "kiB" => 1024.0,
        "MiB" => 1024.0 * 1024.0,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        "TiB" => 1024.0_f64.powi(4),
        "PiB" => 1024.0_f64.powi(5),
        other => {
            return Err(CoreError::parse(
                "docker stats size",
                format!("unknown unit {other:?} in {s:?}"),
            ))
        }
    };
    let bytes = (value * multiplier).round();
    if !bytes.is_finite() || bytes < 0.0 {
        return Err(CoreError::parse(
            "docker stats size",
            format!("{s:?} out of range"),
        ));
    }
    // Saturating float → int conversion is the documented behaviour of `as`.
    Ok(bytes as u64)
}

/// Parse a `"used / limit"` pair such as `"3.1GiB / 8GiB"`.
pub fn parse_size_pair(s: &str) -> Result<(u64, u64), CoreError> {
    if is_placeholder(s) {
        return Ok((0, 0));
    }
    let (a, b) = s
        .split_once('/')
        .ok_or_else(|| CoreError::parse("docker stats pair", format!("{s:?} has no '/'")))?;
    Ok((parse_size(a)?, parse_size(b)?))
}

/// Parse one `docker stats` JSON line into [`VmTelemetry`] stamped with `timestamp`.
///
/// Docker's `NetIO` column is `received / sent` from the container's view.
pub fn parse_stats(stdout: &str, timestamp: DateTime<Utc>) -> Result<VmTelemetry, CoreError> {
    let line = stdout
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with('{'))
        .ok_or_else(|| CoreError::parse("docker stats", "no JSON object in output"))?;
    let raw: RawDockerStats =
        serde_json::from_str(line).map_err(|e| CoreError::parse("docker stats", e.to_string()))?;
    let (mem_used_bytes, mem_limit_bytes) = parse_size_pair(&raw.mem_usage)?;
    let (net_rx_bytes, net_tx_bytes) = parse_size_pair(&raw.net_io)?;
    let pids = if is_placeholder(&raw.pids) {
        0
    } else {
        raw.pids
            .trim()
            .parse::<u32>()
            .map_err(|e| CoreError::parse("docker stats PIDs", format!("{:?}: {e}", raw.pids)))?
    };
    Ok(VmTelemetry {
        timestamp,
        cpu_percent: parse_percent(&raw.cpu_perc)?,
        mem_used_bytes,
        mem_limit_bytes,
        net_rx_bytes,
        net_tx_bytes,
        pids,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATS: &str = include_str!("../tests/fixtures/stats.json");
    const STOPPED: &str = include_str!("../tests/fixtures/stats_stopped.json");

    #[test]
    fn sizes() {
        let cases: [(&str, u64); 14] = [
            ("0B", 0),
            ("512B", 512),
            ("1.2kB", 1200),
            ("1.2KB", 1200),
            ("3MB", 3_000_000),
            ("2.5GB", 2_500_000_000),
            ("1TB", 1_000_000_000_000),
            ("1KiB", 1024),
            ("1.5MiB", 1_572_864),
            ("8GiB", 8 * 1024 * 1024 * 1024),
            ("3.1GiB", 3_328_599_654),
            ("1TiB", 1_099_511_627_776),
            (" 12 MiB ", 12 * 1024 * 1024),
            ("--", 0),
        ];
        for (input, want) in cases {
            assert_eq!(parse_size(input).unwrap(), want, "{input}");
        }
        assert!(parse_size("12XB").is_err());
        assert!(parse_size("abc").is_err());
    }

    #[test]
    fn percents_and_pairs() {
        assert!((parse_percent("12.34%").unwrap() - 12.34).abs() < 1e-9);
        assert_eq!(parse_percent("--").unwrap(), 0.0);
        assert!(parse_percent("x%").is_err());
        assert_eq!(parse_size_pair("1.2kB / 3MB").unwrap(), (1200, 3_000_000));
        assert!(parse_size_pair("12MB").is_err());
    }

    #[test]
    fn parses_fixture() {
        let ts = Utc::now();
        let t = parse_stats(STATS, ts).unwrap();
        assert_eq!(t.timestamp, ts);
        assert!((t.cpu_percent - 187.45).abs() < 1e-9);
        assert_eq!(t.mem_used_bytes, 3_328_599_654);
        assert_eq!(t.mem_limit_bytes, 8 * 1024 * 1024 * 1024);
        assert_eq!(t.net_rx_bytes, 1200);
        assert_eq!(t.net_tx_bytes, 3_000_000);
        assert_eq!(t.pids, 42);
    }

    #[test]
    fn parses_stopped_fixture_and_rejects_garbage() {
        let t = parse_stats(STOPPED, Utc::now()).unwrap();
        assert_eq!((t.cpu_percent, t.mem_used_bytes, t.pids), (0.0, 0, 0));
        assert!(parse_stats("", Utc::now()).is_err());
        assert!(parse_stats("{\"PIDs\":\"many\"}", Utc::now()).is_err());
    }
}
