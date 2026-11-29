//! Structured progress parsing for `flutter build ipa` and `xcodebuild` output.
//!
//! Everything in this module is pure (no IO, no clocks): [`ProgressParser`] turns
//! raw tool output lines into [`ParsedLine`]s (stage hints, diagnostics, artifact
//! hints) and [`ProgressTracker`] folds stage hints into a monotonic
//! stage + overall-percent estimate that respects
//! [`BuildStage::can_transition_to`].

use std::collections::HashSet;

use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use winios_core::BuildStage;

/// Maximum number of diagnostics retained by a [`DiagnosticCollector`].
pub const MAX_DIAGNOSTICS: usize = 500;

/// Severity of a compiler / tool diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiagnosticSeverity {
    /// A hard error that fails the build.
    Error,
    /// A warning.
    Warning,
    /// An informational note attached to a previous diagnostic.
    Note,
}

impl DiagnosticSeverity {
    fn from_word(word: &str) -> Option<Self> {
        match word.to_ascii_lowercase().as_str() {
            "error" | "fatal error" => Some(Self::Error),
            "warning" => Some(Self::Warning),
            "note" | "context" => Some(Self::Note),
            _ => None,
        }
    }
}

/// A compiler / tool diagnostic extracted from build output.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildDiagnostic {
    /// File as reported by the tool (remote macOS path or workspace-relative path).
    pub file: Option<String>,
    /// 1-based line number.
    pub line: Option<u32>,
    /// 1-based column number.
    pub column: Option<u32>,
    pub severity: DiagnosticSeverity,
    pub message: String,
    /// The same file mapped back onto the Windows host project, when it lies inside
    /// the synced remote workspace. Filled in by the pipeline, not by the parser.
    #[serde(default)]
    pub host_file: Option<std::path::PathBuf>,
}

impl BuildDiagnostic {
    fn new(severity: DiagnosticSeverity, message: impl Into<String>) -> Self {
        Self {
            file: None,
            line: None,
            column: None,
            severity,
            message: message.into(),
            host_file: None,
        }
    }

    /// `file:line:col: severity: message` style rendering.
    pub fn render(&self) -> String {
        let sev = match self.severity {
            DiagnosticSeverity::Error => "error",
            DiagnosticSeverity::Warning => "warning",
            DiagnosticSeverity::Note => "note",
        };
        match (&self.file, self.line, self.column) {
            (Some(f), Some(l), Some(c)) => format!("{f}:{l}:{c}: {sev}: {}", self.message),
            (Some(f), Some(l), None) => format!("{f}:{l}: {sev}: {}", self.message),
            (Some(f), None, _) => format!("{f}: {sev}: {}", self.message),
            _ => format!("{sev}: {}", self.message),
        }
    }
}

/// Everything learned from one output line.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ParsedLine {
    /// Stage this line indicates the build has reached (may be behind the current
    /// stage; the [`ProgressTracker`] ignores backwards hints).
    pub stage: Option<BuildStage>,
    /// Fraction (0.0..=1.0) of the hinted stage that is complete, when known.
    pub stage_fraction: Option<f32>,
    /// The line is one compilation unit (`CompileSwift`, `CompileC`, ...).
    pub compile_step: bool,
    /// Short human-readable description for progress messages.
    pub message: Option<String>,
    /// Diagnostics completed by this line (zero, one or two).
    pub diagnostics: Vec<BuildDiagnostic>,
    /// `.ipa` file announced by the tool.
    pub ipa_path: Option<String>,
    /// Directory containing the exported `.ipa` announced by the tool.
    pub ipa_dir: Option<String>,
    /// Bundle identifier announced by the tool (`Archiving com.example.app...`).
    pub bundle_id: Option<String>,
    /// The line is a definitive failure marker (`** ARCHIVE FAILED **`, ...).
    pub failure: bool,
    /// The line is a definitive success marker (`** ARCHIVE SUCCEEDED **`, ...).
    pub success: bool,
}

static RE_CLANG_DIAG: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(r"^(.+?):(\d+):(?:(\d+):)? (fatal error|error|warning|note): (.*)$").ok()
});
static RE_DART_DIAG: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"^(.+?\.dart):(\d+):(\d+): (Error|Warning|Context): (.*)$").ok());
static RE_TOOL_DIAG: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(r"^(?:([A-Za-z][\w.+-]*): )?(fatal error|error|warning|note): (.*)$").ok()
});
static RE_FLUTTER_XCODE_DIAG: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"^(.+?) \(Xcode\): (.*)$").ok());
static RE_BARE_LOCATION: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"^(/[^:]+|[A-Za-z]:\\[^:]+):(\d+):(\d+)$").ok());
static RE_ARCHIVING_BUNDLE: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"^Archiving ([A-Za-z0-9][A-Za-z0-9.\-]*[A-Za-z0-9])\.\.\.").ok());
static RE_BUILT_IPA_DIR: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"Built IPA to (\S+?)\.?(?:\s|$)").ok());
static RE_BUILT_IPA_FILE: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"Built (\S+\.ipa)\b").ok());

