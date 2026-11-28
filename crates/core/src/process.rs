//! External process abstraction.
//!
//! **Every** crate runs external tools exclusively through [`CommandRunner`] so that
//! all behaviour can be tested with [`mock::MockCommandRunner`] — no physical
//! iPhone, Docker daemon or WSL distro is needed for `cargo test`.

use std::fmt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::error::{CoreError, Result};

/// Shared, dynamically dispatched runner handle.
pub type SharedRunner = Arc<dyn CommandRunner>;

/// Description of a process to run.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
    pub timeout: Option<Duration>,
    /// Optional data written to the child's stdin (then closed).
    pub stdin: Option<String>,
}

impl CommandSpec {
    /// New spec for `program` with no arguments.
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            ..Self::default()
        }
    }

    /// Append one argument.
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Append several arguments.
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Set an environment variable.
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// Set the working directory.
    pub fn cwd(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cwd = Some(dir.into());
        self
    }

    /// Set a timeout (only honoured by [`CommandRunner::run`]).
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Provide stdin content.
    pub fn stdin(mut self, input: impl Into<String>) -> Self {
        self.stdin = Some(input.into());
        self
    }

    /// Shell-like display string used in logs and errors.
    pub fn display(&self) -> String {
        let mut s = self.program.clone();
        for a in &self.args {
            s.push(' ');
            if a.contains(' ') {
                s.push('"');
                s.push_str(a);
                s.push('"');
            } else {
                s.push_str(a);
            }
        }
        s
    }
}

impl fmt::Display for CommandSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display())
    }
}

/// Captured output of a finished process.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommandOutput {
    /// Exit code (`None` if killed by a signal).
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl CommandOutput {
    /// Successful output with the given stdout.
    pub fn ok(stdout: impl Into<String>) -> Self {
        Self {
            code: Some(0),
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    /// Failed output with the given exit code and stderr.
    pub fn failed(code: i32, stderr: impl Into<String>) -> Self {
        Self {
            code: Some(code),
            stdout: String::new(),
            stderr: stderr.into(),
        }
    }

    /// Whether the process exited with code 0.
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    /// Convert a non-zero exit into [`CoreError::CommandFailed`].
    pub fn ensure_success(self, spec: &CommandSpec) -> Result<Self> {
        if self.success() {
            Ok(self)
        } else {
            let stderr = if self.stderr.trim().is_empty() {
                self.stdout.trim().to_string()
            } else {
                self.stderr.trim().to_string()
            };
            Err(CoreError::CommandFailed {
                command: spec.display(),
                code: self.code,
                stderr,
            })
        }
    }
}

/// One line emitted by a streaming process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamLine {
    Stdout(String),
    Stderr(String),
    /// The process exited (always the last item).
    Exit(Option<i32>),
}

/// A running process whose output is delivered line by line.
///
/// Dropping the stream or calling [`LineStream::cancel`] kills the process.
#[derive(Debug)]
pub struct LineStream {
    rx: mpsc::Receiver<StreamLine>,
    cancel: CancellationToken,
}

impl LineStream {
    /// Build a stream from raw parts (used by runners and mocks).
    pub fn from_parts(rx: mpsc::Receiver<StreamLine>, cancel: CancellationToken) -> Self {
        Self { rx, cancel }
    }

    /// A stream that yields the given lines on stdout followed by `Exit(Some(0))`.
    pub fn from_lines<I, S>(lines: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let items: Vec<StreamLine> = lines
            .into_iter()
            .map(|l| StreamLine::Stdout(l.into()))
            .chain(std::iter::once(StreamLine::Exit(Some(0))))
            .collect();
        let (tx, rx) = mpsc::channel(items.len().max(1));
        for item in items {
            // Capacity equals item count, so try_send cannot fail for capacity reasons.
            let _ = tx.try_send(item);
        }
        Self::from_parts(rx, CancellationToken::new())
    }

    /// Receive the next line; `None` once the process has exited and all output was read.
    pub async fn next_line(&mut self) -> Option<StreamLine> {
        self.rx.recv().await
    }

    /// Kill the underlying process.
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// Token that is cancelled when the stream is cancelled.
    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancel.clone()
    }
}

impl Drop for LineStream {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Abstraction over spawning external processes.
#[async_trait]
pub trait CommandRunner: Send + Sync + fmt::Debug {
    /// Run to completion and capture output. Does **not** fail on non-zero exit —
    /// call [`CommandOutput::ensure_success`] for that. Fails with
    /// [`CoreError::BinaryNotFound`] if the program cannot be spawned and
    /// [`CoreError::Timeout`] if `spec.timeout` elapses.
    async fn run(&self, spec: &CommandSpec) -> Result<CommandOutput>;

    /// Spawn and stream stdout/stderr line by line.
    async fn stream(&self, spec: &CommandSpec) -> Result<LineStream>;

