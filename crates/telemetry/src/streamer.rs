//! The `idevicesyslog` consumer task: spawn → parse → filter → publish, with
//! continuation-line merging and reconnect-with-backoff.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use winios_core::{
    AppEvent, CommandSpec, CoreError, EventBus, LineStream, Notification, NotificationLevel,
    SharedRunner, StreamLine, SyslogEntry, TelemetryConfig,
};

use crate::buffer::SharedSyslogBuffer;
use crate::parser::{self, Marker};
use crate::{audio, AudioParser, CompiledFilter, LogFilter, Result};

/// Default `idevicesyslog` program name.
pub const IDEVICESYSLOG: &str = "idevicesyslog";

/// A message is never grown beyond this many bytes by continuation lines.
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;

/// How long an entry waits for continuation lines before it is published when
/// no further output arrives.
pub const DEFAULT_CONTINUATION_TIMEOUT: Duration = Duration::from_millis(50);

/// Maximum length of the stderr excerpt included in notifications.
const MAX_STDERR_EXCERPT: usize = 300;

/// Exponential reconnect backoff for the syslog process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconnectPolicy {
    /// Delay before the first reconnect attempt (and after a healthy session).
    pub initial_delay: Duration,
    /// Upper bound of the delay.
    pub max_delay: Duration,
    /// Growth factor applied after each failed attempt (values < 2 are treated as 2).
    pub multiplier: u32,
}

impl Default for ReconnectPolicy {
    /// 250 ms doubling up to 10 s.
    fn default() -> Self {
        Self {
            initial_delay: Duration::from_millis(250),
            max_delay: Duration::from_secs(10),
            multiplier: 2,
        }
    }
}

impl ReconnectPolicy {
    /// Policy with the given initial and maximum delay (factor 2).
    pub fn new(initial_delay: Duration, max_delay: Duration) -> Self {
        Self {
            initial_delay,
            max_delay,
            multiplier: 2,
        }
    }

    /// Delay that follows `current`.
    pub fn next_delay(&self, current: Duration) -> Duration {
        current
            .checked_mul(self.multiplier.max(2))
            .unwrap_or(self.max_delay)
            .min(self.max_delay)
            .max(self.initial_delay.min(self.max_delay))
    }
}

/// Build the `idevicesyslog --no-colors [-u <udid>]` command.
pub fn syslog_command(program: &str, udid: Option<&str>) -> CommandSpec {
    let mut spec = CommandSpec::new(program).arg("--no-colors");
    if let Some(udid) = udid.map(str::trim).filter(|u| !u.is_empty()) {
        spec = spec.args(["-u", udid]);
    }
    spec
}

/// Handle to a running syslog stream task.
#[derive(Debug)]
pub struct SyslogHandle {
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

impl SyslogHandle {
    /// Stop streaming.
    pub fn stop(&self) {
        self.cancel.cancel();
    }

    /// Wait for the task to exit.
    pub async fn join(self) {
        let _ = self.task.await;
    }

    /// Whether the streaming task has exited.
    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }

    /// Token cancelled when the stream is stopped (e.g. to tie it to app shutdown).
    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancel.clone()
    }
}

/// Spawns `idevicesyslog` and publishes `AppEvent::Syslog` + `AppEvent::AudioTelemetry`.
///
/// Clones share the retention buffer ([`SyslogStreamer::buffer`]) and the
/// syslog `seq` counter, so sequence numbers stay unique across sessions.
#[derive(Debug, Clone)]
pub struct SyslogStreamer {
    runner: SharedRunner,
    config: TelemetryConfig,
    bus: EventBus,
    buffer: SharedSyslogBuffer,
    seq: Arc<AtomicU64>,
    reconnect: ReconnectPolicy,
    program: String,
    continuation_timeout: Duration,
}

impl SyslogStreamer {
    /// Create a streamer.
    pub fn new(runner: SharedRunner, config: TelemetryConfig, bus: EventBus) -> Self {
        let buffer = SharedSyslogBuffer::new(config.max_buffered_entries);
        Self {
            runner,
            config,
            bus,
            buffer,
            seq: Arc::new(AtomicU64::new(0)),
            reconnect: ReconnectPolicy::default(),
            program: IDEVICESYSLOG.to_string(),
            continuation_timeout: DEFAULT_CONTINUATION_TIMEOUT,
        }
    }