fn caps<'a>(re: &'a Lazy<Option<Regex>>, line: &'a str) -> Option<regex::Captures<'a>> {
    re.as_ref().and_then(|r| r.captures(line))
}

/// Strip leading decorations flutter adds (`✓`, `└─`, `[   +12 ms]`, whitespace).
fn strip_decorations(line: &str) -> &str {
    let mut s = line.trim();
    // `flutter -v` timestamp prefix: `[  +23 ms] ` or `[        ] `.
    if s.starts_with('[') {
        if let Some(end) = s.find("] ") {
            let inner = &s[1..end];
            if inner
                .chars()
                .all(|c| c.is_ascii_digit() || c == '+' || c == ' ' || c == 'm' || c == 's')
            {
                s = s[end + 2..].trim_start();
            }
        }
    }
    s.trim_start_matches(['✓', '└', '─', '├', '│', '•', '√'])
        .trim_start()
}

/// First whitespace-separated token after the xcodebuild step name.
fn step_target(rest: &str) -> &str {
    rest.split_whitespace().next().unwrap_or("")
}

/// `true` when `path` is the main `.app` bundle (not a framework or extension).
fn is_main_app_path(path: &str) -> bool {
    path.contains(".app") && !path.contains(".framework") && !path.contains(".appex")
}

