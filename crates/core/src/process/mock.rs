//! Scriptable in-memory [`CommandRunner`] for tests — no real processes are
//! spawned, so every crate can be tested without an iPhone, Docker or WSL.
//!
//! ```
//! use winios_core::process::mock::MockCommandRunner;
//! use winios_core::{CommandOutput, CommandRunner, CommandSpec};
//!
//! let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
//! rt.block_on(async {
//!     let mock = MockCommandRunner::new();
//!     mock.on("docker", &["ps"], CommandOutput::ok("abc"))
//!         .on_fail("usbipd", &["attach"], 1, "access denied");
//!     let out = mock.run(&CommandSpec::new("docker").arg("ps")).await.unwrap();
//!     assert_eq!(out.stdout, "abc");
//!     assert!(mock.was_called("docker", &["ps"]));
//! });
//! ```

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use super::*;

/// What a mock rule responds with.
#[derive(Debug, Clone)]
pub enum MockResponse {
    /// Return this output from `run` (from `stream`: its stdout lines, or its
    /// stderr lines when stdout is empty, then exit code 0).
    Output(CommandOutput),
    /// Return these stdout lines from `stream` (followed by exit code 0).
    Lines(Vec<String>),
    /// Simulate a missing binary.
    NotFound,
    /// Yield exactly these items from `stream`. A trailing
    /// [`StreamLine::Exit`] is appended (code 0) if none is present. From
    /// `run`, stdout / stderr lines are joined and the exit code is reported.
    Stream(Vec<StreamLine>),
    /// Yield these items from `stream`, then stay open until the stream is
    /// cancelled or dropped, finishing with `Exit(None)` — models long-running
    /// watchers such as `idevicesyslog`. From `run`, behaves like
    /// [`MockResponse::Timeout`].
    Pending(Vec<StreamLine>),
    /// Fail with [`CoreError::Timeout`].
    Timeout,
}

#[derive(Debug, Clone)]
struct Rule {
    program: String,
    args_prefix: Vec<String>,
    response: MockResponse,
    /// `None` = unlimited, `Some(n)` = matches only n more times.
    remaining: Option<usize>,
}

/// Mock [`CommandRunner`]. Rules are matched in insertion order by program
/// name (case-insensitive, directory and `.exe` suffix ignored) and argument
/// prefix. Unmatched commands behave like a missing binary.
#[derive(Debug, Default)]
pub struct MockCommandRunner {
    rules: Mutex<Vec<Rule>>,
    calls: Mutex<VecDeque<CommandSpec>>,
}

fn norm(p: &str) -> String {
    let base = p
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(p)
        .to_ascii_lowercase();
    base.strip_suffix(".exe")
        .map(str::to_string)
        .unwrap_or(base)
}

fn split_lines(s: &str) -> impl Iterator<Item = String> + '_ {
    s.lines().map(str::to_string)
}

impl MockCommandRunner {
    /// Empty mock.
    pub fn new() -> Self {
        Self::default()
    }

    /// Shared handle.
    pub fn shared(self) -> Arc<Self> {
        Arc::new(self)
    }

    fn push(
        &self,
        program: &str,
        args_prefix: &[&str],
        response: MockResponse,
        remaining: Option<usize>,
    ) {
        let mut rules = match self.rules.lock() {
            Ok(r) => r,
            Err(poisoned) => poisoned.into_inner(),
        };
        rules.push(Rule {
            program: norm(program),
            args_prefix: args_prefix.iter().map(|s| (*s).to_string()).collect(),
            response,
            remaining,
        });
    }

    /// Respond to `program args_prefix...` with `output` (unlimited times).
    pub fn on(&self, program: &str, args_prefix: &[&str], output: CommandOutput) -> &Self {
        self.push(program, args_prefix, MockResponse::Output(output), None);
        self
    }

    /// Respond once, then fall through to later rules.
    pub fn on_once(&self, program: &str, args_prefix: &[&str], output: CommandOutput) -> &Self {
        self.push(program, args_prefix, MockResponse::Output(output), Some(1));
        self
    }

    /// Respond with an arbitrary [`MockResponse`], optionally only `times` times.
    pub fn respond_with(
        &self,
        program: &str,
        args_prefix: &[&str],
        response: MockResponse,
        times: Option<usize>,
    ) -> &Self {
        self.push(program, args_prefix, response, times);
        self
    }