    /// Override the reconnect backoff (tests use millisecond delays).
    pub fn with_reconnect_policy(mut self, policy: ReconnectPolicy) -> Self {
        self.reconnect = policy;
        self
    }

    /// Override the program name / path (default [`IDEVICESYSLOG`]).
    pub fn with_program(mut self, program: impl Into<String>) -> Self {
        self.program = program.into();
        self
    }

    /// Override how long an entry waits for continuation lines.
    pub fn with_continuation_timeout(mut self, timeout: Duration) -> Self {
        self.continuation_timeout = timeout;
        self
    }

    /// Use an existing shared buffer instead of the streamer's own.
    pub fn with_buffer(mut self, buffer: SharedSyslogBuffer) -> Self {
        self.buffer = buffer;
        self
    }

    /// Retention buffer receiving every published syslog entry (for search/export).
    pub fn buffer(&self) -> SharedSyslogBuffer {
        self.buffer.clone()
    }

    /// Telemetry settings in use.
    pub fn config(&self) -> &TelemetryConfig {
        &self.config
    }

    /// The reconnect policy in use.
    pub fn reconnect_policy(&self) -> ReconnectPolicy {
        self.reconnect
    }

    /// `filter` with `TelemetryConfig::process_filter` applied when it has no
    /// process of its own.
    pub fn effective_filter(&self, filter: &LogFilter) -> LogFilter {
        let mut f = filter.clone();
        if !f.has_process() {
            f.process = self
                .config
                .process_filter
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string);
        }
        f
    }

    /// Start streaming from `udid` (or the first device) with `filter`.
    ///
    /// Must be called from within a Tokio runtime. Fails only if the filter
    /// does not compile; process / device failures are reported as
    /// `AppEvent::Notification`s and retried with backoff until stopped.
    pub fn start(&self, udid: Option<String>, filter: LogFilter) -> Result<SyslogHandle> {
        let compiled = self.effective_filter(&filter).compile()?;
        let cancel = CancellationToken::new();
        let processor = LineProcessor::new(
            Arc::clone(&self.seq),
            compiled,
            AudioParser::with_default_threshold(self.config.default_threshold_db),
            self.bus.clone(),
            self.buffer.clone(),
        );
        let task = StreamTask {
            runner: Arc::clone(&self.runner),
            bus: self.bus.clone(),
            spec: syslog_command(&self.program, udid.as_deref()),
            reconnect: self.reconnect,
            continuation_timeout: self.continuation_timeout,
            cancel: cancel.clone(),
            processor,
            link: LinkTracker::default(),
        };
        tracing::info!(
            udid = udid.as_deref().unwrap_or("<first>"),
            "starting syslog stream"
        );
        let task = tokio::spawn(task.run());
        Ok(SyslogHandle { cancel, task })
    }
}

// ---------------------------------------------------------------------------
// Line processing (synchronous core, unit-testable without a runtime)
// ---------------------------------------------------------------------------

/// Classification of one raw stdout line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LineKind {
    /// Started a new entry (previous one was published).
    Entry,
    /// Appended to the pending entry.
    Continuation,
    /// Continuation after the pending entry was already published: emitted as
    /// its own entry using the previous entry's metadata.
    Orphan,
    /// `idevicesyslog` connection marker.
    Marker(Marker),
    /// Blank or unattributable line.
    Ignored,
}

/// Counters for diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ProcessorStats {
    pub entries: u64,
    pub published: u64,
    pub frames: u64,
    pub continuations: u64,
    pub dropped: u64,
}

/// Metadata reused for continuation lines arriving after a timeout flush.
#[derive(Debug, Clone)]
struct Template {
    timestamp: DateTime<Utc>,
    device_name: String,
    process: String,
    subsystem: Option<String>,
    pid: Option<u32>,
    level: winios_core::LogLevel,
}

