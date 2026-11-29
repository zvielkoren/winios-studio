//! Terminal presentation: colors, progress bars, output sinks and pure formatting
//! helpers shared by every command.
//!
//! All formatting functions are pure (they take a [`Palette`] that decides whether
//! ANSI styling is emitted) so they can be unit-tested deterministically.

use std::collections::VecDeque;
use std::fmt::Display;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Local, Utc};
use console::Style;
use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};
use regex::Regex;
use winios_core::{
    AudioTelemetryFrame, BuildStage, CheckStatus, DoctorCheck, LogLevel, MirrorState, MirrorStatus,
    SyslogEntry, VmPhase, VmState, VmTelemetry,
};

// ---------------------------------------------------------------------------
// Palette
// ---------------------------------------------------------------------------

/// Semantic color of a piece of text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tone {
    /// Default terminal color.
    Normal,
    /// Red: failures, errors, faults.
    Error,
    /// Yellow: warnings.
    Warning,
    /// Green: success.
    Success,
    /// Cyan/blue accent: in-progress, headings.
    Accent,
    /// Dimmed: secondary details, verbose output.
    Dim,
}

/// Decides whether ANSI styling is emitted. Cheap to copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    enabled: bool,
}

impl Palette {
    /// A palette that styles text when `enabled` is true.
    pub fn new(enabled: bool) -> Self {
        Self { enabled }
    }

    /// A palette that never emits ANSI escapes.
    pub fn plain() -> Self {
        Self::new(false)
    }

    /// Whether styling is enabled.
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// The `console` style for a tone, honouring [`Palette::enabled`].
    pub fn style(&self, tone: Tone) -> Style {
        let s = Style::new();
        let s = match tone {
            Tone::Normal => s,
            Tone::Error => s.red(),
            Tone::Warning => s.yellow(),
            Tone::Success => s.green(),
            Tone::Accent => s.cyan(),
            Tone::Dim => s.dim(),
        };
        s.force_styling(self.enabled)
    }

    /// Paint `text` with `tone`.
    pub fn paint(&self, tone: Tone, text: impl Display) -> String {
        self.style(tone).apply_to(text).to_string()
    }

    /// Bold text.
    pub fn bold(&self, text: impl Display) -> String {
        Style::new()
            .bold()
            .force_styling(self.enabled)
            .apply_to(text)
            .to_string()
    }

    /// Style used for regex match highlights.
    pub fn highlight(&self, text: impl Display) -> String {
        Style::new()
            .black()
            .on_yellow()
            .bold()
            .force_styling(self.enabled)
            .apply_to(text)
            .to_string()
    }
}

// ---------------------------------------------------------------------------
// Output sink / Ui handle
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum Sink {
    /// Real stdout / stderr.
    Terminal,
    /// In-memory capture (tests).
    Captured {
        stdout: Mutex<String>,
        stderr: Mutex<String>,
    },
}

#[derive(Debug)]
struct UiInner {
    multi: MultiProgress,
    sink: Sink,
    palette: Palette,
    interactive: bool,
    progress: bool,
}

/// Handle to the terminal: primary output (stdout), status output (stderr) and
/// progress bars. Cheap to clone.
///
/// Every write goes through [`MultiProgress::suspend`] so progress bars are never
/// garbled by interleaved output.
#[derive(Debug, Clone)]
pub struct Ui {
    inner: Arc<UiInner>,
}

impl Ui {
    /// Real terminal output. Progress bars are drawn only when stderr is a TTY;
    /// interactive prompts are only offered when stdin and stderr are TTYs.
    pub fn terminal(color: bool) -> Self {
        use std::io::IsTerminal;
        let stderr_tty = io::stderr().is_terminal();
        let stdin_tty = io::stdin().is_terminal();
        console::set_colors_enabled(color);
        console::set_colors_enabled_stderr(color);
        let multi = if stderr_tty {
            MultiProgress::with_draw_target(ProgressDrawTarget::stderr())
        } else {
            MultiProgress::with_draw_target(ProgressDrawTarget::hidden())
        };
        Self {
            inner: Arc::new(UiInner {
                multi,
                sink: Sink::Terminal,
                palette: Palette::new(color),
                interactive: stdin_tty && stderr_tty,
                progress: stderr_tty,
            }),
        }
    }

    /// In-memory output for tests: no colors, no progress bars, never interactive.
    pub fn captured() -> Self {
        Self {
            inner: Arc::new(UiInner {
                multi: MultiProgress::with_draw_target(ProgressDrawTarget::hidden()),
                sink: Sink::Captured {
                    stdout: Mutex::new(String::new()),
                    stderr: Mutex::new(String::new()),
                },
                palette: Palette::plain(),
                interactive: false,
                progress: false,
            }),
        }
    }

    /// Active palette.
    pub fn palette(&self) -> Palette {
        self.inner.palette
    }

    /// Whether interactive prompts can be shown.
    pub fn is_interactive(&self) -> bool {
        self.inner.interactive
    }

    /// Whether progress bars are drawn.
    pub fn progress_enabled(&self) -> bool {
        self.inner.progress
    }

    /// The shared progress-bar container (also used by the tracing writer).
    pub fn multi(&self) -> &MultiProgress {
        &self.inner.multi
    }