    /// Respond with a failed exit `code` and `stderr`.
    pub fn on_fail(
        &self,
        program: &str,
        args_prefix: &[&str],
        code: i32,
        stderr: impl Into<String>,
    ) -> &Self {
        self.on(program, args_prefix, CommandOutput::failed(code, stderr))
    }

    /// Respond to a streaming spawn with the given lines.
    pub fn on_stream<S: Into<String>>(
        &self,
        program: &str,
        args_prefix: &[&str],
        lines: Vec<S>,
    ) -> &Self {
        let lines = lines.into_iter().map(Into::into).collect();
        self.push(program, args_prefix, MockResponse::Lines(lines), None);
        self
    }

    /// Stream the given stdout lines, then exit with `code` (`None` = killed).
    pub fn on_stream_with_exit<S: Into<String>>(
        &self,
        program: &str,
        args_prefix: &[&str],
        lines: Vec<S>,
        code: Option<i32>,
    ) -> &Self {
        let items = lines
            .into_iter()
            .map(|l| StreamLine::Stdout(l.into()))
            .chain(std::iter::once(StreamLine::Exit(code)))
            .collect();
        self.push(program, args_prefix, MockResponse::Stream(items), None);
        self
    }

    /// Stream the given lines on **stderr**, then exit with `code`.
    pub fn on_stderr<S: Into<String>>(
        &self,
        program: &str,
        args_prefix: &[&str],
        lines: Vec<S>,
        code: i32,
    ) -> &Self {
        let items = lines
            .into_iter()
            .map(|l| StreamLine::Stderr(l.into()))
            .chain(std::iter::once(StreamLine::Exit(Some(code))))
            .collect();
        self.push(program, args_prefix, MockResponse::Stream(items), None);
        self
    }

    /// Stream exactly `items` (interleaved stdout / stderr / exit).
    pub fn on_stream_lines(
        &self,
        program: &str,
        args_prefix: &[&str],
        items: Vec<StreamLine>,
    ) -> &Self {
        self.push(program, args_prefix, MockResponse::Stream(items), None);
        self
    }

    /// Stream `lines` on stdout, then keep the process "running" until the
    /// stream is cancelled / dropped (then `Exit(None)`).
    pub fn on_stream_pending<S: Into<String>>(
        &self,
        program: &str,
        args_prefix: &[&str],
        lines: Vec<S>,
    ) -> &Self {
        let items = lines
            .into_iter()
            .map(|l| StreamLine::Stdout(l.into()))
            .collect();
        self.push(program, args_prefix, MockResponse::Pending(items), None);
        self
    }

    /// Make `program args_prefix...` time out.
    pub fn on_timeout(&self, program: &str, args_prefix: &[&str]) -> &Self {
        self.push(program, args_prefix, MockResponse::Timeout, None);
        self
    }

    /// Simulate `program` not being installed.
    pub fn not_found(&self, program: &str) -> &Self {
        self.push(program, &[], MockResponse::NotFound, None);
        self
    }