pub(crate) struct LineProcessor {
    seq: Arc<AtomicU64>,
    filter: CompiledFilter,
    audio_scope: CompiledFilter,
    audio: AudioParser,
    bus: EventBus,
    buffer: SharedSyslogBuffer,
    pending: Option<SyslogEntry>,
    template: Option<Template>,
    stats: ProcessorStats,
}

impl LineProcessor {
    pub(crate) fn new(
        seq: Arc<AtomicU64>,
        filter: CompiledFilter,
        audio: AudioParser,
        bus: EventBus,
        buffer: SharedSyslogBuffer,
    ) -> Self {
        let audio_scope = filter.process_only();
        Self {
            seq,
            filter,
            audio_scope,
            audio,
            bus,
            buffer,
            pending: None,
            template: None,
            stats: ProcessorStats::default(),
        }
    }

    pub(crate) fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn stats(&self) -> ProcessorStats {
        self.stats
    }

    /// Feed one raw stdout line.
    pub(crate) fn on_line(&mut self, raw: &str, now: DateTime<Utc>) -> LineKind {
        if let Some(entry) = parser::parse_syslog_line_at(raw, now) {
            self.flush(false);
            self.template = None;
            self.stats.entries += 1;
            self.pending = Some(entry);
            return LineKind::Entry;
        }
        if let Some(marker) = parser::parse_marker(raw) {
            self.flush(false);
            self.template = None;
            return LineKind::Marker(marker);
        }
        let cleaned = parser::strip_ansi(raw);
        let text = cleaned.trim_end_matches(['\r', '\n']);
        if let Some(pending) = self.pending.as_mut() {
            if pending.message.len() + 1 + text.len() <= MAX_MESSAGE_BYTES {
                pending.message.push('\n');
                pending.message.push_str(text);
            } else {
                self.stats.dropped += 1;
                tracing::debug!("continuation dropped: message exceeds {MAX_MESSAGE_BYTES} bytes");
            }
            self.stats.continuations += 1;
            return LineKind::Continuation;
        }
        if text.trim().is_empty() {
            return LineKind::Ignored;
        }
        match &self.template {
            Some(t) => {
                let entry = SyslogEntry {
                    seq: 0,
                    timestamp: t.timestamp,
                    device_name: t.device_name.clone(),
                    process: t.process.clone(),
                    subsystem: t.subsystem.clone(),
                    pid: t.pid,
                    level: t.level,
                    message: text.to_string(),
                };
                self.stats.entries += 1;
                self.pending = Some(entry);
                LineKind::Orphan
            }
            None => {
                self.stats.dropped += 1;
                tracing::trace!(line = text, "unattributable syslog line");
                LineKind::Ignored
            }
        }
    }

    /// Publish the pending entry, if any. `keep_template` retains its metadata so
    /// late continuation lines can still be attributed.
    pub(crate) fn flush(&mut self, keep_template: bool) {
        let Some(mut entry) = self.pending.take() else {
            return;
        };
        let trimmed = entry.message.trim_end().len();
        entry.message.truncate(trimmed);
        if keep_template {
            self.template = Some(Template {
                timestamp: entry.timestamp,
                device_name: entry.device_name.clone(),
                process: entry.process.clone(),
                subsystem: entry.subsystem.clone(),
                pid: entry.pid,
                level: entry.level,
            });
        }
        entry.seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;

        let passes = self.filter.matches(&entry);
        let in_audio_scope = self.audio_scope.matches_process(&entry.process);
        let frame = if in_audio_scope {
            self.audio.parse(&entry)
        } else {
            None
        };
        if passes {
            self.stats.published += 1;
            self.buffer.push(entry.clone());
            self.bus.publish(AppEvent::Syslog(entry));
        }
        if let Some(frame) = frame {
            self.stats.frames += 1;
            self.bus.publish(AppEvent::AudioTelemetry(frame));
        }
    }
}

// ---------------------------------------------------------------------------
// Link state → user notifications
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Link {
    #[default]
    Unknown,
    Up,
    Down,
}

/// Publishes a notification on each up → down / down → up transition only, so
/// a retry loop against an unplugged device does not spam the UI.
#[derive(Debug, Default)]
struct LinkTracker {
    state: Link,
}