fn last_path_component(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// Stateful (multi-line diagnostics) but otherwise pure line parser covering both
/// `flutter build ipa` and raw `xcodebuild` output.
#[derive(Debug, Default, Clone)]
pub struct ProgressParser {
    /// A `Swift Compiler Error (Xcode): msg` diagnostic waiting for the location
    /// line that flutter prints right after it.
    pending: Option<BuildDiagnostic>,
}

impl ProgressParser {
    /// New parser.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse one raw output line.
    pub fn feed(&mut self, raw: &str) -> ParsedLine {
        let line = strip_decorations(raw);
        let mut out = ParsedLine::default();

        if let Some(mut pending) = self.pending.take() {
            if let Some(c) = caps(&RE_BARE_LOCATION, line) {
                pending.file = Some(c[1].to_string());
                pending.line = c[2].parse().ok();
                pending.column = c[3].parse().ok();
                out.diagnostics.push(pending);
                return out;
            }
            out.diagnostics.push(pending);
        }

        if line.is_empty() {
            return out;
        }

        self.classify_stage(line, &mut out);
        self.classify_diagnostic(line, &mut out);
        out
    }

    /// Flush any pending multi-line diagnostic (call once the stream ends).
    pub fn finish(&mut self) -> Option<BuildDiagnostic> {
        self.pending.take()
    }

    fn classify_stage(&mut self, line: &str, out: &mut ParsedLine) {
        // --- xcodebuild markers -------------------------------------------------
        match line {
            "** ARCHIVE SUCCEEDED **" => {
                out.stage = Some(BuildStage::Archiving);
                out.stage_fraction = Some(1.0);
                out.success = true;
                out.message = Some("Archive succeeded".into());
                return;
            }
            "** EXPORT SUCCEEDED **" => {
                out.stage = Some(BuildStage::Exporting);
                out.stage_fraction = Some(1.0);
                out.success = true;
                out.message = Some("Export succeeded".into());
                return;
            }
            "** BUILD SUCCEEDED **" | "** CLEAN SUCCEEDED **" => {
                out.success = true;
                return;
            }
            "** ARCHIVE FAILED **"
            | "** EXPORT FAILED **"
            | "** BUILD FAILED **"
            | "** CLEAN FAILED **" => {
                out.failure = true;
                out.message = Some(line.trim_matches('*').trim().to_string());
                return;
            }
            _ => {}
        }

        // --- xcodebuild build steps --------------------------------------------
        let (step, rest) = line.split_once(' ').unwrap_or((line, ""));
        match step {
            "CompileSwift"
            | "SwiftCompile"
            | "CompileSwiftSources"
            | "CompileC"
            | "CompileAssetCatalog"
            | "CompileAssetCatalogVariant"
            | "CompileStoryboard"
            | "CompileXIB"
            | "CompileMetal"
            | "CompileCoreMLModel"
            | "SwiftDriver"
            | "SwiftEmitModule"
            | "ProcessInfoPlistFile"
            | "ProcessPCH"
            | "CpResource"
            | "CopyPNGFile"
            | "LinkStoryboards"
            | "PhaseScriptExecution" => {
                out.stage = Some(BuildStage::Compiling);
                out.compile_step = matches!(
                    step,
                    "CompileSwift"
                        | "SwiftCompile"
                        | "CompileC"
                        | "CompileAssetCatalog"
                        | "CompileStoryboard"
                        | "CompileXIB"
                        | "CompileMetal"
                );
                let file = rest
                    .split_whitespace()
                    .find(|t| t.contains('/') || t.contains('.'))
                    .map(last_path_component)
                    .unwrap_or("");
                out.message = Some(if file.is_empty() {
                    step.to_string()
                } else {
                    format!("{step} {file}")
                });
                return;
            }
            "Ld" | "Libtool" => {
                let target = step_target(rest);
                if is_main_app_path(target) {
                    out.stage = Some(BuildStage::Linking);
                    out.message = Some(format!("Linking {}", last_path_component(target)));
                } else {
                    // Framework / pod links interleave with compilation.
                    out.stage = Some(BuildStage::Compiling);
                    out.message = Some(format!("Linking {}", last_path_component(target)));
                }
                return;
            }
            "CodeSign"
            | "GenerateDSYMFile"
            | "Touch"
            | "CopySwiftLibs"
            | "Validate"
            | "RegisterExecutionPolicyException" => {
                let target = step_target(rest);
                if target.ends_with(".app") || target.ends_with(".app.dSYM") {
                    out.stage = Some(BuildStage::Archiving);
                    out.stage_fraction = Some(0.5);
                    out.message = Some(format!("{step} {}", last_path_component(target)));
                }
                return;
            }
            _ => {}
        }

        // --- flutter build ipa -------------------------------------------------
        if let Some(c) = caps(&RE_ARCHIVING_BUNDLE, line) {
            out.bundle_id = Some(c[1].to_string());
            out.message = Some(line.trim_end_matches('.').to_string());
            return;
        }
        if line.starts_with("Running pod install") {
            out.stage = Some(BuildStage::ResolvingDependencies);
            out.message = Some("Running pod install".into());
            return;
        }
        if line.starts_with("Resolving dependencies") || line.starts_with("Got dependencies") {
            out.stage = Some(BuildStage::ResolvingDependencies);
            out.message = Some("Resolving Dart dependencies".into());
            return;
        }
        if line.starts_with("Running Xcode build") {
            out.stage = Some(BuildStage::Compiling);
            out.stage_fraction = Some(0.1);
            out.message = Some("Running Xcode build".into());
            return;
        }
        if line.starts_with("Building App.framework") || line.starts_with("Compiling lib/") {
            out.stage = Some(BuildStage::Compiling);
            out.message = Some("Building App.framework".into());
            return;
        }
        if line.starts_with("Compiling, linking and signing") {
            out.stage = Some(BuildStage::Linking);
            out.stage_fraction = Some(1.0);
            out.message = Some("Compiled, linked and signed".into());
            return;
        }
        if line.starts_with("Xcode archive done") {
            out.stage = Some(BuildStage::Archiving);
            out.stage_fraction = Some(1.0);
            out.success = true;
            out.message = Some("Xcode archive done".into());
            return;
        }
        if line.starts_with("Building ") && line.contains(" IPA") {
            out.stage = Some(BuildStage::Exporting);
            out.stage_fraction = Some(0.2);
            out.message = Some(line.split("...").next().unwrap_or(line).trim().to_string());
            return;
        }
        if let Some(c) = caps(&RE_BUILT_IPA_FILE, line) {
            out.stage = Some(BuildStage::Exporting);
            out.stage_fraction = Some(1.0);
            out.success = true;
            out.ipa_path = Some(c[1].to_string());
            out.message = Some("IPA built".into());
            return;
        }
        if let Some(c) = caps(&RE_BUILT_IPA_DIR, line) {
            out.stage = Some(BuildStage::Exporting);
            out.stage_fraction = Some(1.0);
            out.success = true;
            out.ipa_dir = Some(c[1].trim_end_matches('.').to_string());
            out.message = Some("IPA built".into());
            return;
        }
        if line.starts_with("Encountered error while archiving")
            || line.starts_with("Encountered error while building")
            || line.contains("version solving failed")
            || line.starts_with("Error: Pod install failed")
            || line.starts_with("Error running pod install")
        {
            out.failure = true;
            out.message = Some(line.to_string());
        }
    }

    fn classify_diagnostic(&mut self, line: &str, out: &mut ParsedLine) {
        // Xcode "The following build commands failed:" summary lines repeat
        // earlier errors; they are not diagnostics themselves.
        if let Some(c) = caps(&RE_DART_DIAG, line) {
            if let Some(sev) = DiagnosticSeverity::from_word(&c[4]) {
                out.diagnostics.push(BuildDiagnostic {
                    file: Some(c[1].to_string()),
                    line: c[2].parse().ok(),
                    column: c[3].parse().ok(),
                    severity: sev,
                    message: c[5].trim().to_string(),
                    host_file: None,
                });
            }
            return;
        }
        if let Some(c) = caps(&RE_CLANG_DIAG, line) {
            let file = &c[1];
            // Avoid treating `clang: error: ...` or flutter's `X (Xcode): ...`
            // wrappers (both handled below) as a file.
            if !file.contains(" (Xcode)")
                && (!file.contains(' ') || file.contains('/') || file.contains('\\'))
            {
                if let Some(sev) = DiagnosticSeverity::from_word(&c[4]) {
                    out.diagnostics.push(BuildDiagnostic {
                        file: Some(file.to_string()),
                        line: c[2].parse().ok(),
                        column: c.get(3).and_then(|m| m.as_str().parse().ok()),
                        severity: sev,
                        message: c[5].trim().to_string(),
                        host_file: None,
                    });
                    return;
                }
            }
        }
        if let Some(c) = caps(&RE_FLUTTER_XCODE_DIAG, line) {
            let category = c[1].to_ascii_lowercase();
            let message = c[2].trim();
            if message.is_empty() {
                return;
            }
            let sev = if category.contains("warning") {
                DiagnosticSeverity::Warning
            } else if category.contains("note") {
                DiagnosticSeverity::Note
            } else {
                DiagnosticSeverity::Error
            };
            // `Error (Xcode): /path/file.swift:3:4: error: msg` carries its location inline.
            if let Some(inner) = caps(&RE_CLANG_DIAG, message) {
                out.diagnostics.push(BuildDiagnostic {
                    file: Some(inner[1].to_string()),
                    line: inner[2].parse().ok(),
                    column: inner.get(3).and_then(|m| m.as_str().parse().ok()),
                    severity: DiagnosticSeverity::from_word(&inner[4]).unwrap_or(sev),
                    message: inner[5].trim().to_string(),
                    host_file: None,
                });
            } else {
                self.pending = Some(BuildDiagnostic::new(sev, message));
            }
            return;
        }
        if let Some(rest) = line.strip_prefix("ld: ") {
            if let Some(w) = rest.strip_prefix("warning: ") {
                out.diagnostics
                    .push(BuildDiagnostic::new(DiagnosticSeverity::Warning, w.trim()));
            } else {
                out.diagnostics.push(BuildDiagnostic::new(
                    DiagnosticSeverity::Error,
                    format!("ld: {}", rest.trim()),
                ));
            }
            return;
        }
        if let Some(c) = caps(&RE_TOOL_DIAG, line) {
            if let Some(sev) = DiagnosticSeverity::from_word(&c[2]) {
                let message = match c.get(1) {
                    Some(tool) => format!("{}: {}", tool.as_str(), c[3].trim()),
                    None => c[3].trim().to_string(),
                };
                out.diagnostics.push(BuildDiagnostic::new(sev, message));
            }
        }
    }
}

/// Identity of a diagnostic for de-duplication: (file, line, column, message).
type DiagnosticKey = (Option<String>, Option<u32>, Option<u32>, String);

/// De-duplicating, bounded diagnostic store (xcodebuild repeats errors in its
/// final summary).
#[derive(Debug, Default, Clone)]
pub struct DiagnosticCollector {
    seen: HashSet<DiagnosticKey>,
    items: Vec<BuildDiagnostic>,
}

impl DiagnosticCollector {
    /// Empty collector.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a diagnostic; returns `true` if it was new and retained.
    pub fn push(&mut self, d: BuildDiagnostic) -> bool {
        if self.items.len() >= MAX_DIAGNOSTICS {
            return false;
        }
        let key = (d.file.clone(), d.line, d.column, d.message.clone());
        if self.seen.insert(key) {
            self.items.push(d);
            true
        } else {
            false
        }
    }

    /// All retained diagnostics in order of appearance.
    pub fn items(&self) -> &[BuildDiagnostic] {
        &self.items
    }

    /// Only the errors.
    pub fn errors(&self) -> impl Iterator<Item = &BuildDiagnostic> {
        self.items
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Error)
    }

    /// Number of errors.
    pub fn error_count(&self) -> usize {
        self.errors().count()
    }

    /// Consume into the retained diagnostics.
    pub fn into_items(self) -> Vec<BuildDiagnostic> {
        self.items
    }
}