    /// All commands executed so far, in order.
    pub fn calls(&self) -> Vec<CommandSpec> {
        self.calls
            .lock()
            .map(|c| c.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Number of executed commands matching this program and argument prefix.
    pub fn call_count(&self, program: &str, args_prefix: &[&str]) -> usize {
        let p = norm(program);
        self.calls()
            .iter()
            .filter(|c| {
                norm(&c.program) == p
                    && c.args.len() >= args_prefix.len()
                    && c.args.iter().zip(args_prefix).all(|(a, b)| a == b)
            })
            .count()
    }

    /// Whether a command with this program and argument prefix was executed.
    pub fn was_called(&self, program: &str, args_prefix: &[&str]) -> bool {
        self.call_count(program, args_prefix) > 0
    }

    /// Forget recorded calls (rules are kept).
    pub fn clear_calls(&self) {
        if let Ok(mut c) = self.calls.lock() {
            c.clear();
        }
    }

    fn respond(&self, spec: &CommandSpec) -> MockResponse {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push_back(spec.clone());
        }
        let p = norm(&spec.program);
        let Ok(mut rules) = self.rules.lock() else {
            return MockResponse::NotFound;
        };
        for rule in rules.iter_mut() {
            if rule.remaining == Some(0) {
                continue;
            }
            let matches = rule.program == p
                && spec.args.len() >= rule.args_prefix.len()
                && spec.args.iter().zip(&rule.args_prefix).all(|(a, b)| a == b);
            if matches {
                if let Some(n) = rule.remaining.as_mut() {
                    *n -= 1;
                }
                return rule.response.clone();
            }
        }
        MockResponse::NotFound
    }
}

fn timeout_err(spec: &CommandSpec) -> CoreError {
    CoreError::Timeout {
        command: spec.display(),
        seconds: spec.timeout.map(|t| t.as_secs()).unwrap_or(0),
    }
}

fn items_to_output(items: &[StreamLine]) -> CommandOutput {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut code = Some(0);
    for item in items {
        match item {
            StreamLine::Stdout(l) => stdout.push(l.as_str()),
            StreamLine::Stderr(l) => stderr.push(l.as_str()),
            StreamLine::Exit(c) => code = *c,
        }
    }
    CommandOutput {
        code,
        stdout: stdout.join("\n"),
        stderr: stderr.join("\n"),
    }
}

fn stream_from_items(mut items: Vec<StreamLine>) -> LineStream {
    if !matches!(items.last(), Some(StreamLine::Exit(_))) {
        items.push(StreamLine::Exit(Some(0)));
    }
    // Anything after the first Exit is dropped, mirroring a real process.
    if let Some(pos) = items.iter().position(|i| matches!(i, StreamLine::Exit(_))) {
        items.truncate(pos + 1);
    }
    let (tx, rx) = mpsc::channel(items.len().max(1));
    for item in items {
        // Capacity equals the item count, so try_send cannot fail for capacity reasons.
        let _ = tx.try_send(item);
    }
    LineStream::from_parts(rx, CancellationToken::new())
}

fn pending_stream(items: Vec<StreamLine>) -> LineStream {
    let (tx, rx) = mpsc::channel(items.len().max(1) + 1);
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    tokio::spawn(async move {
        for item in items {
            if tx.send(item).await.is_err() {
                return;
            }
        }
        tokio::select! {
            () = token.cancelled() => {}
            () = tx.closed() => return,
        }
        let _ = tx.send(StreamLine::Exit(None)).await;
    });
    LineStream::from_parts(rx, cancel)
}

#[async_trait]
impl CommandRunner for MockCommandRunner {
    async fn run(&self, spec: &CommandSpec) -> Result<CommandOutput> {
        match self.respond(spec) {
            MockResponse::Output(o) => Ok(o),
            MockResponse::Lines(lines) => Ok(CommandOutput::ok(lines.join("\n"))),
            MockResponse::Stream(items) => Ok(items_to_output(&items)),
            MockResponse::Pending(_) => {
                // Behave like a real hung process: honour the spec timeout if
                // set (briefly), otherwise fail immediately with Timeout.
                if let Some(t) = spec.timeout {
                    tokio::time::sleep(t.min(Duration::from_millis(50))).await;
                }
                Err(timeout_err(spec))
            }
            MockResponse::Timeout => Err(timeout_err(spec)),
            MockResponse::NotFound => Err(CoreError::BinaryNotFound(spec.program.clone())),
        }
    }