    /// Run and require exit code 0.
    async fn run_checked(&self, spec: &CommandSpec) -> Result<CommandOutput> {
        self.run(spec).await?.ensure_success(spec)
    }
}

/// Production runner backed by [`tokio::process::Command`].
///
/// On Windows, children are spawned with `CREATE_NO_WINDOW` so no console windows
/// flash when used from the Tauri GUI.
#[derive(Debug, Clone, Default)]
pub struct TokioCommandRunner {
    /// Extra directories searched before PATH (e.g. `%LOCALAPPDATA%\WinIOS-Studio\bin`).
    pub extra_paths: Vec<PathBuf>,
}

impl TokioCommandRunner {
    /// Runner that also searches the given directories for binaries.
    pub fn with_extra_paths(extra_paths: Vec<PathBuf>) -> Self {
        Self { extra_paths }
    }

    /// Shared handle.
    pub fn shared(self) -> SharedRunner {
        Arc::new(self)
    }

    fn resolve_program(&self, program: &str) -> PathBuf {
        let p = PathBuf::from(program);
        if p.is_absolute() || program.contains(['/', '\\']) {
            return p;
        }
        for dir in &self.extra_paths {
            let candidate = dir.join(program);
            if candidate.is_file() {
                return candidate;
            }
            let exe = dir.join(format!("{program}.exe"));
            if exe.is_file() {
                return exe;
            }
        }
        p
    }

    fn build(&self, spec: &CommandSpec) -> tokio::process::Command {
        let mut cmd = tokio::process::Command::new(self.resolve_program(&spec.program));
        cmd.args(&spec.args);
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }
        if let Some(cwd) = &spec.cwd {
            cmd.current_dir(cwd);
        }
        cmd.kill_on_drop(true);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    }

    fn map_spawn_err(spec: &CommandSpec, err: std::io::Error) -> CoreError {
        if err.kind() == std::io::ErrorKind::NotFound {
            CoreError::BinaryNotFound(spec.program.clone())
        } else {
            CoreError::Io(err)
        }
    }
}

async fn write_stdin(child: &mut tokio::process::Child, input: Option<&str>) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    if let Some(input) = input {
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(input.as_bytes()).await?;
            stdin.shutdown().await?;
        }
    }
    Ok(())
}

async fn pump_lines<R>(reader: R, tx: mpsc::Sender<StreamLine>, is_stderr: bool)
where
    R: AsyncRead + Unpin,
{
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::with_capacity(512);
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf).await {
            Ok(0) => break,
            Ok(_) => {
                let line = String::from_utf8_lossy(&buf)
                    .trim_end_matches(['\r', '\n'])
                    .to_string();
                let item = if is_stderr {
                    StreamLine::Stderr(line)
                } else {
                    StreamLine::Stdout(line)
                };
                if tx.send(item).await.is_err() {
                    break;
                }
            }
            Err(err) => {
                tracing::debug!(%err, "stream read error");
                break;
            }
        }
    }
}

