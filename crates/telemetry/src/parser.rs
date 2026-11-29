//! Pure parsing of raw `idevicesyslog` lines into [`SyslogEntry`] values.
//!
//! Supported header shape (as printed by `idevicesyslog --no-colors`):
//!
//! ```text
//! Nov 28 22:51:01 Zvis-iPhone Runner(Flutter)[412] <Notice>: Peak (dB): -12.4
//! Nov  3 09:04:17.123456 Zvis-iPhone SpringBoard[58] <Error>: something failed
//! Nov 28 22:51:01 Zvis-iPhone kernel <Notice>: no pid on this one
//! ```

use std::borrow::Cow;

use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use once_cell::sync::Lazy;
use regex::Regex;
use winios_core::{LogLevel, SyslogEntry};

/// Header regex, compiled once.
///
/// Groups: `mon`, `day`, `h`, `m`, `s`, optional `frac`, `dev`, `proc`, optional
/// `sub`, optional `pid`, `lvl`, `msg`.
static HEADER_RE: Lazy<Option<Regex>> = Lazy::new(|| {
    crate::compile_static(
        r"(?x)
        ^(?P<mon>[A-Z][a-z]{2})\s+(?P<day>\d{1,2})\s+
        (?P<h>\d{2}):(?P<m>\d{2}):(?P<s>\d{2})(?:\.(?P<frac>\d{1,9}))?\s+
        (?P<dev>\S+)\s+
        (?P<proc>[^\s\[(<][^\[(<]*?)
        (?:\((?P<sub>[^)]*)\))?
        (?:\[(?P<pid>\d+)\])?
        \s*<(?P<lvl>[A-Za-z]+)>:[\x20\t]?
        (?P<msg>.*)$",
    )
});

/// ANSI CSI / OSC / single-character escape sequences.
static ANSI_RE: Lazy<Option<Regex>> = Lazy::new(|| {
    crate::compile_static(
        r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\-_]",
    )
});

/// Force the lazily compiled regexes (useful before latency-sensitive work).
pub(crate) fn warm_up() {
    Lazy::force(&HEADER_RE);
    Lazy::force(&ANSI_RE);
}

/// Remove ANSI escape sequences (colours, cursor movement). Borrows when the
/// input contains no escape character, so the common path does not allocate.
pub fn strip_ansi(input: &str) -> Cow<'_, str> {
    match ANSI_RE.as_ref() {
        Some(re) if input.as_bytes().contains(&0x1b) => re.replace_all(input, ""),
        _ => Cow::Borrowed(input),
    }
}

/// Parse one raw `idevicesyslog` line. Returns `None` for unparseable lines.
/// `seq` is left at 0; the streamer assigns it.
///
/// `idevicesyslog` prints no year: the current UTC year is assumed, falling back
/// to the previous year when that would put the entry more than one day in the
/// future (logs read across New Year). Device-local time is treated as UTC.
pub fn parse_syslog_line(line: &str) -> Option<SyslogEntry> {
    parse_syslog_line_at(line, Utc::now())
}

/// Like [`parse_syslog_line`] but resolves the missing year relative to `now`
/// (deterministic; used by tests and replay tooling).
pub fn parse_syslog_line_at(line: &str, now: DateTime<Utc>) -> Option<SyslogEntry> {
    let cleaned = strip_ansi(line);
    let text = cleaned.trim_end_matches(['\r', '\n']);
    let caps = HEADER_RE.as_ref()?.captures(text)?;

    let month = month_number(caps.name("mon")?.as_str())?;
    let day: u32 = caps.name("day")?.as_str().parse().ok()?;
    let hour: u32 = caps.name("h")?.as_str().parse().ok()?;
    let minute: u32 = caps.name("m")?.as_str().parse().ok()?;
    let second: u32 = caps.name("s")?.as_str().parse().ok()?;
    let nanos = caps
        .name("frac")
        .map_or(Some(0), |f| frac_to_nanos(f.as_str()))?;
    let timestamp = resolve_timestamp(now, month, day, hour, minute, second, nanos)?;

    let process = caps.name("proc")?.as_str().trim_end();
    if process.is_empty() {
        return None;
    }
    let subsystem = caps
        .name("sub")
        .map(|s| s.as_str().trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let pid = match caps.name("pid") {
        Some(p) => Some(p.as_str().parse::<u32>().ok()?),
        None => None,
    };
    let level = caps
        .name("lvl")
        .and_then(|l| LogLevel::from_tag(l.as_str()))
        .unwrap_or(LogLevel::Notice);
    let message = caps.name("msg").map_or("", |m| m.as_str()).trim_end();

    Some(SyslogEntry {
        seq: 0,
        timestamp,
        device_name: caps.name("dev")?.as_str().to_string(),
        process: process.to_string(),
        subsystem,
        pid,
        level,
        message: message.to_string(),
    })
}

/// Connection markers printed by `idevicesyslog` itself (not device log lines).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Marker {
    Connected,
    Disconnected,
}

/// Recognise `[connected:UDID]` / `[disconnected]` style status lines.
pub(crate) fn parse_marker(line: &str) -> Option<Marker> {
    let t = line.trim();
    let inner = t.strip_prefix('[')?.strip_suffix(']')?;
    let word = inner.split(':').next().unwrap_or(inner).trim();
    if word.eq_ignore_ascii_case("connected") {
        Some(Marker::Connected)
    } else if word.eq_ignore_ascii_case("disconnected") {
        Some(Marker::Disconnected)
    } else {
        None
    }
}

fn month_number(mon: &str) -> Option<u32> {
    Some(match mon {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    })
}

/// `"123456"` (microseconds) → nanoseconds, right-padding to 9 digits.
fn frac_to_nanos(frac: &str) -> Option<u32> {
    let digits = frac.len().min(9);
    let value: u32 = frac.get(..digits)?.parse().ok()?;
    let scale = 10u32.checked_pow(u32::try_from(9 - digits).ok()?)?;
    value.checked_mul(scale)
}

fn resolve_timestamp(
    now: DateTime<Utc>,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    nanos: u32,
) -> Option<DateTime<Utc>> {
    let build = |year: i32| {
        NaiveDate::from_ymd_opt(year, month, day)
            .and_then(|d| d.and_hms_nano_opt(hour, minute, second, nanos))
            .map(|dt| dt.and_utc())
    };
    let year = now.year();
    // Feb 29 does not exist every year: walk back to the most recent leap year.
    let candidate = (0..8).find_map(|back| build(year - back))?;
    if candidate > now + Duration::days(1) {
        // A date "in the future" means the line was logged last year.
        (1..9).find_map(|back| build(candidate.year() - back))
    } else {
        Some(candidate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 28, 23, 0, 0).unwrap()
    }

    #[test]
    fn static_regexes_compile() {
        assert!(HEADER_RE.is_some());
        assert!(ANSI_RE.is_some());
    }

    #[test]
    fn parses_full_header_with_subsystem() {
        let e = parse_syslog_line_at(
            "Nov 28 22:51:01 Zvis-iPhone Runner(Flutter)[412] <Notice>: Peak (dB): -12.4",
            now(),
        )
        .unwrap();
        assert_eq!(e.seq, 0);
        assert_eq!(e.device_name, "Zvis-iPhone");
        assert_eq!(e.process, "Runner");
        assert_eq!(e.subsystem.as_deref(), Some("Flutter"));
        assert_eq!(e.pid, Some(412));
        assert_eq!(e.level, LogLevel::Notice);
        assert_eq!(e.message, "Peak (dB): -12.4");
        assert_eq!(
            e.timestamp,
            Utc.with_ymd_and_hms(2026, 11, 28, 22, 51, 1).unwrap()
        );
    }

    #[test]
    fn parses_without_subsystem_and_error_level() {
        let e = parse_syslog_line_at(
            "Nov 28 22:51:02 Zvis-iPhone SpringBoard[58] <Error>: failed",
            now(),
        )
        .unwrap();
        assert_eq!(e.process, "SpringBoard");
        assert_eq!(e.subsystem, None);
        assert_eq!(e.pid, Some(58));
        assert_eq!(e.level, LogLevel::Error);
    }

    #[test]
    fn parses_missing_pid_and_padded_day() {
        let e = parse_syslog_line_at("Nov  3 09:04:17 iPad kernel <Notice>: hello", now()).unwrap();
        assert_eq!(e.process, "kernel");
        assert_eq!(e.pid, None);
        assert_eq!(e.timestamp.day(), 3);
        assert_eq!(e.message, "hello");
    }

    #[test]
    fn parses_fractional_seconds() {
        let e = parse_syslog_line_at(
            "Nov 28 22:51:01.250000 Zvis-iPhone Runner[412] <Debug>: x",
            now(),
        )
        .unwrap();
        assert_eq!(e.timestamp.timestamp_subsec_millis(), 250);
        assert_eq!(e.level, LogLevel::Debug);
    }

    #[test]
    fn empty_message_is_allowed() {
        let e = parse_syslog_line_at("Nov 28 22:51:01 d Runner[1] <Info>:", now()).unwrap();
        assert_eq!(e.message, "");
        assert_eq!(e.level, LogLevel::Info);
    }

    #[test]
    fn unknown_level_falls_back_to_notice() {
        let e = parse_syslog_line_at("Nov 28 22:51:01 d Runner[1] <Bogus>: m", now()).unwrap();
        assert_eq!(e.level, LogLevel::Notice);
    }

    #[test]
    fn strips_ansi_codes() {
        let raw = "\x1b[0;32mNov 28 22:51:01\x1b[0m Zvis-iPhone \x1b[1;36mRunner\x1b[0m[412] <\x1b[33mWarning\x1b[0m>: \x1b[1mloud\x1b[0m";
        let e = parse_syslog_line_at(raw, now()).unwrap();
        assert_eq!(e.process, "Runner");
        assert_eq!(e.level, LogLevel::Warning);
        assert_eq!(e.message, "loud");
    }

    #[test]
    fn strip_ansi_borrows_clean_input() {
        assert!(matches!(strip_ansi("plain"), Cow::Borrowed(_)));
        assert_eq!(strip_ansi("\x1b[31mred\x1b[0m"), "red");
    }

    #[test]
    fn unparseable_lines_return_none() {
        for line in [
            "",
            "   continuation of a previous message",
            "[connected:00008110-001A2B3C4D5E801E]",
            "Foo 28 22:51:01 d Runner[1] <Notice>: m",
            "Nov 28 22:51 d Runner[1] <Notice>: m",
            "Nov 28 22:51:01 d Runner[1] Notice: m",
            "Nov 31 22:51:01 d Runner[1] <Notice>: invalid date",
        ] {
            assert!(parse_syslog_line_at(line, now()).is_none(), "{line:?}");
        }
    }

    #[test]
    fn future_dates_roll_back_one_year() {
        let jan = Utc.with_ymd_and_hms(2027, 1, 1, 0, 5, 0).unwrap();
        let e = parse_syslog_line_at("Dec 31 23:59:59 d Runner[1] <Notice>: m", jan).unwrap();
        assert_eq!(e.timestamp.year(), 2026);
        // Within one day ahead (clock skew) stays in the current year.
        let e = parse_syslog_line_at("Nov 29 10:00:00 d Runner[1] <Notice>: m", now()).unwrap();
        assert_eq!(e.timestamp.year(), 2026);
    }

    #[test]
    fn leap_day_resolves_to_a_leap_year() {
        let e = parse_syslog_line_at("Feb 29 12:00:00 d Runner[1] <Notice>: m", now()).unwrap();
        assert_eq!(e.timestamp.year(), 2024);
    }

    #[test]
    fn markers_are_recognised() {
        assert_eq!(parse_marker("[connected:abc]"), Some(Marker::Connected));
        assert_eq!(parse_marker("[disconnected]"), Some(Marker::Disconnected));
        assert_eq!(
            parse_marker("[disconnected:abc] "),
            Some(Marker::Disconnected)
        );
        assert_eq!(parse_marker("[other]"), None);
        assert_eq!(parse_marker("connected"), None);
    }

    #[test]
    fn frac_conversion() {
        assert_eq!(frac_to_nanos("5"), Some(500_000_000));
        assert_eq!(frac_to_nanos("123456"), Some(123_456_000));
        assert_eq!(frac_to_nanos("123456789"), Some(123_456_789));
    }
}
