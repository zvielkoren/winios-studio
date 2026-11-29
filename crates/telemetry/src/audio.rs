//! DSP / audio metric extraction from syslog messages.
//!
//! Recognised forms (case-insensitive, flexible spacing, `dB`/`dBFS`, `=` or `:`):
//!
//! | Metric | Examples |
//! |---|---|
//! | peak | `Peak (dB): -12.4`, `peak=-12.4dB`, `Peak dBFS: -3` |
//! | rms | `RMS (dB): -30.1`, `rms_db=-30` |
//! | noise floor | `Noise Floor: -62.0 dB`, `noiseFloor=-62` |
//! | threshold | `Threshold: -30 dB`, `Threshold (dB) = -28.5` |
//! | transient | `TRANSIENT ONSET DETECTED magnitude -8.2 dB label=CLICK` |
//! | counter | `Counter[clicks] = 42`, `clickCount: 42`, `[COUNTER] onsets=17` |

use once_cell::sync::Lazy;
use regex::Regex;
use winios_core::{AudioCounter, AudioTelemetryFrame, SyslogEntry, TransientEvent};

/// Default transient label when the line carries none.
pub const DEFAULT_TRANSIENT_LABEL: &str = "CLICK";

/// Cheap literal pre-filter: lines without any of these words carry no metric.
static PREFILTER_RE: Lazy<Option<Regex>> =
    Lazy::new(|| crate::compile_static(r"(?i)peak|rms|noise|threshold|transient|count"));

/// `<metric> [(dB|dBFS)] [:|=] <number>` for peak / rms / noise floor / threshold.
static LEVEL_RE: Lazy<Option<Regex>> = Lazy::new(|| {
    crate::compile_static(
        r"(?ix)
        \b(?P<name>peak|rms|noise[\s_-]*floor|threshold)
        (?:[\s_-]*level)?
        (?:[\s_-]*\(?\s*db(?:fs)?\s*\)?)?
        \s*[:=]\s*
        (?P<val>[-+]?(?:\d+(?:\.\d*)?|\.\d+))",
    )
});

static TRANSIENT_RE: Lazy<Option<Regex>> =
    Lazy::new(|| crate::compile_static(r"(?i)\btransient[\s_-]+onset[\s_-]+detected\b"));

static MAGNITUDE_RE: Lazy<Option<Regex>> = Lazy::new(|| {
    crate::compile_static(
        r"(?ix)
        \bmag(?:nitude)?
        (?:[\s_-]*\(?\s*db(?:fs)?\s*\))?
        \s*[:=]?\s*
        (?P<val>[-+]?(?:\d+(?:\.\d*)?|\.\d+))",
    )
});