#[async_trait]
impl CommandRunner for TokioCommandRunner {
    #[tracing::instrument(level = "debug", skip(self), fields(cmd = %spec))]
    async fn run(&self, spec: &CommandSpec) -> Result<CommandOutput> {
        let mut cmd = self.build(spec);
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        cmd.stdin(if spec.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        let mut child = cmd.spawn().map_err(|e| Self::map_spawn_err(spec, e))?;
        write_stdin(&mut child, spec.stdin.as_deref()).await?;
        let fut = child.wait_with_output();
        let output = match spec.timeout {
            Some(t) => tokio::time::timeout(t, fut)
                .await
                .map_err(|_| CoreError::Timeout {
                    command: spec.display(),
                    seconds: t.as_secs(),
                })??,
            None => fut.await?,
        };
        Ok(CommandOutput {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    #[tracing::instrument(level = "debug", skip(self), fields(cmd = %spec))]
    async fn stream(&self, spec: &CommandSpec) -> Result<LineStream> {
        let mut cmd = self.build(spec);
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        cmd.stdin(if spec.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        let mut child = cmd.spawn().map_err(|e| Self::map_spawn_err(spec, e))?;
        write_stdin(&mut child, spec.stdin.as_deref()).await?;

        let (tx, rx) = mpsc::channel(4096);
        let cancel = CancellationToken::new();

        let (out_done_tx, out_done_rx) = oneshot::channel::<()>();
        let (err_done_tx, err_done_rx) = oneshot::channel::<()>();
        if let Some(stdout) = child.stdout.take() {
            let tx = tx.clone();
            tokio::spawn(async move {
                pump_lines(stdout, tx, false).await;
                let _ = out_done_tx.send(());
            });
        } else {
            let _ = out_done_tx.send(());
        }
        if let Some(stderr) = child.stderr.take() {
            let tx = tx.clone();
            tokio::spawn(async move {
                pump_lines(stderr, tx, true).await;
                let _ = err_done_tx.send(());
            });
        } else {
            let _ = err_done_tx.send(());
        }

        let token = cancel.clone();
        tokio::spawn(async move {
            let code = tokio::select! {
                status = child.wait() => status.ok().and_then(|s| s.code()),
                () = token.cancelled() => {
                    let _ = child.kill().await;
                    None
                }
            };
            let _ = out_done_rx.await;
            let _ = err_done_rx.await;
            let _ = tx.send(StreamLine::Exit(code)).await;
        });

        Ok(LineStream::from_parts(rx, cancel))
    }
}

/// Scriptable in-memory runner for tests (no real processes are spawned).
pub mod mock {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;

    /// What a mock rule responds with.
    #[derive(Debug, Clone)]
    pub enum MockResponse {
        /// Return this output from `run`.
        Output(CommandOutput),
        /// Return these stdout lines from `stream` (followed by exit code 0).
        Lines(Vec<String>),
        /// Simulate a missing binary.
        NotFound,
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
    /// name (case-insensitive, `.exe` suffix ignored) and argument prefix.
    /// Unmatched commands behave like a missing binary.
    #[derive(Debug, Default)]
    pub struct MockCommandRunner {
        rules: Mutex<Vec<Rule>>,
        calls: Mutex<VecDeque<CommandSpec>>,
    }

    fn norm(p: &str) -> String {
        let base = p.rsplit(['/', '\\']).next().unwrap_or(p).to_ascii_lowercase();
        base.strip_suffix(".exe").map(str::to_string).unwrap_or(base)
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

        fn push(&self, program: &str, args_prefix: &[&str], response: MockResponse, remaining: Option<usize>) {
            if let Ok(mut rules) = self.rules.lock() {
                rules.push(Rule {
                    program: norm(program),
                    args_prefix: args_prefix.iter().map(|s| (*s).to_string()).collect(),
                    response,
                    remaining,
                });
            }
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

        /// Respond to a streaming spawn with the given lines.
        pub fn on_stream<S: Into<String>>(&self, program: &str, args_prefix: &[&str], lines: Vec<S>) -> &Self {
            let lines = lines.into_iter().map(Into::into).collect();
            self.push(program, args_prefix, MockResponse::Lines(lines), None);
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

        /// Whether a command with this program and argument prefix was executed.
        pub fn was_called(&self, program: &str, args_prefix: &[&str]) -> bool {
            let p = norm(program);
            self.calls().iter().any(|c| {
                norm(&c.program) == p
                    && c.args.len() >= args_prefix.len()
                    && c.args.iter().zip(args_prefix).all(|(a, b)| a == b)
            })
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

    #[async_trait]
    impl CommandRunner for MockCommandRunner {
        async fn run(&self, spec: &CommandSpec) -> Result<CommandOutput> {
            match self.respond(spec) {
                MockResponse::Output(o) => Ok(o),
                MockResponse::Lines(lines) => Ok(CommandOutput::ok(lines.join("\n"))),
                MockResponse::NotFound => Err(CoreError::BinaryNotFound(spec.program.clone())),
            }
        }

        async fn stream(&self, spec: &CommandSpec) -> Result<LineStream> {
            match self.respond(spec) {
                MockResponse::Lines(lines) => Ok(LineStream::from_lines(lines)),
                MockResponse::Output(o) => {
                    let mut lines: Vec<String> = o.stdout.lines().map(str::to_string).collect();
                    if lines.is_empty() && !o.stderr.is_empty() {
                        lines = o.stderr.lines().map(str::to_string).collect();
                    }
                    Ok(LineStream::from_lines(lines))
                }
                MockResponse::NotFound => Err(CoreError::BinaryNotFound(spec.program.clone())),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mock::MockCommandRunner;
    use super::*;

    #[tokio::test]
    async fn mock_matches_prefix_and_records_calls() {
        let m = MockCommandRunner::new();
        m.on("docker", &["ps"], CommandOutput::ok("abc"));
        let out = m
            .run(&CommandSpec::new("docker.exe").args(["ps", "-a"]))
            .await
            .unwrap();
        assert_eq!(out.stdout, "abc");
        assert!(m.was_called("docker", &["ps"]));
        assert!(matches!(
            m.run(&CommandSpec::new("wsl")).await,
            Err(CoreError::BinaryNotFound(_))
        ));
    }

    #[tokio::test]
    async fn mock_stream_yields_lines_then_exit() {
        let m = MockCommandRunner::new();
        m.on_stream("idevicesyslog", &[], vec!["a", "b"]);
        let mut s = m.stream(&CommandSpec::new("idevicesyslog")).await.unwrap();
        assert_eq!(s.next_line().await, Some(StreamLine::Stdout("a".into())));
        assert_eq!(s.next_line().await, Some(StreamLine::Stdout("b".into())));
        assert_eq!(s.next_line().await, Some(StreamLine::Exit(Some(0))));
    }

    #[test]
    fn ensure_success_maps_failure() {
        let spec = CommandSpec::new("x").arg("y");
        let err = CommandOutput::failed(2, "boom").ensure_success(&spec).unwrap_err();
        assert!(err.to_string().contains("boom"));
    }
}