    /// Print a line of primary output to stdout.
    pub fn println(&self, line: impl AsRef<str>) {
        self.write_line(line.as_ref(), false);
    }

    /// Print a line of status output to stderr.
    pub fn eprintln(&self, line: impl AsRef<str>) {
        self.write_line(line.as_ref(), true);
    }

    /// Print a green `✔ message` status line (stderr).
    pub fn success(&self, message: impl Display) {
        let p = self.palette();
        self.eprintln(format!("{} {message}", p.paint(Tone::Success, "✔")));
    }

    /// Print a yellow `⚠ message` status line (stderr).
    pub fn warn(&self, message: impl Display) {
        let p = self.palette();
        self.eprintln(format!(
            "{} {}",
            p.paint(Tone::Warning, "⚠"),
            p.paint(Tone::Warning, message)
        ));
    }

    /// Print a red `✖ message` status line (stderr).
    pub fn error(&self, message: impl Display) {
        let p = self.palette();
        self.eprintln(format!(
            "{} {}",
            p.paint(Tone::Error, "✖"),
            p.paint(Tone::Error, message)
        ));
    }

    /// Print a dimmed informational line (stderr).
    pub fn note(&self, message: impl Display) {
        let p = self.palette();
        self.eprintln(p.paint(Tone::Dim, message));
    }