/// Overall-percent band `[start, end)` assigned to each stage.
pub fn stage_band(stage: BuildStage) -> (f32, f32) {
    match stage {
        BuildStage::Queued => (0.0, 0.0),
        BuildStage::SyncingSources => (0.0, 10.0),
        BuildStage::ResolvingDependencies => (10.0, 25.0),
        BuildStage::Compiling => (25.0, 70.0),
        BuildStage::Linking => (70.0, 80.0),
        BuildStage::Archiving => (80.0, 90.0),
        BuildStage::Exporting => (90.0, 99.0),
        BuildStage::Signing => (99.0, 99.0),
        BuildStage::Deploying => (99.0, 99.0),
        BuildStage::Completed => (100.0, 100.0),
        BuildStage::Failed | BuildStage::Cancelled => (0.0, 0.0),
    }
}

/// Compile steps at which the compiling band is half full (asymptotic estimate).
const COMPILE_HALF_STEPS: f32 = 150.0;

/// A change the pipeline should publish as `AppEvent::BuildProgress`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProgressUpdate {
    pub stage: BuildStage,
    pub percent: Option<f32>,
    pub message: String,
}

/// Folds stage hints into a monotonic stage + overall percent.
///
/// Only forward transitions allowed by [`BuildStage::can_transition_to`] are
/// applied; percent never decreases. Updates are emitted on every stage change
/// and whenever the percent grows by at least one point.
#[derive(Debug, Clone)]
pub struct ProgressTracker {
    stage: BuildStage,
    percent: f32,
    last_published_percent: f32,
    compile_steps: u32,
}

