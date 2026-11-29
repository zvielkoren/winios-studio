//! Bounded in-memory retention of syslog entries (search + export for the UI).

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use chrono::SecondsFormat;
use winios_core::{LogLevel, SyslogEntry};

use crate::{CompiledFilter, Result};

/// Upper bound on the up-front allocation of a ring buffer; it grows on demand.
const INITIAL_ALLOC: usize = 4096;

/// Bounded FIFO of [`SyslogEntry`] values: once `capacity` is reached the oldest
/// entry is evicted on every push.
#[derive(Debug, Clone)]
pub struct SyslogRingBuffer {
    entries: VecDeque<SyslogEntry>,
    capacity: usize,
    evicted: u64,
}

impl SyslogRingBuffer {
    /// New buffer holding at most `capacity` entries (minimum 1).
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            entries: VecDeque::with_capacity(capacity.min(INITIAL_ALLOC)),
            capacity,
            evicted: 0,
        }
    }

    /// Append an entry, evicting the oldest one when full.
    pub fn push(&mut self, entry: SyslogEntry) {
        while self.entries.len() >= self.capacity {
            self.entries.pop_front();
            self.evicted += 1;
        }
        self.entries.push_back(entry);
    }

    /// Number of retained entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the buffer is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Maximum number of retained entries.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Total number of entries evicted since creation / the last [`Self::clear`].
    pub fn evicted(&self) -> u64 {
        self.evicted
    }

    /// Drop all entries.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.evicted = 0;
    }

    /// Iterate oldest → newest.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &SyslogEntry> + ExactSizeIterator {
        self.entries.iter()
    }

    /// The most recent `n` entries, oldest first.
    pub fn tail(&self, n: usize) -> Vec<SyslogEntry> {
        let skip = self.entries.len().saturating_sub(n);
        self.entries.iter().skip(skip).cloned().collect()
    }

    /// All entries matching `filter`, oldest first.
    pub fn search(&self, filter: &CompiledFilter) -> Vec<SyslogEntry> {
        self.entries
            .iter()
            .filter(|e| filter.matches(e))
            .cloned()
            .collect()
    }

    /// Plain-text export, one `idevicesyslog`-style line per entry with an
    /// RFC 3339 timestamp (multi-line messages keep their embedded newlines).
    pub fn export_text(&self) -> String {
        let mut out = String::with_capacity(self.entries.len() * 96);
        for e in &self.entries {
            write_text_line(&mut out, e);
        }
        out
    }

    /// JSON array export (camelCase `SyslogEntry` objects, as sent to the UI).
    pub fn export_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(&self.entries)?)
    }
}

impl Default for SyslogRingBuffer {
    fn default() -> Self {
        Self::new(winios_core::TelemetryConfig::default().max_buffered_entries)
    }
}

/// `Notice`, `Error`, ... as printed by `idevicesyslog`.
pub fn level_tag(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Debug => "Debug",
        LogLevel::Info => "Info",
        LogLevel::Notice => "Notice",
        LogLevel::Warning => "Warning",
        LogLevel::Error => "Error",
        LogLevel::Fault => "Fault",
    }
}

/// Format one entry as a text line (with trailing newline) into `out`.
pub fn write_text_line(out: &mut String, e: &SyslogEntry) {
    // Writing into a String cannot fail.
    let _ = write!(
        out,
        "{} {} {}",
        e.timestamp.to_rfc3339_opts(SecondsFormat::Millis, true),
        e.device_name,
        e.process
    );
    if let Some(sub) = &e.subsystem {
        let _ = write!(out, "({sub})");
    }
    if let Some(pid) = e.pid {
        let _ = write!(out, "[{pid}]");
    }
    let _ = writeln!(out, " <{}>: {}", level_tag(e.level), e.message);
}

/// Thread-safe, cloneable handle to a [`SyslogRingBuffer`] shared between the
/// streamer task (writer) and the UI / CLI (readers). Locks are held only for
/// the duration of a single call and never across `.await`.
#[derive(Debug, Clone)]
pub struct SharedSyslogBuffer {
    inner: Arc<Mutex<SyslogRingBuffer>>,
}