    fn write_line(&self, line: &str, stderr: bool) {
        match &self.inner.sink {
            Sink::Captured {
                stdout,
                stderr: err,
            } => {
                let target = if stderr { err } else { stdout };
                let mut buf = match target.lock() {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
                buf.push_str(line);
                buf.push('\n');
            }
            Sink::Terminal => {
                let write = || {
                    // Errors (e.g. a closed pipe when piping into `head`) are ignored
                    // on purpose: output loss must never crash the CLI.
                    if stderr {
                        let mut out = io::stderr().lock();
                        let _ = writeln!(out, "{line}");
                        let _ = out.flush();
                    } else {
                        let mut out = io::stdout().lock();
                        let _ = writeln!(out, "{line}");
                        let _ = out.flush();
                    }
                };
                if self.inner.progress {
                    self.inner.multi.suspend(write);
                } else {
                    write();
                }
            }
        }
    }

    /// Everything printed to stdout so far (captured mode only; empty otherwise).
    pub fn captured_stdout(&self) -> String {
        self.captured_text(false)
    }

    /// Everything printed to stderr so far (captured mode only; empty otherwise).
    pub fn captured_stderr(&self) -> String {
        self.captured_text(true)
    }

    fn captured_text(&self, stderr: bool) -> String {
        match &self.inner.sink {
            Sink::Captured {
                stdout,
                stderr: err,
            } => {
                let target = if stderr { err } else { stdout };
                match target.lock() {
                    Ok(g) => g.clone(),
                    Err(poisoned) => poisoned.into_inner().clone(),
                }
            }
            Sink::Terminal => String::new(),
        }
    }

    /// A steadily ticking spinner (hidden when progress is disabled).
    pub fn spinner(&self, message: impl Into<String>) -> ProgressBar {
        if !self.inner.progress {
            return ProgressBar::hidden();
        }
        let pb = self.inner.multi.add(ProgressBar::new_spinner());
        pb.set_style(spinner_style());
        pb.set_message(message.into());
        pb.enable_steady_tick(Duration::from_millis(100));
        pb
    }

    /// A percentage bar with `len` steps (hidden when progress is disabled).
    pub fn bar(&self, len: u64, message: impl Into<String>) -> ProgressBar {
        if !self.inner.progress {
            return ProgressBar::hidden();
        }
        let pb = self.inner.multi.add(ProgressBar::new(len));
        pb.set_style(bar_style());
        pb.set_message(message.into());
        pb.enable_steady_tick(Duration::from_millis(120));
        pb
    }

    /// Ask a yes/no question on stderr; returns `false` when not interactive.
    pub async fn confirm(&self, question: &str) -> anyhow::Result<bool> {
        if !self.inner.interactive {
            return Ok(false);
        }
        let multi = self.inner.multi.clone();
        let prompt = format!("{question} [y/N] ");
        let answer = tokio::task::spawn_blocking(move || -> io::Result<String> {
            multi.suspend(|| {
                let mut err = io::stderr().lock();
                write!(err, "{prompt}")?;
                err.flush()?;
                drop(err);
                let mut line = String::new();
                io::stdin().read_line(&mut line)?;
                Ok(line)
            })
        })
        .await??;
        Ok(parse_yes(&answer))
    }
}

/// Spinner style: `⠋ message`.
pub fn spinner_style() -> ProgressStyle {
    ProgressStyle::with_template("{spinner:.cyan} {msg}")
        .unwrap_or_else(|_| ProgressStyle::default_spinner())
        .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", "✔"])
}

/// Bar style: `⠋ [██████░░░░]  42% message`.
pub fn bar_style() -> ProgressStyle {
    ProgressStyle::with_template("{spinner:.cyan} [{bar:28.cyan/blue}] {percent:>3}% {msg}")
        .unwrap_or_else(|_| ProgressStyle::default_bar())
        .progress_chars("█▉▊▋▌▍▎▏ ")
        .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", "✔"])
}

/// Interpret a typed answer to a yes/no prompt.
pub fn parse_yes(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

// ---------------------------------------------------------------------------
// Tracing writer
// ---------------------------------------------------------------------------

/// `tracing_subscriber` writer that prints to stderr without corrupting progress bars.
#[derive(Debug, Clone)]
pub struct ProgressAwareWriter {
    multi: Option<MultiProgress>,
}

impl ProgressAwareWriter {
    /// Writer that suspends `multi` while printing (or plain stderr when `None`).
    pub fn new(multi: Option<MultiProgress>) -> Self {
        Self { multi }
    }
}

/// Buffers one formatted tracing event and emits it on drop.
#[derive(Debug)]
pub struct BufferedEventWriter {
    buf: Vec<u8>,
    multi: Option<MultiProgress>,
}

impl Write for BufferedEventWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for BufferedEventWriter {
    fn drop(&mut self) {
        if self.buf.is_empty() {
            return;
        }
        let buf = std::mem::take(&mut self.buf);
        let emit = move || {
            let mut err = io::stderr().lock();
            let _ = err.write_all(&buf);
            let _ = err.flush();
        };
        match &self.multi {
            Some(m) => m.suspend(emit),
            None => emit(),
        }
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for ProgressAwareWriter {
    type Writer = BufferedEventWriter;

    fn make_writer(&'a self) -> Self::Writer {
        BufferedEventWriter {
            buf: Vec::with_capacity(256),
            multi: self.multi.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Generic helpers
// ---------------------------------------------------------------------------

/// Collapse whitespace/newlines so multi-line tool output fits on one row.
pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Right-pad `text` to `width` visible columns.
pub fn pad(text: &str, width: usize) -> String {
    let w = console::measure_text_width(text);
    if w >= width {
        text.to_string()
    } else {
        format!("{text}{}", " ".repeat(width - w))
    }
}

/// Human readable binary size (`1.5 GiB`).
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// Human readable duration (`850 ms`, `12.3 s`, `2m 05s`).
pub fn human_duration(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        format!("{:.1} s", ms as f64 / 1000.0)
    } else {
        let secs = ms / 1000;
        format!("{}m {:02}s", secs / 60, secs % 60)
    }
}

/// `HH:MM:SS.mmm` in local time.
pub fn clock(ts: &DateTime<Utc>) -> String {
    ts.with_timezone(&Local).format("%H:%M:%S%.3f").to_string()
}

// ---------------------------------------------------------------------------
// Doctor
// ---------------------------------------------------------------------------

/// Symbol for a check status.
pub fn status_symbol(status: CheckStatus) -> &'static str {
    match status {
        CheckStatus::Pass => "✔",
        CheckStatus::Warn => "⚠",
        CheckStatus::Fail => "✖",
        CheckStatus::Skipped => "○",
    }
}

/// Tone for a check status.
pub fn status_tone(status: CheckStatus) -> Tone {
    match status {
        CheckStatus::Pass => Tone::Success,
        CheckStatus::Warn => Tone::Warning,
        CheckStatus::Fail => Tone::Error,
        CheckStatus::Skipped => Tone::Dim,
    }
}

/// Counts per status.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DoctorSummary {
    /// Passed checks.
    pub pass: usize,
    /// Warnings.
    pub warn: usize,
    /// Failures.
    pub fail: usize,
    /// Skipped checks.
    pub skipped: usize,
}

impl DoctorSummary {
    /// Tally `checks`.
    pub fn of(checks: &[DoctorCheck]) -> Self {
        let mut s = Self::default();
        for c in checks {
            match c.status {
                CheckStatus::Pass => s.pass += 1,
                CheckStatus::Warn => s.warn += 1,
                CheckStatus::Fail => s.fail += 1,
                CheckStatus::Skipped => s.skipped += 1,
            }
        }
        s
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Render the doctor results as an aligned table with fix hints.
pub fn format_doctor_table(checks: &[DoctorCheck], palette: Palette) -> String {
    let mut out = String::new();
    if checks.is_empty() {
        out.push_str(&palette.paint(Tone::Warning, "No environment checks were run."));
        out.push('\n');
        return out;
    }
    let name_width = checks
        .iter()
        .map(|c| console::measure_text_width(&c.name))
        .max()
        .unwrap_or(0)
        .clamp(8, 40);
    for check in checks {
        let tone = status_tone(check.status);
        let symbol = palette.paint(tone, status_symbol(check.status));
        let name = pad(&check.name, name_width);
        let name = if check.status == CheckStatus::Fail {
            palette.paint(Tone::Error, name)
        } else {
            palette.bold(name)
        };
        let detail = one_line(&check.detail);
        let detail = if detail.is_empty() {
            String::new()
        } else {
            format!("  {}", palette.paint(Tone::Dim, detail))
        };
        out.push_str(&format!("  {symbol}  {name}{detail}\n"));
        if matches!(check.status, CheckStatus::Fail | CheckStatus::Warn) {
            let indent = " ".repeat(5);
            if let Some(hint) = check.fix_hint.as_deref().filter(|h| !h.trim().is_empty()) {
                out.push_str(&format!(
                    "{indent}{} {}\n",
                    palette.paint(Tone::Accent, "↳ fix:"),
                    one_line(hint)
                ));
            }
            if check.auto_fixable {
                out.push_str(&format!(
                    "{indent}{}\n",
                    palette.paint(Tone::Dim, "↳ can be fixed automatically by `winios setup`")
                ));
            }
        }
    }
    out
}

/// One-line summary: `3 passed · 1 warning · 1 failed`.
pub fn format_doctor_summary(summary: DoctorSummary, palette: Palette) -> String {
    let mut parts = vec![palette.paint(Tone::Success, plural(summary.pass, "passed", "passed"))];
    if summary.warn > 0 {
        parts.push(palette.paint(Tone::Warning, plural(summary.warn, "warning", "warnings")));
    }
    if summary.fail > 0 {
        parts.push(palette.paint(Tone::Error, plural(summary.fail, "failed", "failed")));
    }
    if summary.skipped > 0 {
        parts.push(palette.paint(Tone::Dim, plural(summary.skipped, "skipped", "skipped")));
    }
    parts.join(" · ")
}

/// `doctor` exit code: 1 if any check failed.
pub fn doctor_exit_code(checks: &[DoctorCheck]) -> u8 {
    if checks.iter().any(|c| c.status == CheckStatus::Fail) {
        1
    } else {
        0
    }
}

// ---------------------------------------------------------------------------
// Syslog
// ---------------------------------------------------------------------------

/// Color of a syslog level: Fault/Error red, Warning yellow, Notice default, Info/Debug dim.
pub fn level_tone(level: LogLevel) -> Tone {
    match level {
        LogLevel::Fault | LogLevel::Error => Tone::Error,
        LogLevel::Warning => Tone::Warning,
        LogLevel::Notice => Tone::Normal,
        LogLevel::Info | LogLevel::Debug => Tone::Dim,
    }
}

/// Short display tag for a level.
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

/// Split `text` into `(segment, is_match)` pieces for regex highlighting.
/// Empty matches are ignored; concatenating the segments yields `text`.
pub fn highlight_segments<'a>(text: &'a str, re: &Regex) -> Vec<(&'a str, bool)> {
    let mut out = Vec::new();
    let mut last = 0;
    for m in re.find_iter(text) {
        if m.start() == m.end() {
            continue;
        }
        if m.start() > last {
            out.push((&text[last..m.start()], false));
        }
        out.push((m.as_str(), true));
        last = m.end();
    }
    if last < text.len() || out.is_empty() {
        out.push((&text[last..], false));
    }
    out
}

/// Render a syslog entry: `12:00:01.123 Notice  Runner[412] (com.app) message`.
pub fn format_syslog_entry(
    entry: &SyslogEntry,
    highlight: Option<&Regex>,
    palette: Palette,
) -> String {
    let tone = level_tone(entry.level);
    let time = palette.paint(Tone::Dim, clock(&entry.timestamp));
    let tag = palette.paint(tone, pad(level_tag(entry.level), 7));
    let mut proc_part = entry.process.clone();
    if let Some(pid) = entry.pid {
        proc_part.push_str(&format!("[{pid}]"));
    }
    let proc_part = palette.bold(proc_part);
    let subsystem = entry
        .subsystem
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| format!(" {}", palette.paint(Tone::Dim, format!("({s})"))))
        .unwrap_or_default();
    let message = match highlight {
        Some(re) => highlight_segments(&entry.message, re)
            .into_iter()
            .map(|(seg, hit)| {
                if hit {
                    palette.highlight(seg)
                } else {
                    palette.paint(tone, seg)
                }
            })
            .collect::<String>(),
        None => palette.paint(tone, &entry.message),
    };
    format!("{time} {tag} {proc_part}{subsystem} {message}")
}

// ---------------------------------------------------------------------------
// Audio meter
// ---------------------------------------------------------------------------

/// Meter glyphs from quietest to loudest.
pub const METER_GLYPHS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// Bottom of the meter scale.
pub const METER_FLOOR_DB: f32 = -60.0;

/// Map a dB value onto `0..=7` (−60 dB → 0, 0 dB → 7). NaN maps to 0.
pub fn meter_level(db: f32) -> usize {
    if db.is_nan() {
        return 0;
    }
    let clamped = db.clamp(METER_FLOOR_DB, 0.0);
    let ratio = (clamped - METER_FLOOR_DB) / -METER_FLOOR_DB;
    let idx = (ratio * (METER_GLYPHS.len() - 1) as f32).round();
    (idx.max(0.0) as usize).min(METER_GLYPHS.len() - 1)
}

/// Single meter glyph for a peak level.
pub fn meter_glyph(db: f32) -> char {
    METER_GLYPHS[meter_level(db)]
}

/// Horizontal bar of `width` cells for a dB value (`█████░░░░░`).
pub fn meter_bar(db: f32, width: usize) -> String {
    let ratio = if db.is_nan() {
        0.0
    } else {
        (db.clamp(METER_FLOOR_DB, 0.0) - METER_FLOOR_DB) / -METER_FLOOR_DB
    };
    let filled = ((ratio * width as f32).round() as usize).min(width);
    format!("{}{}", "█".repeat(filled), "░".repeat(width - filled))
}

fn fmt_db(label: &str, value: Option<f32>) -> Option<String> {
    value.map(|v| format!("{label} {v:>6.1} dB"))
}

/// Rolling dB sparkline + per-frame readout for `winios logs --audio`.
#[derive(Debug, Clone)]
pub struct AudioMeter {
    history: VecDeque<(usize, bool)>,
    capacity: usize,
}

impl AudioMeter {
    /// Meter remembering the last `capacity` peaks.
    pub fn new(capacity: usize) -> Self {
        Self {
            history: VecDeque::with_capacity(capacity.max(1)),
            capacity: capacity.max(1),
        }
    }

    /// Current sparkline (uncolored glyphs, oldest first).
    pub fn sparkline(&self) -> String {
        self.history
            .iter()
            .map(|(lvl, transient)| {
                if *transient {
                    '▲'
                } else {
                    METER_GLYPHS[*lvl]
                }
            })
            .collect()
    }

    fn push(&mut self, level: usize, transient: bool) {
        if self.history.len() == self.capacity {
            self.history.pop_front();
        }
        self.history.push_back((level, transient));
    }

    /// Feed a frame and render one display line.
    pub fn render(&mut self, frame: &AudioTelemetryFrame, palette: Palette) -> String {
        let time = palette.paint(Tone::Dim, clock(&frame.timestamp));
        if frame.peak_db.is_none() && frame.transient.is_none() {
            if let Some(counter) = &frame.counter {
                return format!(
                    "{time}  {} {} = {}",
                    palette.paint(Tone::Accent, "#"),
                    counter.name,
                    palette.bold(counter.value)
                );
            }
        }
        if let Some(t) = &frame.transient {
            let lvl = t
                .magnitude_db
                .or(frame.peak_db)
                .map(meter_level)
                .unwrap_or(METER_GLYPHS.len() - 1);
            self.push(lvl, true);
        } else if let Some(peak) = frame.peak_db {
            self.push(meter_level(peak), false);
        }
        let spark: String = self
            .history
            .iter()
            .map(|(lvl, transient)| {
                if *transient {
                    palette.paint(Tone::Error, '▲')
                } else {
                    let tone = if *lvl >= METER_GLYPHS.len() - 1 {
                        Tone::Error
                    } else if *lvl >= 5 {
                        Tone::Warning
                    } else {
                        Tone::Success
                    };
                    palette.paint(tone, METER_GLYPHS[*lvl])
                }
            })
            .collect();
        let spark_pad = " ".repeat(self.capacity.saturating_sub(self.history.len()));
        let mut fields: Vec<String> = Vec::new();
        if let Some(peak) = frame.peak_db {
            let over = frame.threshold_db.is_some_and(|t| peak >= t);
            let text = format!(
                "{} {}",
                meter_bar(peak, 12),
                fmt_db("peak", Some(peak)).unwrap_or_default()
            );
            fields.push(if peak >= -1.0 {
                palette.paint(Tone::Error, text)
            } else if over {
                palette.bold(text)
            } else {
                text
            });
        }
        fields.extend(
            [
                fmt_db("rms", frame.rms_db),
                fmt_db("floor", frame.noise_floor_db),
                fmt_db("thr", frame.threshold_db),
            ]
            .into_iter()
            .flatten()
            .map(|f| palette.paint(Tone::Dim, f)),
        );
        if let Some(counter) = &frame.counter {
            fields.push(format!("{}={}", counter.name, counter.value));
        }
        if let Some(t) = &frame.transient {
            let mut marker = format!("▲ CLICK {}", t.label);
            if let Some(m) = t.magnitude_db {
                marker.push_str(&format!(" ({m:.1} dB)"));
            }
            fields.push(palette.paint(Tone::Error, palette.bold(marker.trim_end())));
        }
        format!("{time}  {spark}{spark_pad}  {}", fields.join("  "))
    }
}

// ---------------------------------------------------------------------------
// VM
// ---------------------------------------------------------------------------

/// Display label for a VM phase.
pub fn vm_phase_label(phase: VmPhase) -> &'static str {
    match phase {
        VmPhase::NotInstalled => "Not installed",
        VmPhase::Downloading => "Downloading",
        VmPhase::Stopped => "Stopped",
        VmPhase::Starting => "Starting",
        VmPhase::Booting => "Booting macOS",
        VmPhase::Running => "Running",
        VmPhase::Stopping => "Stopping",
        VmPhase::Error => "Error",
    }
}

/// Tone for a VM phase.
pub fn vm_phase_tone(phase: VmPhase) -> Tone {
    match phase {
        VmPhase::Running => Tone::Success,
        VmPhase::Downloading | VmPhase::Starting | VmPhase::Booting | VmPhase::Stopping => {
            Tone::Accent
        }
        VmPhase::NotInstalled | VmPhase::Stopped => Tone::Dim,
        VmPhase::Error => Tone::Error,
    }
}

/// `● Running — message`.
pub fn format_vm_state(state: &VmState, palette: Palette) -> String {
    let tone = vm_phase_tone(state.phase);
    let mut s = format!(
        "{} {}",
        palette.paint(tone, "●"),
        palette.paint(tone, vm_phase_label(state.phase))
    );
    if let Some(msg) = state.message.as_deref().filter(|m| !m.trim().is_empty()) {
        s.push_str(&format!(" — {}", one_line(msg)));
    }
    s
}

/// `CPU 45.3% │ MEM 6.0 GiB / 12.0 GiB (50%) │ NET ↓1.0 MiB ↑512 B │ PIDs 42`.
pub fn format_telemetry(t: &VmTelemetry) -> String {
    let mem = if t.mem_limit_bytes > 0 {
        let pct = t.mem_used_bytes as f64 * 100.0 / t.mem_limit_bytes as f64;
        format!(
            "{} / {} ({pct:.0}%)",
            human_bytes(t.mem_used_bytes),
            human_bytes(t.mem_limit_bytes)
        )
    } else {
        human_bytes(t.mem_used_bytes)
    };
    format!(
        "CPU {:.1}% │ MEM {mem} │ NET ↓{} ↑{} │ PIDs {}",
        t.cpu_percent,
        human_bytes(t.net_rx_bytes),
        human_bytes(t.net_tx_bytes),
        t.pids
    )
}

// ---------------------------------------------------------------------------
// Build
// ---------------------------------------------------------------------------

/// Display label for a build stage.
pub fn stage_label(stage: BuildStage) -> &'static str {
    match stage {
        BuildStage::Queued => "Queued",
        BuildStage::SyncingSources => "Syncing sources",
        BuildStage::ResolvingDependencies => "Resolving dependencies",
        BuildStage::Compiling => "Compiling",
        BuildStage::Linking => "Linking",
        BuildStage::Archiving => "Archiving",
        BuildStage::Exporting => "Exporting IPA",
        BuildStage::Signing => "Signing",
        BuildStage::Deploying => "Deploying",
        BuildStage::Completed => "Completed",
        BuildStage::Failed => "Failed",
        BuildStage::Cancelled => "Cancelled",
    }
}

/// Approximate overall percentage for a stage when the pipeline reports none.
pub fn stage_percent(stage: BuildStage) -> u64 {
    if stage == BuildStage::Completed {
        return 100;
    }
    match BuildStage::ORDER.iter().position(|s| *s == stage) {
        Some(idx) => (idx as u64 * 100) / BuildStage::ORDER.len() as u64,
        None => 0,
    }
}

/// Classify a build log line: compiler errors red, warnings yellow, rest dim.
pub fn classify_build_line(line: &str) -> Tone {
    let l = line.trim_start().to_ascii_lowercase();
    if l.starts_with("error")
        || l.contains("error:")
        || l.contains("** build failed **")
        || l.contains("** archive failed **")
        || l.starts_with("fatal")
        || l.contains("exception:")
    {
        Tone::Error
    } else if l.starts_with("warning") || l.contains("warning:") {
        Tone::Warning
    } else {
        Tone::Dim
    }
}

// ---------------------------------------------------------------------------
// Mirror
// ---------------------------------------------------------------------------

/// Live mirror status line.
pub fn format_mirror_status(
    status: &MirrorStatus,
    measured_fps: Option<f32>,
    palette: Palette,
) -> String {
    let (tone, label) = match status.state {
        MirrorState::Idle => (Tone::Dim, "Idle"),
        MirrorState::Connecting => (Tone::Accent, "Connecting"),
        MirrorState::Streaming => (Tone::Success, "Streaming"),
        MirrorState::Error => (Tone::Error, "Error"),
    };
    let mut parts = vec![format!(
        "{} {}",
        palette.paint(tone, "●"),
        palette.paint(tone, label)
    )];
    if status.width > 0 && status.height > 0 {
        parts.push(format!("{}×{}", status.width, status.height));
    }
    if status.state == MirrorState::Streaming {
        let fps = measured_fps.filter(|f| *f > 0.0).unwrap_or(status.fps);
        parts.push(format!("{fps:.1} fps"));
        if let Some(lat) = status.latency_ms {
            parts.push(format!("{lat:.0} ms"));
        }
    }
    if let Some(msg) = status.message.as_deref().filter(|m| !m.trim().is_empty()) {
        let msg = one_line(msg);
        parts.push(if status.state == MirrorState::Error {
            palette.paint(Tone::Error, msg)
        } else {
            palette.paint(Tone::Dim, msg)
        });
    }
    parts.join("  ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use winios_core::{AudioCounter, TransientEvent};

    fn check(id: &str, status: CheckStatus, hint: Option<&str>, auto: bool) -> DoctorCheck {
        DoctorCheck {
            id: id.into(),
            name: id.to_uppercase(),
            status,
            detail: format!("{id} detail\nsecond line"),
            fix_hint: hint.map(Into::into),
            auto_fixable: auto,
        }
    }

    #[test]
    fn palette_plain_emits_no_escapes() {
        let p = Palette::plain();
        assert_eq!(p.paint(Tone::Error, "x"), "x");
        assert_eq!(p.bold("x"), "x");
        assert_eq!(p.highlight("x"), "x");
        let c = Palette::new(true);
        assert!(c.paint(Tone::Error, "x").contains("\u{1b}["));
        assert!(c.enabled());
    }

    #[test]
    fn doctor_table_layout() {
        let checks = vec![
            check("wsl2", CheckStatus::Pass, None, false),
            check(
                "docker",
                CheckStatus::Fail,
                Some("Install Docker Desktop"),
                true,
            ),
            check("usbipd", CheckStatus::Warn, None, false),
            check(
                "kvm",
                CheckStatus::Skipped,
                Some("ignored for skipped"),
                false,
            ),
        ];
        let table = format_doctor_table(&checks, Palette::plain());
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines[0], "  ✔  WSL2      wsl2 detail second line");
        assert_eq!(lines[1], "  ✖  DOCKER    docker detail second line");
        assert_eq!(lines[2], "     ↳ fix: Install Docker Desktop");
        assert_eq!(
            lines[3],
            "     ↳ can be fixed automatically by `winios setup`"
        );
        assert_eq!(lines[4], "  ⚠  USBIPD    usbipd detail second line");
        assert_eq!(lines[5], "  ○  KVM       kvm detail second line");
        assert_eq!(lines.len(), 6);
        assert!(format_doctor_table(&[], Palette::plain()).contains("No environment checks"));
    }

    #[test]
    fn doctor_summary_and_exit_code() {
        let ok = vec![
            check("a", CheckStatus::Pass, None, false),
            check("b", CheckStatus::Warn, None, false),
        ];
        assert_eq!(doctor_exit_code(&ok), 0);
        let s = DoctorSummary::of(&ok);
        assert_eq!(
            s,
            DoctorSummary {
                pass: 1,
                warn: 1,
                fail: 0,
                skipped: 0
            }
        );
        assert_eq!(
            format_doctor_summary(s, Palette::plain()),
            "1 passed · 1 warning"
        );
        let bad = vec![
            check("a", CheckStatus::Fail, None, false),
            check("b", CheckStatus::Fail, None, false),
        ];
        assert_eq!(doctor_exit_code(&bad), 1);
        assert_eq!(
            format_doctor_summary(DoctorSummary::of(&bad), Palette::plain()),
            "0 passed · 2 failed"
        );
        assert_eq!(doctor_exit_code(&[]), 0);
    }

    #[test]
    fn level_colors() {
        assert_eq!(level_tone(LogLevel::Fault), Tone::Error);
        assert_eq!(level_tone(LogLevel::Error), Tone::Error);
        assert_eq!(level_tone(LogLevel::Warning), Tone::Warning);
        assert_eq!(level_tone(LogLevel::Notice), Tone::Normal);
        assert_eq!(level_tone(LogLevel::Info), Tone::Dim);
        assert_eq!(level_tone(LogLevel::Debug), Tone::Dim);
    }

    #[test]
    fn highlight_segments_split() {
        let re = Regex::new(r"-?\d+\.\d").unwrap();
        let segs = highlight_segments("Peak (dB): -12.4 then 3.0", &re);
        assert_eq!(
            segs,
            vec![
                ("Peak (dB): ", false),
                ("-12.4", true),
                (" then ", false),
                ("3.0", true)
            ]
        );
        let none = Regex::new("zzz").unwrap();
        assert_eq!(highlight_segments("abc", &none), vec![("abc", false)]);
        let empty = Regex::new("x*").unwrap();
        assert_eq!(highlight_segments("abc", &empty), vec![("abc", false)]);
        assert_eq!(highlight_segments("", &none), vec![("", false)]);
    }

    fn entry(level: LogLevel) -> SyslogEntry {
        SyslogEntry {
            seq: 1,
            timestamp: Utc.with_ymd_and_hms(2026, 11, 28, 10, 0, 0).unwrap(),
            device_name: "iPhone".into(),
            process: "Runner".into(),
            subsystem: Some("com.example".into()),
            pid: Some(412),
            level,
            message: "Peak (dB): -12.4".into(),
        }
    }

    #[test]
    fn syslog_line_format() {
        let e = entry(LogLevel::Notice);
        let line = format_syslog_entry(&e, None, Palette::plain());
        let time = clock(&e.timestamp);
        assert_eq!(
            line,
            format!("{time} Notice  Runner[412] (com.example) Peak (dB): -12.4")
        );
        let colored = format_syslog_entry(
            &entry(LogLevel::Error),
            Some(&Regex::new("Peak").unwrap()),
            Palette::new(true),
        );
        assert!(colored.contains("\u{1b}["));
        assert!(console::strip_ansi_codes(&colored).ends_with("Peak (dB): -12.4"));
    }

    #[test]
    fn db_meter_mapping() {
        assert_eq!(meter_level(-100.0), 0);
        assert_eq!(meter_level(-60.0), 0);
        assert_eq!(meter_level(0.0), 7);
        assert_eq!(meter_level(12.0), 7);
        assert_eq!(meter_level(-30.0), 4); // 3.5 rounds to 4
        assert_eq!(meter_level(f32::NAN), 0);
        assert_eq!(meter_glyph(-60.0), '▁');
        assert_eq!(meter_glyph(0.0), '█');
        assert_eq!(meter_bar(-30.0, 10), "█████░░░░░");
        assert_eq!(meter_bar(0.0, 4), "████");
        assert_eq!(meter_bar(-90.0, 4), "░░░░");
    }

    fn frame(peak: Option<f32>) -> AudioTelemetryFrame {
        AudioTelemetryFrame {
            seq: 1,
            timestamp: Utc.with_ymd_and_hms(2026, 11, 28, 10, 0, 0).unwrap(),
            peak_db: peak,
            rms_db: None,
            noise_floor_db: None,
            threshold_db: Some(-30.0),
            transient: None,
            counter: None,
            source: "Runner".into(),
        }
    }

    #[test]
    fn audio_meter_renders_history_and_clicks() {
        let mut meter = AudioMeter::new(3);
        let p = Palette::plain();
        let l1 = meter.render(&frame(Some(-60.0)), p);
        assert!(l1.contains("peak  -60.0 dB"), "{l1}");
        assert!(l1.contains("thr  -30.0 dB"));
        meter.render(&frame(Some(0.0)), p);
        let mut click = frame(Some(-6.0));
        click.transient = Some(TransientEvent {
            label: "onset".into(),
            magnitude_db: Some(-6.0),
        });
        let l3 = meter.render(&click, p);
        assert!(l3.contains("▲ CLICK onset (-6.0 dB)"), "{l3}");
        assert_eq!(meter.sparkline(), "▁█▲");
        meter.render(&frame(Some(-30.0)), p);
        assert_eq!(meter.sparkline(), "█▲▅");
        let mut counter = frame(None);
        counter.counter = Some(AudioCounter {
            name: "onsets".into(),
            value: 7,
        });
        let lc = meter.render(&counter, p);
        assert!(lc.ends_with("# onsets = 7"), "{lc}");
    }

    #[test]
    fn telemetry_and_bytes() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(1536), "1.5 KiB");
        assert_eq!(human_bytes(12 * 1024 * 1024 * 1024), "12.0 GiB");
        let t = VmTelemetry {
            timestamp: Utc::now(),
            cpu_percent: 45.25,
            mem_used_bytes: 6 * 1024 * 1024 * 1024,
            mem_limit_bytes: 12 * 1024 * 1024 * 1024,
            net_rx_bytes: 1024 * 1024,
            net_tx_bytes: 512,
            pids: 42,
        };
        assert_eq!(
            format_telemetry(&t),
            "CPU 45.2% │ MEM 6.0 GiB / 12.0 GiB (50%) │ NET ↓1.0 MiB ↑512 B │ PIDs 42"
        );
        assert_eq!(human_duration(850), "850 ms");
        assert_eq!(human_duration(12_340), "12.3 s");
        assert_eq!(human_duration(125_000), "2m 05s");
    }