    async fn stream(&self, spec: &CommandSpec) -> Result<LineStream> {
        match self.respond(spec) {
            MockResponse::Lines(lines) => Ok(LineStream::from_lines(lines)),
            MockResponse::Output(o) => {
                let mut lines: Vec<String> = split_lines(&o.stdout).collect();
                if lines.is_empty() && !o.stderr.is_empty() {
                    lines = split_lines(&o.stderr).collect();
                }
                Ok(LineStream::from_lines(lines))
            }
            MockResponse::Stream(items) => Ok(stream_from_items(items)),
            MockResponse::Pending(items) => Ok(pending_stream(items)),
            MockResponse::Timeout => Err(timeout_err(spec)),
            MockResponse::NotFound => Err(CoreError::BinaryNotFound(spec.program.clone())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn matches_prefix_and_records_calls() {
        let m = MockCommandRunner::new();
        m.on("docker", &["ps"], CommandOutput::ok("abc"));
        let out = m
            .run(&CommandSpec::new(r"C:\Program Files\Docker\docker.exe").args(["ps", "-a"]))
            .await
            .unwrap();
        assert_eq!(out.stdout, "abc");
        assert!(m.was_called("docker", &["ps"]));
        assert_eq!(m.call_count("DOCKER", &[]), 1);
        assert!(matches!(
            m.run(&CommandSpec::new("wsl")).await,
            Err(CoreError::BinaryNotFound(_))
        ));
        m.clear_calls();
        assert!(m.calls().is_empty());
    }

    #[tokio::test]
    async fn once_falls_through() {
        let m = MockCommandRunner::new();
        m.on_once("x", &[], CommandOutput::ok("first"))
            .on("x", &[], CommandOutput::ok("later"));
        let spec = CommandSpec::new("x");
        assert_eq!(m.run(&spec).await.unwrap().stdout, "first");
        assert_eq!(m.run(&spec).await.unwrap().stdout, "later");
        assert_eq!(m.run(&spec).await.unwrap().stdout, "later");
    }

    #[tokio::test]
    async fn stream_yields_lines_then_exit() {
        let m = MockCommandRunner::new();
        m.on_stream("idevicesyslog", &[], vec!["a", "b"]);
        let mut s = m.stream(&CommandSpec::new("idevicesyslog")).await.unwrap();
        assert_eq!(s.next_line().await, Some(StreamLine::Stdout("a".into())));
        assert_eq!(s.next_line().await, Some(StreamLine::Stdout("b".into())));
        assert_eq!(s.next_line().await, Some(StreamLine::Exit(Some(0))));
        assert_eq!(s.next_line().await, None);
    }

    #[tokio::test]
    async fn stream_with_exit_and_stderr() {
        let m = MockCommandRunner::new();
        m.on_stream_with_exit("a", &[], vec!["x"], Some(3))
            .on_stderr("b", &[], vec!["boom"], 2);
        let mut s = m.stream(&CommandSpec::new("a")).await.unwrap();
        assert_eq!(s.next_line().await, Some(StreamLine::Stdout("x".into())));
        assert_eq!(s.next_line().await, Some(StreamLine::Exit(Some(3))));
        let mut s = m.stream(&CommandSpec::new("b")).await.unwrap();
        assert_eq!(s.next_line().await, Some(StreamLine::Stderr("boom".into())));
        assert_eq!(s.next_line().await, Some(StreamLine::Exit(Some(2))));

        let out = m.run(&CommandSpec::new("b")).await.unwrap();
        assert_eq!(out.code, Some(2));
        assert_eq!(out.stderr, "boom");
        assert!(m.run_checked(&CommandSpec::new("b")).await.is_err());
    }

    #[tokio::test]
    async fn stream_lines_appends_exit() {
        let m = MockCommandRunner::new();
        m.on_stream_lines(
            "a",
            &[],
            vec![
                StreamLine::Stdout("1".into()),
                StreamLine::Stderr("2".into()),
            ],
        );
        let mut s = m.stream(&CommandSpec::new("a")).await.unwrap();
        s.next_line().await;
        s.next_line().await;
        assert_eq!(s.next_line().await, Some(StreamLine::Exit(Some(0))));
    }

    #[tokio::test]
    async fn pending_stream_until_cancel() {
        let m = MockCommandRunner::new();
        m.on_stream_pending("idevicesyslog", &[], vec!["hello"]);
        let mut s = m.stream(&CommandSpec::new("idevicesyslog")).await.unwrap();
        assert_eq!(
            s.next_line().await,
            Some(StreamLine::Stdout("hello".into()))
        );
        let still_open = tokio::time::timeout(Duration::from_millis(50), s.next_line()).await;
        assert!(
            still_open.is_err(),
            "pending stream should not end on its own"
        );
        s.cancel();
        assert_eq!(s.next_line().await, Some(StreamLine::Exit(None)));
        assert!(matches!(
            m.run(&CommandSpec::new("idevicesyslog")).await,
            Err(CoreError::Timeout { .. })
        ));
    }

    #[tokio::test]
    async fn timeout_and_fail() {
        let m = MockCommandRunner::new();
        m.on_timeout("ssh", &[])
            .on_fail("usbipd", &["bind"], 1, "denied");
        let err = m
            .run(&CommandSpec::new("ssh").timeout(Duration::from_secs(7)))
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::Timeout { seconds: 7, .. }));
        let err = m
            .run_checked(&CommandSpec::new("usbipd").args(["bind", "-b", "1-1"]))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("denied"));
    }

    #[tokio::test]
    async fn run_with_cancel_on_mock() {
        let m = MockCommandRunner::new();
        m.on("x", &[], CommandOutput::ok("y"));
        let token = CancellationToken::new();
        assert!(m
            .run_with_cancel(&CommandSpec::new("x"), &token)
            .await
            .is_ok());
        token.cancel();
        assert!(matches!(
            m.run_with_cancel(&CommandSpec::new("x"), &token).await,
            Err(CoreError::Cancelled)
        ));
    }
}