impl Default for ProgressTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl ProgressTracker {
    /// Tracker starting at [`BuildStage::Queued`], 0 %.
    pub fn new() -> Self {
        Self {
            stage: BuildStage::Queued,
            percent: 0.0,
            last_published_percent: 0.0,
            compile_steps: 0,
        }
    }

    /// Current stage.
    pub fn stage(&self) -> BuildStage {
        self.stage
    }

    /// Current overall percent estimate.
    pub fn percent(&self) -> f32 {
        self.percent
    }

    /// Number of compile steps seen so far.
    pub fn compile_steps(&self) -> u32 {
        self.compile_steps
    }

    /// Explicitly move to `stage`. Returns `None` if the transition is not allowed
    /// (or is a no-op), otherwise the update to publish.
    pub fn transition(
        &mut self,
        stage: BuildStage,
        message: impl Into<String>,
    ) -> Option<ProgressUpdate> {
        if stage == self.stage || !self.stage.can_transition_to(stage) {
            return None;
        }
        self.stage = stage;
        let percent = match stage {
            BuildStage::Failed | BuildStage::Cancelled => None,
            _ => {
                self.percent = self.percent.max(stage_band(stage).0);
                Some(self.percent)
            }
        };
        if let Some(p) = percent {
            self.last_published_percent = p;
        }
        Some(ProgressUpdate {
            stage,
            percent,
            message: message.into(),
        })
    }