impl LinkTracker {
    fn up(&mut self, bus: &EventBus) {
        if self.state == Link::Down {
            bus.publish(AppEvent::Notification(Notification {
                level: NotificationLevel::Success,
                title: "Device syslog reconnected".into(),
                message: "Receiving device logs again.".into(),
            }));
        }
        self.state = Link::Up;
    }

    fn down(&mut self, bus: &EventBus, level: NotificationLevel, reason: &str) {
        let title = match self.state {
            Link::Down => {
                tracing::debug!(reason, "syslog still unavailable");
                return;
            }
            Link::Up => "Device syslog disconnected",
            Link::Unknown => "Device syslog unavailable",
        };
        tracing::warn!(reason, "{title}");
        bus.publish(AppEvent::Notification(Notification {
            level,
            title: title.into(),
            message: format!("{reason}. Retrying automatically."),
        }));
        self.state = Link::Down;
    }
}

// ---------------------------------------------------------------------------
// Async task
// ---------------------------------------------------------------------------

enum SessionEnd {
    Cancelled,
    Exited {
        code: Option<i32>,
        received: bool,
        stderr: Option<String>,
    },
}

struct StreamTask {
    runner: SharedRunner,
    bus: EventBus,
    spec: CommandSpec,
    reconnect: ReconnectPolicy,
    continuation_timeout: Duration,
    cancel: CancellationToken,
    processor: LineProcessor,
    link: LinkTracker,
}

fn excerpt(s: &str) -> String {
    let s = s.trim();
    match s.char_indices().nth(MAX_STDERR_EXCERPT) {
        Some((idx, _)) => format!("{}…", &s[..idx]),
        None => s.to_string(),
    }
}

impl StreamTask {
    #[tracing::instrument(level = "debug", skip_all, fields(cmd = %self.spec))]
    async fn run(mut self) {
        parser::warm_up();
        audio::warm_up();
        let mut delay = self.reconnect.initial_delay;
        loop {
            if self.cancel.is_cancelled() {
                break;
            }
            let started = tokio::select! {
                biased;
                () = self.cancel.cancelled() => break,
                r = self.runner.stream(&self.spec) => r,
            };
            match started {
                Ok(stream) => match self.consume(stream).await {
                    SessionEnd::Cancelled => break,
                    SessionEnd::Exited {
                        code,
                        received,
                        stderr,
                    } => {
                        if received {
                            delay = self.reconnect.initial_delay;
                        }
                        let mut reason = match code {
                            Some(c) => format!("idevicesyslog exited with code {c}"),
                            None => "idevicesyslog terminated".to_string(),
                        };
                        if let Some(err) = stderr {
                            reason.push_str(": ");
                            reason.push_str(&err);
                        }
                        self.link
                            .down(&self.bus, NotificationLevel::Warning, &reason);
                    }
                },
                Err(CoreError::BinaryNotFound(program)) => {
                    let reason = format!(
                        "`{program}` was not found; install libimobiledevice (run `winios setup`)"
                    );
                    self.link.down(&self.bus, NotificationLevel::Error, &reason);
                }
                Err(err) => {
                    let reason = format!("failed to start idevicesyslog: {err}");
                    self.link.down(&self.bus, NotificationLevel::Error, &reason);
                }
            }
            tracing::debug!(delay_ms = delay.as_millis() as u64, "reconnecting syslog");
            tokio::select! {
                biased;
                () = self.cancel.cancelled() => break,
                () = tokio::time::sleep(delay) => {}
            }
            delay = self.reconnect.next_delay(delay);
        }
        self.processor.flush(false);
        let stats = self.processor.stats();
        tracing::info!(
            entries = stats.entries,
            published = stats.published,
            frames = stats.frames,
            continuations = stats.continuations,
            dropped = stats.dropped,
            "syslog stream stopped"
        );
    }