    #[test]
    fn vm_state_format() {
        let s = VmState {
            phase: VmPhase::Running,
            message: Some("ssh ready".into()),
        };
        assert_eq!(
            format_vm_state(&s, Palette::plain()),
            "● Running — ssh ready"
        );
        let s = VmState {
            phase: VmPhase::Stopped,
            message: None,
        };
        assert_eq!(format_vm_state(&s, Palette::plain()), "● Stopped");
    }

    #[test]
    fn build_line_classification_and_stages() {
        assert_eq!(
            classify_build_line("lib/main.dart:3:1: Error: Expected ';'"),
            Tone::Error
        );
        assert_eq!(
            classify_build_line("error: unable to find module"),
            Tone::Error
        );
        assert_eq!(classify_build_line("** BUILD FAILED **"), Tone::Error);
        assert_eq!(
            classify_build_line("ld: warning: directory not found"),
            Tone::Warning
        );
        assert_eq!(classify_build_line("Running pod install..."), Tone::Dim);
        assert_eq!(stage_percent(BuildStage::Queued), 0);
        assert_eq!(stage_percent(BuildStage::Completed), 100);
        assert!(stage_percent(BuildStage::Compiling) > stage_percent(BuildStage::SyncingSources));
        assert_eq!(stage_percent(BuildStage::Failed), 0);
        assert_eq!(stage_label(BuildStage::Exporting), "Exporting IPA");
    }