static LABEL_RE: Lazy<Option<Regex>> =
    Lazy::new(|| crate::compile_static(r#"(?i)\blabel\s*[:=]\s*["']?(?P<label>[A-Za-z0-9_.\-]+)"#));

/// `Counter[name] = 42`.
static COUNTER_BRACKET_RE: Lazy<Option<Regex>> = Lazy::new(|| {
    crate::compile_static(
        r"(?i)\bcounter\s*\[\s*(?P<name>[A-Za-z0-9_.\-]+)\s*\]\s*[:=]\s*(?P<val>[-+]?\d+)\b",
    )
});

/// `[COUNTER] onsets=17`.
static COUNTER_TAG_RE: Lazy<Option<Regex>> = Lazy::new(|| {
    crate::compile_static(
        r"(?i)\[\s*counter\s*\]\s*(?P<name>[A-Za-z_][A-Za-z0-9_.\-]*)\s*[:=]\s*(?P<val>[-+]?\d+)\b",
    )
});

/// `clickCount: 42`, `onset_count=3` (case-sensitive suffix to avoid "discount").
static COUNTER_SUFFIX_RE: Lazy<Option<Regex>> = Lazy::new(|| {
    crate::compile_static(
        r"\b(?P<name>[A-Za-z][A-Za-z0-9]*(?:Count|_count|_COUNT))\s*[:=]\s*(?P<val>[-+]?\d+)\b",
    )
});

pub(crate) fn warm_up() {
    for re in [
        &PREFILTER_RE,
        &LEVEL_RE,
        &TRANSIENT_RE,
        &MAGNITUDE_RE,
        &LABEL_RE,
        &COUNTER_BRACKET_RE,
        &COUNTER_TAG_RE,
        &COUNTER_SUFFIX_RE,
    ] {
        Lazy::force(re);
    }
}

/// Metrics found in a single message (stateless; see [`AudioParser`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AudioMetrics {
    /// Peak level in dB.
    pub peak_db: Option<f32>,
    /// RMS level in dB.
    pub rms_db: Option<f32>,
    /// Noise floor in dB.
    pub noise_floor_db: Option<f32>,
    /// Detection threshold in dB.
    pub threshold_db: Option<f32>,
    /// Transient onset, if detected.
    pub transient: Option<TransientEvent>,
    /// First counter on the line.
    pub counter: Option<AudioCounter>,
}

impl AudioMetrics {
    /// Whether no metric was found.
    pub fn is_empty(&self) -> bool {
        self.peak_db.is_none()
            && self.rms_db.is_none()
            && self.noise_floor_db.is_none()
            && self.threshold_db.is_none()
            && self.transient.is_none()
            && self.counter.is_none()
    }
}

fn parse_f32(s: &str) -> Option<f32> {
    s.parse::<f32>().ok().filter(|v| v.is_finite())
}

/// Extract every recognised metric from `message`. When a metric appears more
/// than once, the first occurrence wins.
pub fn extract_metrics(message: &str) -> AudioMetrics {
    let mut m = AudioMetrics::default();
    match PREFILTER_RE.as_ref() {
        Some(re) if re.is_match(message) => {}
        _ => return m,
    }

    if let Some(re) = LEVEL_RE.as_ref() {
        for caps in re.captures_iter(message) {
            let (Some(name), Some(val)) = (caps.name("name"), caps.name("val")) else {
                continue;
            };
            let Some(v) = parse_f32(val.as_str()) else {
                continue;
            };
            let name = name.as_str();
            let slot = match name.as_bytes().first().map(u8::to_ascii_lowercase) {
                Some(b'p') => &mut m.peak_db,
                Some(b'r') => &mut m.rms_db,
                Some(b'n') => &mut m.noise_floor_db,
                Some(b't') => &mut m.threshold_db,
                _ => continue,
            };
            if slot.is_none() {
                *slot = Some(v);
            }
        }
    }

    if TRANSIENT_RE.as_ref().is_some_and(|re| re.is_match(message)) {
        // Look for magnitude / label anywhere on the line (usually after the marker).
        let magnitude_db = MAGNITUDE_RE
            .as_ref()
            .and_then(|re| re.captures(message))
            .and_then(|c| c.name("val"))
            .and_then(|v| parse_f32(v.as_str()));
        let label = LABEL_RE
            .as_ref()
            .and_then(|re| re.captures(message))
            .and_then(|c| c.name("label"))
            .map_or_else(
                || DEFAULT_TRANSIENT_LABEL.to_string(),
                |l| l.as_str().to_string(),
            );
        m.transient = Some(TransientEvent {
            label,
            magnitude_db,
        });
    }

    for re in [&COUNTER_BRACKET_RE, &COUNTER_TAG_RE, &COUNTER_SUFFIX_RE] {
        let Some(re) = re.as_ref() else { continue };
        let found = re.captures_iter(message).find_map(|c| {
            let name = c.name("name")?.as_str();
            let value = c.name("val")?.as_str().parse::<i64>().ok()?;
            Some(AudioCounter {
                name: name.to_string(),
                value,
            })
        });
        if found.is_some() {
            m.counter = found;
            break;
        }
    }
    m
}

/// Stateful audio metric extractor (tracks the last threshold, assigns `seq`).
#[derive(Debug, Clone, Default)]
pub struct AudioParser {
    seq: u64,
    threshold_db: Option<f32>,
}

impl AudioParser {
    /// New parser.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parser whose sticky threshold starts at `threshold_db`
    /// (typically `TelemetryConfig::default_threshold_db`).
    pub fn with_default_threshold(threshold_db: f32) -> Self {
        Self {
            seq: 0,
            threshold_db: Some(threshold_db).filter(|t| t.is_finite()),
        }
    }

    /// Extract an audio frame from a syslog entry, if it carries metrics.
    ///
    /// Frames get strictly increasing `seq` values starting at 1. The threshold
    /// is sticky: once seen (or set as default) it is reported on every frame
    /// until a new threshold appears.
    pub fn parse(&mut self, entry: &SyslogEntry) -> Option<AudioTelemetryFrame> {
        let m = extract_metrics(&entry.message);
        if m.is_empty() {
            return None;
        }
        if m.threshold_db.is_some() {
            self.threshold_db = m.threshold_db;
        }
        self.seq += 1;
        Some(AudioTelemetryFrame {
            seq: self.seq,
            timestamp: entry.timestamp,
            peak_db: m.peak_db,
            rms_db: m.rms_db,
            noise_floor_db: m.noise_floor_db,
            threshold_db: self.threshold_db,
            transient: m.transient,
            counter: m.counter,
            source: entry.process.clone(),
        })
    }

    /// Current sticky threshold.
    pub fn threshold_db(&self) -> Option<f32> {
        self.threshold_db
    }

    /// `seq` of the last emitted frame (0 before the first frame).
    pub fn last_seq(&self) -> u64 {
        self.seq
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use winios_core::LogLevel;

    fn entry(message: &str) -> SyslogEntry {
        SyslogEntry {
            seq: 0,
            timestamp: Utc::now(),
            device_name: "iPhone".into(),
            process: "Runner".into(),
            subsystem: Some("Flutter".into()),
            pid: Some(412),
            level: LogLevel::Notice,
            message: message.into(),
        }
    }

    #[test]
    fn static_regexes_compile() {
        for re in [
            &PREFILTER_RE,
            &LEVEL_RE,
            &TRANSIENT_RE,
            &MAGNITUDE_RE,
            &LABEL_RE,
            &COUNTER_BRACKET_RE,
            &COUNTER_TAG_RE,
            &COUNTER_SUFFIX_RE,
        ] {
            assert!(re.is_some());
        }
    }

    #[derive(Default)]
    struct Want {
        peak: Option<f32>,
        rms: Option<f32>,
        floor: Option<f32>,
        thr: Option<f32>,
        transient: Option<(&'static str, Option<f32>)>,
        counter: Option<(&'static str, i64)>,
    }

    #[test]
    fn table_driven_extraction() {
        let cases: Vec<(&str, Want)> = vec![
            (
                "Peak (dB): -12.4",
                Want {
                    peak: Some(-12.4),
                    ..Want::default()
                },
            ),
            (
                "peak=-12.4dB",
                Want {
                    peak: Some(-12.4),
                    ..Want::default()
                },
            ),
            (
                "PEAK  :  -3 dBFS",
                Want {
                    peak: Some(-3.0),
                    ..Want::default()
                },
            ),
            (
                "Peak dBFS: -3.5",
                Want {
                    peak: Some(-3.5),
                    ..Want::default()
                },
            ),
            (
                "peakDb=-1",
                Want {
                    peak: Some(-1.0),
                    ..Want::default()
                },
            ),
            (
                "RMS (dB): -30.1",
                Want {
                    rms: Some(-30.1),
                    ..Want::default()
                },
            ),
            (
                "rms_dbfs: -18",
                Want {
                    rms: Some(-18.0),
                    ..Want::default()
                },
            ),
            (
                "Noise Floor: -62.0 dB",
                Want {
                    floor: Some(-62.0),
                    ..Want::default()
                },
            ),
            (
                "noiseFloor=-62",
                Want {
                    floor: Some(-62.0),
                    ..Want::default()
                },
            ),
            (
                "noise_floor (dBFS) = -70.5",
                Want {
                    floor: Some(-70.5),
                    ..Want::default()
                },
            ),
            (
                "Threshold: -30 dB",
                Want {
                    thr: Some(-30.0),
                    ..Want::default()
                },
            ),
            (
                "Threshold (dB) = -28.5",
                Want {
                    thr: Some(-28.5),
                    ..Want::default()
                },
            ),
            (
                "[DSP] Peak (dB): -12.4 RMS (dB): -30.1 Noise Floor: -62.0 dB Threshold: -30 dB",
                Want {
                    peak: Some(-12.4),
                    rms: Some(-30.1),
                    floor: Some(-62.0),
                    thr: Some(-30.0),
                    ..Want::default()
                },
            ),
            (
                "frame 12 peak=-6.0dB rms=-20.5dB",
                Want {
                    peak: Some(-6.0),
                    rms: Some(-20.5),
                    ..Want::default()
                },
            ),
            (
                "TRANSIENT ONSET DETECTED",
                Want {
                    transient: Some(("CLICK", None)),
                    ..Want::default()
                },
            ),
            (
                "TRANSIENT ONSET DETECTED magnitude -8.2 dB",
                Want {
                    transient: Some(("CLICK", Some(-8.2))),
                    ..Want::default()
                },
            ),
            (
                "transient onset detected magnitude=-4.5dB label=SNAP",
                Want {
                    transient: Some(("SNAP", Some(-4.5))),
                    ..Want::default()
                },
            ),
            (
                "TRANSIENT ONSET DETECTED label=CLAP peak=-2.1dB",
                Want {
                    peak: Some(-2.1),
                    transient: Some(("CLAP", None)),
                    ..Want::default()
                },
            ),
            (
                "Counter[clicks] = 42",
                Want {
                    counter: Some(("clicks", 42)),
                    ..Want::default()
                },
            ),
            (
                "clickCount: 42",
                Want {
                    counter: Some(("clickCount", 42)),
                    ..Want::default()
                },
            ),
            (
                "[COUNTER] onsets=17",
                Want {
                    counter: Some(("onsets", 17)),
                    ..Want::default()
                },
            ),
            (
                "onset_count=3",
                Want {
                    counter: Some(("onset_count", 3)),
                    ..Want::default()
                },
            ),
            (
                "TRANSIENT ONSET DETECTED magnitude -8.2 dB clickCount: 43",
                Want {
                    transient: Some(("CLICK", Some(-8.2))),
                    counter: Some(("clickCount", 43)),
                    ..Want::default()
                },
            ),
        ];
        for (msg, want) in cases {
            let m = extract_metrics(msg);
            assert_eq!(m.peak_db, want.peak, "peak in {msg:?}");
            assert_eq!(m.rms_db, want.rms, "rms in {msg:?}");
            assert_eq!(m.noise_floor_db, want.floor, "floor in {msg:?}");
            assert_eq!(m.threshold_db, want.thr, "threshold in {msg:?}");
            assert_eq!(
                m.transient
                    .as_ref()
                    .map(|t| (t.label.as_str(), t.magnitude_db)),
                want.transient,
                "transient in {msg:?}"
            );
            assert_eq!(
                m.counter.as_ref().map(|c| (c.name.as_str(), c.value)),
                want.counter,
                "counter in {msg:?}"
            );
        }
    }

    #[test]
    fn lines_without_metrics_yield_nothing() {
        for msg in [
            "",
            "Flutter engine started",
            "Peak Hold enabled",
            "discount: 5",
            "The threshold was changed by the user",
            "count: 4",
            "Peak (dB): nan",
        ] {
            assert!(extract_metrics(msg).is_empty(), "{msg:?}");
        }
        let mut p = AudioParser::new();
        assert!(p.parse(&entry("hello world")).is_none());
        assert_eq!(p.last_seq(), 0);
    }

    #[test]
    fn threshold_is_sticky_and_seq_increases() {
        let mut p = AudioParser::with_default_threshold(-30.0);
        let f1 = p.parse(&entry("Peak (dB): -12.4")).unwrap();
        assert_eq!(f1.seq, 1);
        assert_eq!(f1.threshold_db, Some(-30.0));
        assert_eq!(f1.source, "Runner");

        let f2 = p.parse(&entry("Threshold (dB) = -28.5")).unwrap();
        assert_eq!(f2.seq, 2);
        assert_eq!(f2.threshold_db, Some(-28.5));
        assert_eq!(f2.peak_db, None);

        assert!(p.parse(&entry("no metrics here")).is_none());

        let f3 = p.parse(&entry("RMS (dB): -30.1")).unwrap();
        assert_eq!(f3.seq, 3);
        assert_eq!(f3.threshold_db, Some(-28.5));
        assert_eq!(p.threshold_db(), Some(-28.5));
    }

    #[test]
    fn plain_parser_has_no_threshold_until_seen() {
        let mut p = AudioParser::new();
        assert_eq!(p.parse(&entry("peak=-1dB")).unwrap().threshold_db, None);
        assert_eq!(
            p.parse(&entry("Threshold: -40 dB")).unwrap().threshold_db,
            Some(-40.0)
        );
        assert_eq!(
            p.parse(&entry("peak=-1dB")).unwrap().threshold_db,
            Some(-40.0)
        );
    }
}