    async fn consume(&mut self, mut stream: LineStream) -> SessionEnd {
        let timeout = self.continuation_timeout;
        let timer = tokio::time::sleep(timeout);
        tokio::pin!(timer);
        let mut received = false;
        let mut stderr: Option<String> = None;
        loop {
            tokio::select! {
                biased;
                () = self.cancel.cancelled() => {
                    self.processor.flush(false);
                    stream.cancel();
                    return SessionEnd::Cancelled;
                }
                line = stream.next_line() => match line {
                    Some(StreamLine::Stdout(line)) => {
                        match self.processor.on_line(&line, Utc::now()) {
                            LineKind::Entry => {
                                if !received {
                                    received = true;
                                    self.link.up(&self.bus);
                                }
                            }
                            LineKind::Marker(Marker::Connected) => {
                                tracing::info!("device syslog connected");
                                self.link.up(&self.bus);
                            }
                            LineKind::Marker(Marker::Disconnected) => {
                                self.link.down(
                                    &self.bus,
                                    NotificationLevel::Warning,
                                    "The device disconnected",
                                );
                            }
                            LineKind::Continuation | LineKind::Orphan | LineKind::Ignored => {}
                        }
                        if self.processor.has_pending() {
                            timer.as_mut().reset(Instant::now() + timeout);
                        }
                    }
                    Some(StreamLine::Stderr(line)) => {
                        if !line.trim().is_empty() {
                            tracing::warn!(line = %line, "idevicesyslog stderr");
                            stderr = Some(excerpt(&line));
                        }
                    }
                    Some(StreamLine::Exit(code)) => {
                        self.processor.flush(false);
                        return SessionEnd::Exited { code, received, stderr };
                    }
                    None => {
                        self.processor.flush(false);
                        return SessionEnd::Exited { code: None, received, stderr };
                    }
                },
                () = &mut timer, if self.processor.has_pending() => {
                    self.processor.flush(true);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LogFilter;
    use chrono::TimeZone;
    use tokio::sync::broadcast::error::TryRecvError;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 28, 23, 0, 0).unwrap()
    }

    fn processor(
        filter: LogFilter,
    ) -> (
        LineProcessor,
        tokio::sync::broadcast::Receiver<AppEvent>,
        SharedSyslogBuffer,
    ) {
        let bus = EventBus::new(1024);
        let rx = bus.subscribe();
        let buffer = SharedSyslogBuffer::new(100);
        let p = LineProcessor::new(
            Arc::new(AtomicU64::new(0)),
            filter.compile().unwrap(),
            AudioParser::with_default_threshold(-30.0),
            bus,
            buffer.clone(),
        );
        (p, rx, buffer)
    }

    fn drain(rx: &mut tokio::sync::broadcast::Receiver<AppEvent>) -> Vec<AppEvent> {
        let mut out = Vec::new();
        loop {
            match rx.try_recv() {
                Ok(e) => out.push(e),
                Err(TryRecvError::Empty | TryRecvError::Closed) => return out,
                Err(TryRecvError::Lagged(_)) => {}
            }
        }
    }

    #[test]
    fn continuation_lines_are_merged() {
        let (mut p, mut rx, buffer) = processor(LogFilter::default());
        assert_eq!(
            p.on_line("Nov 28 22:51:01 d Runner[1] <Notice>: first", now()),
            LineKind::Entry
        );
        assert_eq!(p.on_line("  second line", now()), LineKind::Continuation);
        assert_eq!(p.on_line("", now()), LineKind::Continuation);
        assert!(drain(&mut rx).is_empty(), "pending entry not yet published");
        assert_eq!(
            p.on_line("Nov 28 22:51:02 d Runner[1] <Notice>: next", now()),
            LineKind::Entry
        );
        let events = drain(&mut rx);
        assert_eq!(events.len(), 1);
        match &events[0] {
            AppEvent::Syslog(e) => {
                assert_eq!(e.seq, 1);
                assert_eq!(e.message, "first\n  second line");
            }
            other => panic!("unexpected {other:?}"),
        }
        p.flush(false);
        assert_eq!(buffer.len(), 2);
        assert_eq!(buffer.snapshot()[1].seq, 2);
    }

    #[test]
    fn leading_unattributable_lines_are_ignored() {
        let (mut p, mut rx, _) = processor(LogFilter::default());
        assert_eq!(p.on_line("orphan", now()), LineKind::Ignored);
        assert_eq!(p.on_line("   ", now()), LineKind::Ignored);
        assert!(drain(&mut rx).is_empty());
        assert_eq!(p.stats().dropped, 1);
    }

    #[test]
    fn late_continuations_reuse_metadata() {
        let (mut p, mut rx, _) = processor(LogFilter::default());
        p.on_line("Nov 28 22:51:01 d Runner(Flutter)[7] <Error>: first", now());
        p.flush(true); // continuation timeout fired
        assert_eq!(p.on_line("late tail", now()), LineKind::Orphan);
        p.flush(false);
        let events = drain(&mut rx);
        assert_eq!(events.len(), 2);
        let AppEvent::Syslog(late) = &events[1] else {
            panic!("expected syslog");
        };
        assert_eq!(late.message, "late tail");
        assert_eq!(late.process, "Runner");
        assert_eq!(late.pid, Some(7));
        assert_eq!(late.seq, 2);
    }

    #[test]
    fn markers_flush_and_are_reported() {
        let (mut p, mut rx, _) = processor(LogFilter::default());
        p.on_line("Nov 28 22:51:01 d Runner[1] <Notice>: a", now());
        assert_eq!(
            p.on_line("[disconnected:abc]", now()),
            LineKind::Marker(Marker::Disconnected)
        );
        assert_eq!(drain(&mut rx).len(), 1);
        assert!(!p.has_pending());
    }

    #[test]
    fn oversized_messages_are_capped() {
        let (mut p, mut rx, _) = processor(LogFilter::default());
        p.on_line("Nov 28 22:51:01 d Runner[1] <Notice>: a", now());
        let chunk = "x".repeat(1024);
        for _ in 0..100 {
            p.on_line(&chunk, now());
        }
        p.flush(false);
        let AppEvent::Syslog(e) = &drain(&mut rx)[0] else {
            panic!("expected syslog");
        };
        assert!(e.message.len() <= MAX_MESSAGE_BYTES);
        assert!(p.stats().dropped > 0);
    }

    #[test]
    fn filter_controls_syslog_but_audio_follows_process_scope() {
        let (mut p, mut rx, _) = processor(LogFilter {
            process: Some("Runner".into()),
            pattern: Some("^never$".into()),
            min_level: None,
        });
        p.on_line(
            "Nov 28 22:51:01 d Runner[1] <Notice>: Peak (dB): -12.4",
            now(),
        );
        p.on_line(
            "Nov 28 22:51:01 d SpringBoard[2] <Notice>: Peak (dB): -1",
            now(),
        );
        p.flush(false);
        let events = drain(&mut rx);
        assert_eq!(events.len(), 1, "{events:?}");
        let AppEvent::AudioTelemetry(f) = &events[0] else {
            panic!("expected audio frame");
        };
        assert_eq!(f.peak_db, Some(-12.4));
        assert_eq!(f.threshold_db, Some(-30.0));
        assert_eq!(f.source, "Runner");
    }

    #[test]
    fn reconnect_policy_doubles_and_caps() {
        let p = ReconnectPolicy::default();
        let mut d = p.initial_delay;
        let mut seen = vec![d];
        for _ in 0..10 {
            d = p.next_delay(d);
            seen.push(d);
        }
        assert_eq!(seen[1], Duration::from_millis(500));
        assert_eq!(seen[2], Duration::from_secs(1));
        assert_eq!(*seen.last().unwrap(), Duration::from_secs(10));
        assert!(seen.windows(2).all(|w| w[1] >= w[0]));
        assert_eq!(p.next_delay(Duration::MAX), Duration::from_secs(10));
    }

    #[test]
    fn command_spec_shape() {
        let s = syslog_command("idevicesyslog", None);
        assert_eq!(s.args, vec!["--no-colors"]);
        let s = syslog_command("idevicesyslog", Some("00008110-001"));
        assert_eq!(s.args, vec!["--no-colors", "-u", "00008110-001"]);
        let s = syslog_command("idevicesyslog", Some("  "));
        assert_eq!(s.args, vec!["--no-colors"]);
    }

    #[test]
    fn excerpt_truncates_on_char_boundary() {
        let long = "é".repeat(MAX_STDERR_EXCERPT + 10);
        let e = excerpt(&long);
        assert!(e.ends_with('…'));
        assert_eq!(e.chars().count(), MAX_STDERR_EXCERPT + 1);
    }
}