    /// Apply a parsed line. Backwards stage hints are ignored.
    pub fn apply(&mut self, parsed: &ParsedLine) -> Option<ProgressUpdate> {
        let mut stage_changed = None;
        if let Some(hint) = parsed.stage {
            if hint != self.stage && !hint.is_terminal() && self.stage.can_transition_to(hint) {
                let msg = parsed
                    .message
                    .clone()
                    .unwrap_or_else(|| format!("{hint:?}"));
                stage_changed = self.transition(hint, msg);
            }
        }
        if parsed.compile_step {
            self.compile_steps = self.compile_steps.saturating_add(1);
        }

        // Percent within the current stage.
        let (start, end) = stage_band(self.stage);
        let mut candidate = self.percent;
        if parsed.stage == Some(self.stage) || stage_changed.is_some() {
            if let Some(f) = parsed.stage_fraction {
                candidate = candidate.max(start + (end - start) * f.clamp(0.0, 1.0));
            }
        }
        if self.stage == BuildStage::Compiling && self.compile_steps > 0 {
            let n = self.compile_steps as f32;
            candidate = candidate.max(start + (end - start) * (n / (n + COMPILE_HALF_STEPS)));
        }
        self.percent = candidate.min(100.0);

        if let Some(mut update) = stage_changed {
            update.percent = Some(self.percent);
            self.last_published_percent = self.percent;
            return Some(update);
        }
        if self.percent - self.last_published_percent >= 1.0 {
            self.last_published_percent = self.percent;
            return Some(ProgressUpdate {
                stage: self.stage,
                percent: Some((self.percent * 10.0).round() / 10.0),
                message: parsed
                    .message
                    .clone()
                    .unwrap_or_else(|| format!("{:?}", self.stage)),
            });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLUTTER_OK: &str = include_str!("../tests/fixtures/flutter_build_ipa.log");
    const FLUTTER_ERR: &str = include_str!("../tests/fixtures/flutter_build_ipa_error.log");
    const XCODE_OK: &str = include_str!("../tests/fixtures/xcodebuild_archive.log");
    const XCODE_ERR: &str = include_str!("../tests/fixtures/xcodebuild_archive_error.log");
    const XCODE_EXPORT: &str = include_str!("../tests/fixtures/xcodebuild_export.log");

    fn parse_all(text: &str) -> (Vec<ParsedLine>, Vec<BuildDiagnostic>) {
        let mut p = ProgressParser::new();
        let mut lines = Vec::new();
        let mut c = DiagnosticCollector::new();
        for l in text.lines() {
            let parsed = p.feed(l);
            for d in &parsed.diagnostics {
                c.push(d.clone());
            }
            lines.push(parsed);
        }
        if let Some(d) = p.finish() {
            c.push(d);
        }
        (lines, c.into_items())
    }

    fn stages_through_tracker(text: &str) -> Vec<BuildStage> {
        let mut p = ProgressParser::new();
        let mut t = ProgressTracker::new();
        t.transition(BuildStage::SyncingSources, "sync");
        t.transition(BuildStage::ResolvingDependencies, "deps");
        let mut seen = vec![];
        for l in text.lines() {
            if let Some(u) = t.apply(&p.feed(l)) {
                if seen.last() != Some(&u.stage) {
                    seen.push(u.stage);
                }
            }
        }
        seen
    }

    #[test]
    fn flutter_success_log_stage_sequence() {
        let stages = stages_through_tracker(FLUTTER_OK);
        assert_eq!(
            stages,
            vec![
                BuildStage::Compiling,
                BuildStage::Linking,
                BuildStage::Archiving,
                BuildStage::Exporting
            ]
        );
    }

    #[test]
    fn flutter_success_log_hints() {
        let (lines, diags) = parse_all(FLUTTER_OK);
        assert_eq!(
            lines.iter().find_map(|l| l.bundle_id.clone()).as_deref(),
            Some("com.example.winiosDemo")
        );
        assert_eq!(
            lines.iter().find_map(|l| l.ipa_dir.clone()).as_deref(),
            Some("/Users/user/winios-shared/workspace/build/ios/ipa")
        );
        assert!(lines
            .iter()
            .any(|l| l.stage == Some(BuildStage::ResolvingDependencies)));
        assert!(!lines.iter().any(|l| l.failure));
        assert!(diags
            .iter()
            .all(|d| d.severity != DiagnosticSeverity::Error));
    }

    #[test]
    fn flutter_error_log_diagnostics() {
        let (lines, diags) = parse_all(FLUTTER_ERR);
        assert!(lines.iter().any(|l| l.failure));
        let swift = diags
            .iter()
            .find(|d| d.message.contains("Cannot find 'FlutterPluginRegistrant'"))
            .expect("swift diag");
        assert_eq!(swift.severity, DiagnosticSeverity::Error);
        assert_eq!(
            swift.file.as_deref(),
            Some("/Users/user/winios-shared/workspace/ios/Runner/AppDelegate.swift")
        );
        assert_eq!(swift.line, Some(11));
        assert_eq!(swift.column, Some(5));

        let dart = diags
            .iter()
            .find(|d| d.file.as_deref() == Some("lib/main.dart"))
            .expect("dart diag");
        assert_eq!(dart.line, Some(42));
        assert_eq!(dart.column, Some(13));
        assert_eq!(dart.severity, DiagnosticSeverity::Error);

        let linker = diags
            .iter()
            .find(|d| d.message.starts_with("Linker command failed"))
            .expect("linker diag without location");
        assert!(linker.file.is_none());
    }

    #[test]
    fn xcode_success_log_stage_sequence_and_compile_count() {
        let stages = stages_through_tracker(XCODE_OK);
        assert_eq!(
            stages,
            vec![
                BuildStage::Compiling,
                BuildStage::Linking,
                BuildStage::Archiving
            ]
        );
        let mut p = ProgressParser::new();
        let n = XCODE_OK.lines().filter(|l| p.feed(l).compile_step).count();
        assert!(n >= 5, "compile steps: {n}");
        let mut p = ProgressParser::new();
        assert!(XCODE_OK.lines().any(|l| p.feed(l).success));
    }

    #[test]
    fn xcode_error_log_diagnostics_deduplicated() {
        let (lines, diags) = parse_all(XCODE_ERR);
        assert!(lines.iter().any(|l| l.failure));
        let errors: Vec<_> = diags
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Error)
            .collect();
        let swift = errors
            .iter()
            .find(|d| d.message == "cannot find 'undefinedSymbol' in scope")
            .expect("swift error");
        assert_eq!(
            swift.file.as_deref(),
            Some("/Users/user/winios-shared/workspace/Demo/ContentView.swift")
        );
        assert_eq!((swift.line, swift.column), (Some(17), Some(9)));
        // repeated in summary but only stored once
        assert_eq!(
            errors
                .iter()
                .filter(|d| d.message == "cannot find 'undefinedSymbol' in scope")
                .count(),
            1
        );
        assert!(
            diags
                .iter()
                .any(|d| d.severity == DiagnosticSeverity::Warning
                    && d.message.contains("deprecated"))
        );
        assert!(diags.iter().any(|d| d.severity == DiagnosticSeverity::Note));
        assert!(errors
            .iter()
            .any(|d| d.message.starts_with("ld: library not found")));
        assert!(errors.iter().any(|d| d.message
            == "clang: linker command failed with exit code 1 (use -v to see invocation)"));
        assert!(errors
            .iter()
            .any(|d| d.message.starts_with("No profiles for")));
    }

    #[test]
    fn xcode_export_log() {
        let (lines, diags) = parse_all(XCODE_EXPORT);
        assert!(lines
            .iter()
            .any(|l| l.success && l.stage == Some(BuildStage::Exporting)));
        assert!(diags.is_empty());
    }

    #[test]
    fn individual_lines() {
        let mut p = ProgressParser::new();
        let l = p.feed("CompileSwift normal arm64 /Users/u/ws/Demo/App.swift (in target 'Demo' from project 'Demo')");
        assert_eq!(l.stage, Some(BuildStage::Compiling));
        assert!(l.compile_step);
        assert_eq!(l.message.as_deref(), Some("CompileSwift App.swift"));

        let l = p.feed("Ld /Users/u/Library/Developer/Xcode/DerivedData/Demo/Build/Intermediates.noindex/ArchiveIntermediates/Demo/InstallationBuildProductsLocation/Applications/Demo.app/Demo normal (in target 'Demo' from project 'Demo')");
        assert_eq!(l.stage, Some(BuildStage::Linking));
        let l = p.feed("Ld /x/Build/Products/Release-iphoneos/Alamofire/Alamofire.framework/Alamofire normal (in target 'Alamofire' from project 'Pods')");
        assert_eq!(l.stage, Some(BuildStage::Compiling));
        let l = p.feed("CodeSign /x/Applications/Demo.app (in target 'Demo' from project 'Demo')");
        assert_eq!(l.stage, Some(BuildStage::Archiving));
        let l =
            p.feed("CodeSign /x/Alamofire.framework (in target 'Alamofire' from project 'Pods')");
        assert_eq!(l.stage, None);
        let l = p.feed("ProcessInfoPlistFile /x/Demo.app/Info.plist /y/Info.plist");
        assert_eq!(l.stage, Some(BuildStage::Compiling));
        assert!(!l.compile_step);

        let l = p.feed("✓ Built build/ios/ipa/Runner.ipa (17.9MB)");
        assert_eq!(l.ipa_path.as_deref(), Some("build/ios/ipa/Runner.ipa"));
        let l = p.feed("Built IPA to /Users/u/ws/build/ios/ipa.");
        assert_eq!(l.ipa_dir.as_deref(), Some("/Users/u/ws/build/ios/ipa"));
        let l =
            p.feed("[  +12 ms] Running pod install...                                   1,234ms");
        assert_eq!(l.stage, Some(BuildStage::ResolvingDependencies));
        let l = p.feed("Building App.framework for arm64...");
        assert_eq!(l.stage, Some(BuildStage::Compiling));
        let l = p.feed("Building ad-hoc IPA...");
        assert_eq!(l.stage, Some(BuildStage::Exporting));
        assert_eq!(l.message.as_deref(), Some("Building ad-hoc IPA"));
    }

    #[test]
    fn diagnostic_variants() {
        let mut p = ProgressParser::new();
        let d = &p.feed("/a/b.m:3: warning: implicit conversion").diagnostics[0];
        assert_eq!((d.line, d.column), (Some(3), None));
        assert_eq!(d.severity, DiagnosticSeverity::Warning);

        let d = &p
            .feed("/a/b.h:1:10: fatal error: 'Foo.h' file not found")
            .diagnostics[0];
        assert_eq!(d.severity, DiagnosticSeverity::Error);

        let d = &p
            .feed("xcodebuild: error: Unable to find a destination matching")
            .diagnostics[0];
        assert_eq!(
            d.message,
            "xcodebuild: Unable to find a destination matching"
        );
        assert!(d.file.is_none());

        let d = &p
            .feed("ld: warning: object file was built for newer iOS version")
            .diagnostics[0];
        assert_eq!(d.severity, DiagnosticSeverity::Warning);

        // pending flutter diagnostic followed by an unrelated line
        assert!(p
            .feed("Lexical or Preprocessor Issue (Xcode): 'Foo.h' file not found")
            .diagnostics
            .is_empty());
        let l = p.feed("Encountered error while archiving for device.");
        assert_eq!(l.diagnostics.len(), 1);
        assert!(l.diagnostics[0].file.is_none());
        assert!(l.failure);

        // pending flushed by finish()
        p.feed("Swift Compiler Warning (Xcode): Will never be executed");
        let d = p.finish().unwrap();
        assert_eq!(d.severity, DiagnosticSeverity::Warning);
        assert!(p.finish().is_none());

        // inline location in flutter-style
        let d = &p
            .feed("Error (Xcode): /ws/ios/Runner/X.swift:5:7: error: boom")
            .diagnostics[0];
        assert_eq!(d.file.as_deref(), Some("/ws/ios/Runner/X.swift"));
        assert_eq!(d.message, "boom");

        // plain log lines are not diagnostics
        assert!(p
            .feed("note this is not a diagnostic")
            .diagnostics
            .is_empty());
        assert!(p.feed("Resolving dependencies...").diagnostics.is_empty());
    }

    #[test]
    fn render_diagnostic() {
        let mut d = BuildDiagnostic::new(DiagnosticSeverity::Error, "boom");
        assert_eq!(d.render(), "error: boom");
        d.file = Some("a.swift".into());
        d.line = Some(1);
        d.column = Some(2);
        assert_eq!(d.render(), "a.swift:1:2: error: boom");
    }

    #[test]
    fn tracker_is_monotonic_and_respects_state_machine() {
        let mut t = ProgressTracker::new();
        assert!(t.transition(BuildStage::Queued, "noop").is_none());
        assert!(t.transition(BuildStage::Compiling, "c").is_some());
        assert!(t.transition(BuildStage::SyncingSources, "back").is_none());
        let mut last = t.percent();
        let mut p = ProgressParser::new();
        for i in 0..400 {
            let parsed = p.feed(&format!(
                "CompileC /ws/f{i}.o /ws/f{i}.m normal arm64 objective-c"
            ));
            t.apply(&parsed);
            assert!(t.percent() >= last);
            assert!(t.percent() < 70.0);
            last = t.percent();
        }
        assert_eq!(t.compile_steps(), 400);
        // backwards hint ignored
        t.apply(&p.feed("Running pod install..."));
        assert_eq!(t.stage(), BuildStage::Compiling);
        let u = t.apply(&p.feed("** ARCHIVE SUCCEEDED **")).unwrap();
        assert_eq!(u.stage, BuildStage::Archiving);
        assert_eq!(u.percent, Some(90.0));
        let u = t.transition(BuildStage::Completed, "done").unwrap();
        assert_eq!(u.percent, Some(100.0));
        assert!(t.transition(BuildStage::Failed, "late").is_none());
    }

    #[test]
    fn tracker_throttles_updates() {
        let mut t = ProgressTracker::new();
        t.transition(BuildStage::Compiling, "c");
        let mut p = ProgressParser::new();
        let updates = (0..1000)
            .filter_map(|i| t.apply(&p.feed(&format!("CompileSwift normal arm64 /ws/f{i}.swift"))))
            .count();
        // ~45 percentage points of band reachable → far fewer updates than lines
        assert!(updates > 10 && updates < 60, "updates: {updates}");
    }

    #[test]
    fn failed_transition_has_no_percent() {
        let mut t = ProgressTracker::new();
        let u = t.transition(BuildStage::Failed, "x").unwrap();
        assert_eq!(u.percent, None);
    }

    #[test]
    fn collector_caps() {
        let mut c = DiagnosticCollector::new();
        for i in 0..(MAX_DIAGNOSTICS + 10) {
            c.push(BuildDiagnostic::new(
                DiagnosticSeverity::Error,
                format!("e{i}"),
            ));
        }
        assert_eq!(c.items().len(), MAX_DIAGNOSTICS);
        assert_eq!(c.error_count(), MAX_DIAGNOSTICS);
    }
}