impl SharedSyslogBuffer {
    /// New shared buffer with the given capacity.
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(SyslogRingBuffer::new(capacity))),
        }
    }

    fn lock(&self) -> MutexGuard<'_, SyslogRingBuffer> {
        // A panic while holding the lock cannot leave the deque in an invalid
        // state, so recover from poisoning instead of propagating it.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Append an entry.
    pub fn push(&self, entry: SyslogEntry) {
        self.lock().push(entry);
    }

    /// Number of retained entries.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Whether the buffer is empty.
    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// Drop all entries.
    pub fn clear(&self) {
        self.lock().clear();
    }

    /// See [`SyslogRingBuffer::search`].
    pub fn search(&self, filter: &CompiledFilter) -> Vec<SyslogEntry> {
        self.lock().search(filter)
    }

    /// See [`SyslogRingBuffer::tail`].
    pub fn tail(&self, n: usize) -> Vec<SyslogEntry> {
        self.lock().tail(n)
    }

    /// Copy of all retained entries, oldest first.
    pub fn snapshot(&self) -> Vec<SyslogEntry> {
        self.lock().iter().cloned().collect()
    }

    /// See [`SyslogRingBuffer::export_text`].
    pub fn export_text(&self) -> String {
        self.lock().export_text()
    }

    /// See [`SyslogRingBuffer::export_json`].
    pub fn export_json(&self) -> Result<String> {
        self.lock().export_json()
    }

    /// Run `f` with the locked buffer (keep `f` short; never block inside it).
    pub fn with<R>(&self, f: impl FnOnce(&SyslogRingBuffer) -> R) -> R {
        f(&self.lock())
    }
}

impl Default for SharedSyslogBuffer {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(SyslogRingBuffer::default())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LogFilter;
    use chrono::{TimeZone, Utc};

    fn entry(seq: u64, process: &str, message: &str) -> SyslogEntry {
        SyslogEntry {
            seq,
            timestamp: Utc.with_ymd_and_hms(2026, 11, 28, 22, 51, 1).unwrap(),
            device_name: "Zvis-iPhone".into(),
            process: process.into(),
            subsystem: Some("Flutter".into()),
            pid: Some(412),
            level: LogLevel::Notice,
            message: message.into(),
        }
    }

    #[test]
    fn evicts_oldest_when_full() {
        let mut b = SyslogRingBuffer::new(3);
        for i in 1..=5 {
            b.push(entry(i, "Runner", "m"));
        }
        assert_eq!(b.len(), 3);
        assert_eq!(b.evicted(), 2);
        let seqs: Vec<u64> = b.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![3, 4, 5]);
        assert_eq!(
            b.tail(2).iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![4, 5]
        );
        assert_eq!(b.tail(10).len(), 3);
    }

    #[test]
    fn zero_capacity_is_clamped() {
        let mut b = SyslogRingBuffer::new(0);
        b.push(entry(1, "a", "m"));
        b.push(entry(2, "a", "m"));
        assert_eq!(b.capacity(), 1);
        assert_eq!(b.iter().next().map(|e| e.seq), Some(2));
    }

    #[test]
    fn search_applies_filter() {
        let mut b = SyslogRingBuffer::new(10);
        b.push(entry(1, "Runner", "Peak (dB): -12"));
        b.push(entry(2, "SpringBoard", "Peak (dB): -12"));
        b.push(entry(3, "Runner", "hello"));
        let f = LogFilter {
            process: Some("runner".into()),
            pattern: Some("peak".into()),
            min_level: None,
        }
        .compile()
        .unwrap();
        let hits = b.search(&f);
        assert_eq!(hits.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![1]);
    }

    #[test]
    fn exports_text_and_json() {
        let mut b = SyslogRingBuffer::new(10);
        b.push(entry(1, "Runner", "Peak (dB): -12.4"));
        let mut e = entry(2, "kernel", "line one\nline two");
        e.subsystem = None;
        e.pid = None;
        e.level = LogLevel::Error;
        b.push(e);
        let text = b.export_text();
        assert_eq!(
            text,
            "2026-11-28T22:51:01.000Z Zvis-iPhone Runner(Flutter)[412] <Notice>: Peak (dB): -12.4\n\
             2026-11-28T22:51:01.000Z Zvis-iPhone kernel <Error>: line one\nline two\n"
        );
        let json = b.export_json().unwrap();
        let back: Vec<SyslogEntry> = serde_json::from_str(&json).unwrap();
        assert_eq!(back.len(), 2);
        assert!(json.contains("\"deviceName\""));
    }

    #[test]
    fn shared_buffer_is_shared_between_clones() {
        let a = SharedSyslogBuffer::new(5);
        let b = a.clone();
        a.push(entry(1, "Runner", "x"));
        assert_eq!(b.len(), 1);
        assert_eq!(b.snapshot()[0].seq, 1);
        assert!(!b.export_text().is_empty());
        b.clear();
        assert!(a.is_empty());
        assert_eq!(a.with(SyslogRingBuffer::capacity), 5);
    }
}