    #[test]
    fn mirror_status_line() {
        let st = MirrorStatus {
            state: MirrorState::Streaming,
            fps: 59.94,
            width: 1170,
            height: 2532,
            latency_ms: Some(34.2),
            message: None,
        };
        assert_eq!(
            format_mirror_status(&st, None, Palette::plain()),
            "● Streaming  1170×2532  59.9 fps  34 ms"
        );
        assert_eq!(
            format_mirror_status(&st, Some(30.0), Palette::plain()),
            "● Streaming  1170×2532  30.0 fps  34 ms"
        );
        let err = MirrorStatus {
            state: MirrorState::Error,
            fps: 0.0,
            width: 0,
            height: 0,
            latency_ms: None,
            message: Some("UxPlay\nnot found".into()),
        };
        assert_eq!(
            format_mirror_status(&err, None, Palette::plain()),
            "● Error  UxPlay not found"
        );
    }

    #[test]
    fn yes_parsing_and_helpers() {
        assert!(parse_yes("y\n"));
        assert!(parse_yes(" YES "));
        assert!(!parse_yes(""));
        assert!(!parse_yes("nope"));
        assert_eq!(one_line("a\n  b\tc "), "a b c");
        assert_eq!(pad("ab", 4), "ab  ");
        assert_eq!(pad("abcdef", 4), "abcdef");
    }

    #[test]
    fn captured_ui_collects_output() {
        let ui = Ui::captured();
        ui.println("out");
        ui.eprintln("err");
        ui.success("done");
        assert_eq!(ui.captured_stdout(), "out\n");
        assert_eq!(ui.captured_stderr(), "err\n✔ done\n");
        assert!(!ui.is_interactive());
        assert!(!ui.progress_enabled());
        assert!(ui.spinner("x").is_hidden());
    }
}
