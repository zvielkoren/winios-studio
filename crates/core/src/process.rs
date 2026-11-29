//! External process abstraction.
//!
//! **Every** crate runs external tools exclusively through [`CommandRunner`] so that
//! all behaviour can be tested with [`mock::MockCommandRunner`] — no physical
//! iPhone, Docker daemon or WSL distro is needed for `cargo test`.
//!
//! [`TokioCommandRunner`] (production):
//! * resolves programs through extra directories and `PATH`, honouring `PATHEXT`
//!   on Windows (so `flutter` finds `flutter.bat`) — see [`which`],
//! * spawns with `CREATE_NO_WINDOW` on Windows (no console flashes in the GUI),
//! * sets `WSL_UTF8=1` so `wsl.exe` prints UTF-8 instead of UTF-16, and decodes
//!   any remaining UTF-16LE output transparently (see [`decode_output`]),
//! * writes stdin concurrently with reading output (no pipe deadlocks),
//! * kills the whole process tree on timeout / cancel (`taskkill /T` on Windows),
//! * caps individual streamed lines at [`MAX_LINE_BYTES`].

use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::error::{CoreError, Result};

pub mod mock;

/// Shared, dynamically dispatched runner handle.
pub type SharedRunner = Arc<dyn CommandRunner>;

/// Maximum length of one streamed line; longer lines are split into chunks.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;

/// Capacity of the channel behind a [`LineStream`] (back-pressure beyond it).
pub const STREAM_CHANNEL_CAPACITY: usize = 4096;

/// How long a stream waits for stdout/stderr to drain after the process exited
/// (grandchildren may keep the pipes open).
const PIPE_DRAIN_GRACE: Duration = Duration::from_secs(2);

/// Placeholder shown instead of secret arguments in [`CommandSpec::display`].
pub const REDACTED: &str = "***";

/// Description of a process to run.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommandSpec {
    /// Program name (resolved through extra dirs + `PATH`) or path.
    pub program: String,
    /// Arguments, passed verbatim (no shell).
    pub args: Vec<String>,
    /// Extra environment variables for the child.
    pub env: Vec<(String, String)>,
    /// Working directory.
    pub cwd: Option<PathBuf>,
    /// Timeout (only honoured by [`CommandRunner::run`]).
    pub timeout: Option<Duration>,
    /// Optional data written to the child's stdin (then closed).
    pub stdin: Option<String>,
    /// Indices into `args` that must never appear in logs or errors.
    pub secret_args: Vec<usize>,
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

    /// Append an argument that is redacted (`***`) in [`CommandSpec::display`],
    /// tracing fields and error messages (e.g. a password the tool only accepts
    /// on the command line).
    pub fn secret_arg(mut self, arg: impl Into<String>) -> Self {
        self.secret_args.push(self.args.len());
        self.args.push(arg.into());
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

    /// Whether the spec sets environment variable `key` (case-insensitive on
    /// Windows semantics).
    pub fn has_env(&self, key: &str) -> bool {
        self.env.iter().any(|(k, _)| k.eq_ignore_ascii_case(key))
    }

    /// Shell-like display string used in logs and errors. Identical to
    /// [`CommandSpec::redacted_display`]: secrets are never shown.
    pub fn display(&self) -> String {
        self.redacted_display()
    }

    /// Shell-like display string with secrets masked as `***`:
    ///
    /// * arguments marked with [`CommandSpec::secret_arg`] / `secret_args`,
    /// * the value following a password flag (see [`is_password_flag`]:
    ///   `-p`, `-P`, `--password`, `--pass`, `--passphrase`, `--token`, ...),
    /// * the value part of `--password=…` / `key=…` style arguments whose key
    ///   contains `password`, `passwd`, `passphrase`, `token` or `secret`.
    ///
    /// Environment values and stdin are never shown.
    pub fn redacted_display(&self) -> String {
        let mut s = self.program.clone();
        let mut mask_next = false;
        for (i, a) in self.args.iter().enumerate() {
            s.push(' ');
            let shown: String = if self.secret_args.contains(&i) || mask_next {
                REDACTED.to_string()
            } else if let Some(masked) = mask_assignment(a) {
                masked
            } else {
                a.clone()
            };
            mask_next = is_password_flag(a);
            if shown.contains(' ') || shown.is_empty() {
                s.push('"');
                s.push_str(&shown);
                s.push('"');
            } else {
                s.push_str(&shown);
            }
        }
        s
    }
}

/// Whether `arg` is a flag whose **following** argument is a secret
/// (`-p`, `-P`, `--password`, `--pass`, `--passphrase`, `--passwd`,
/// `--token`, `--secret`, `--api-key`; long forms case-insensitive).
pub fn is_password_flag(arg: &str) -> bool {
    if arg == "-p" || arg == "-P" {
        return true;
    }
    let lower = arg.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "--password"
            | "--pass"
            | "--passwd"
            | "--passphrase"
            | "--token"
            | "--secret"
            | "--api-key"
            | "--apikey"
            | "-password"
            | "-passin"
            | "--pkey_password"
            | "--pkey-password"
            | "-pw"
    )
}

/// Mask the value of a `key=value` argument whose key looks secret.
fn mask_assignment(arg: &str) -> Option<String> {
    let (key, _) = arg.split_once('=')?;
    let k = key.to_ascii_lowercase();
    [
        "password",
        "passwd",
        "passphrase",
        "token",
        "secret",
        "pass",
    ]
    .iter()
    .any(|needle| {
        if *needle == "pass" {
            // Only exact `pass` / `--pass` keys, so e.g. `bypass=1` stays visible.
            k.trim_start_matches('-') == "pass"
        } else {
            k.contains(needle)
        }
    })
    .then(|| format!("{key}={REDACTED}"))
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
    /// Captured stdout (decoded, see [`decode_output`]).
    pub stdout: String,
    /// Captured stderr (decoded, see [`decode_output`]).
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
    /// A stdout line (without the line terminator).
    Stdout(String),
    /// A stderr line (without the line terminator).
    Stderr(String),
    /// The process exited (always the last item; `None` = killed / unknown).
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

    /// Drain the stream, discarding output, and return the exit code
    /// (`None` if killed or if the stream ended without an exit item).
    pub async fn wait(mut self) -> Option<i32> {
        let mut code = None;
        while let Some(line) = self.rx.recv().await {
            if let StreamLine::Exit(c) = line {
                code = c;
            }
        }
        code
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

    /// [`CommandRunner::run`] that aborts with [`CoreError::Cancelled`] as soon
    /// as `cancel` fires (the child is killed when the run future is dropped).
    async fn run_with_cancel(
        &self,
        spec: &CommandSpec,
        cancel: &CancellationToken,
    ) -> Result<CommandOutput> {
        if cancel.is_cancelled() {
            return Err(CoreError::Cancelled);
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(CoreError::Cancelled),
            res = self.run(spec) => res,
        }
    }
}

// ---------------------------------------------------------------------------
// Program resolution
// ---------------------------------------------------------------------------

const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };

    #[cfg(unix)]
    {
        if !meta.is_file() {
            return false;
        }
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn candidates(base: &Path, windows: bool, pathext: &[String]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let has_ext = base.extension().is_some();
    if !windows || has_ext {
        out.push(base.to_path_buf());
    }
    if windows {
        for ext in pathext {
            let mut s = base.as_os_str().to_os_string();
            s.push(ext);
            out.push(PathBuf::from(s));
        }
    }
    out
}

/// Pure core of [`which`] with injectable `PATH` / `PATHEXT` and platform flag.
pub fn which_in(
    program: &str,
    extra_dirs: &[PathBuf],
    path_var: Option<&OsStr>,
    pathext_var: Option<&OsStr>,
    windows: bool,
) -> Option<PathBuf> {
    if program.trim().is_empty() {
        return None;
    }
    let pathext: Vec<String> = pathext_var
        .and_then(OsStr::to_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(DEFAULT_PATHEXT)
        .split(';')
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(|e| {
            if e.starts_with('.') {
                e.to_ascii_lowercase()
            } else {
                format!(".{}", e.to_ascii_lowercase())
            }
        })
        .collect();

    let as_path = Path::new(program);
    if program.contains(['/', '\\']) || as_path.is_absolute() {
        return candidates(as_path, windows, &pathext)
            .into_iter()
            .find(|c| is_executable(c));
    }

    let path_dirs: Vec<PathBuf> = path_var
        .map(|p| std::env::split_paths(p).collect())
        .unwrap_or_default();
    extra_dirs
        .iter()
        .chain(path_dirs.iter())
        .filter(|d| !d.as_os_str().is_empty())
        .flat_map(|d| candidates(&d.join(program), windows, &pathext))
        .find(|c| is_executable(c))
}

/// Locate `program` like a shell would: first in `extra_dirs`, then in `PATH`.
///
/// On Windows each candidate is also tried with every `PATHEXT` extension
/// (default `.COM;.EXE;.BAT;.CMD`), so `which("flutter", ..)` finds
/// `flutter.bat`; an extension-less name is never returned there. On Unix the
/// file must have an executable bit. Programs containing a path separator are
/// checked directly without searching. Returns `None` when nothing matches.
///
/// This does small blocking filesystem checks; it is cheap enough to call from
/// async code occasionally.
pub fn which(program: &str, extra_dirs: &[PathBuf]) -> Option<PathBuf> {
    which_in(
        program,
        extra_dirs,
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("PATHEXT").as_deref(),
        cfg!(windows),
    )
}

// ---------------------------------------------------------------------------
// Output decoding
// ---------------------------------------------------------------------------

fn looks_like_utf16le(bytes: &[u8]) -> bool {
    let pairs = bytes.len() / 2;
    if pairs == 0 {
        return false;
    }
    let mut zero_hi = 0usize;
    let mut zero_lo = 0usize;
    for pair in bytes.chunks_exact(2) {
        if pair[1] == 0 {
            zero_hi += 1;
        }
        if pair[0] == 0 {
            zero_lo += 1;
        }
    }
    zero_hi * 10 >= pairs * 7 && zero_lo * 10 <= pairs
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let units = bytes
        .chunks_exact(2)
        .map(|p| u16::from_le_bytes([p[0], p[1]]));
    char::decode_utf16(units)
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// Decode raw process output: UTF-16LE (with BOM, or detected by its NUL
/// pattern — what `wsl.exe` and some Windows tools emit) or lossy UTF-8
/// (with a UTF-8 BOM stripped).
pub fn decode_output(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16le(rest);
    }
    if looks_like_utf16le(bytes) {
        return decode_utf16le(bytes);
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

/// Decode one raw line (as split on `\n`), handling the stray `0x00` that a
/// UTF-16LE `\n\0` terminator leaves at the start of the following line.
fn decode_line(raw: &[u8]) -> String {
    let raw = raw.strip_suffix(b"\n").unwrap_or(raw);
    let raw = match raw.first() {
        Some(0) => &raw[1..],
        _ => raw,
    };
    decode_output(raw)
        .trim_end_matches(['\r', '\n', '\0'])
        .to_string()
}

// ---------------------------------------------------------------------------
// Tokio runner
// ---------------------------------------------------------------------------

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

    /// The executable that would be spawned for `program` (falls back to the
    /// bare name, letting the OS search, when [`which`] finds nothing).
    pub fn resolve_program(&self, program: &str) -> PathBuf {
        which(program, &self.extra_paths).unwrap_or_else(|| PathBuf::from(program))
    }

    fn build(&self, spec: &CommandSpec) -> tokio::process::Command {
        let mut cmd = tokio::process::Command::new(self.resolve_program(&spec.program));
        cmd.args(&spec.args);
        if !spec.has_env("WSL_UTF8") {
            cmd.env("WSL_UTF8", "1");
        }
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }
        if let Some(cwd) = &spec.cwd {
            cmd.current_dir(cwd);
        }
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        cmd.stdin(if spec.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        cmd.kill_on_drop(true);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    }

    fn spawn(&self, spec: &CommandSpec) -> Result<tokio::process::Child> {
        self.build(spec).spawn().map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                CoreError::BinaryNotFound(spec.program.clone())
            } else {
                CoreError::Io(err)
            }
        })
    }
}

/// Write stdin in the background so a child producing lots of output before
/// reading its input cannot deadlock us. A child that exits without reading
/// (broken pipe) is not an error.
fn spawn_stdin_writer(
    child: &mut tokio::process::Child,
    input: Option<&str>,
) -> Option<JoinHandle<()>> {
    use tokio::io::AsyncWriteExt;
    let input = input?.to_owned();
    let mut stdin = child.stdin.take()?;
    Some(tokio::spawn(async move {
        if let Err(err) = stdin.write_all(input.as_bytes()).await {
            tracing::debug!(%err, "child stdin write failed");
        }
        let _ = stdin.shutdown().await;
    }))
}

/// Kill the child and, on Windows, its whole process tree.
async fn kill_tree(child: &mut tokio::process::Child) {
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        let mut tk = tokio::process::Command::new("taskkill");
        tk.args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            tk.creation_flags(CREATE_NO_WINDOW);
        }
        if let Ok(mut c) = tk.spawn() {
            let _ = tokio::time::timeout(Duration::from_secs(5), c.wait()).await;
        }
    }
    if let Err(err) = child.kill().await {
        tracing::debug!(%err, "kill failed (process probably already exited)");
    }
}

async fn read_all<R: AsyncRead + Unpin>(reader: Option<R>) -> Vec<u8> {
    let mut buf = Vec::new();
    if let Some(mut r) = reader {
        if let Err(err) = r.read_to_end(&mut buf).await {
            tracing::debug!(%err, "output read error");
        }
    }
    buf
}

async fn pump_lines<R>(reader: R, tx: mpsc::Sender<StreamLine>, is_stderr: bool)
where
    R: AsyncRead + Unpin,
{
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::with_capacity(512);
    loop {
        buf.clear();
        // Bounded read: a line without '\n' can never grow past MAX_LINE_BYTES.
        let mut limited = (&mut reader).take(MAX_LINE_BYTES as u64);
        match limited.read_until(b'\n', &mut buf).await {
            Ok(0) => break,
            Ok(_) => {
                let line = decode_line(&buf);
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

fn timeout_error(spec: &CommandSpec, t: Duration) -> CoreError {
    CoreError::Timeout {
        command: spec.display(),
        seconds: t.as_secs() + u64::from(t.subsec_nanos() > 0),
    }
}

#[async_trait]
impl CommandRunner for TokioCommandRunner {
    #[tracing::instrument(level = "debug", skip(self, spec), fields(cmd = %spec))]
    async fn run(&self, spec: &CommandSpec) -> Result<CommandOutput> {
        let mut child = self.spawn(spec)?;
        let stdin_task = spawn_stdin_writer(&mut child, spec.stdin.as_deref());
        let stdout_task = tokio::spawn(read_all(child.stdout.take()));
        let stderr_task = tokio::spawn(read_all(child.stderr.take()));

        let status = match spec.timeout {
            Some(t) => match tokio::time::timeout(t, child.wait()).await {
                Ok(status) => status?,
                Err(_) => {
                    tracing::warn!(timeout = ?t, "command timed out; killing it");
                    kill_tree(&mut child).await;
                    stdout_task.abort();
                    stderr_task.abort();
                    if let Some(h) = stdin_task {
                        h.abort();
                    }
                    return Err(timeout_error(spec, t));
                }
            },
            None => child.wait().await?,
        };

        // Grandchildren may inherit the pipes; don't hang on them forever.
        let drain = async {
            let out = stdout_task.await.unwrap_or_default();
            let err = stderr_task.await.unwrap_or_default();
            (out, err)
        };
        let (stdout, stderr) = match tokio::time::timeout(PIPE_DRAIN_GRACE, drain).await {
            Ok(v) => v,
            Err(_) => {
                tracing::debug!("output pipes still open after exit; returning partial output");
                (Vec::new(), Vec::new())
            }
        };
        if let Some(h) = stdin_task {
            h.abort();
        }
        Ok(CommandOutput {
            code: status.code(),
            stdout: decode_output(&stdout),
            stderr: decode_output(&stderr),
        })
    }

    #[tracing::instrument(level = "debug", skip(self, spec), fields(cmd = %spec))]
    async fn stream(&self, spec: &CommandSpec) -> Result<LineStream> {
        let mut child = self.spawn(spec)?;
        let stdin_task = spawn_stdin_writer(&mut child, spec.stdin.as_deref());

        let (tx, rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        let cancel = CancellationToken::new();

        let mut pumps: Vec<JoinHandle<()>> = Vec::with_capacity(2);
        if let Some(stdout) = child.stdout.take() {
            pumps.push(tokio::spawn(pump_lines(stdout, tx.clone(), false)));
        }
        if let Some(stderr) = child.stderr.take() {
            pumps.push(tokio::spawn(pump_lines(stderr, tx.clone(), true)));
        }

        let token = cancel.clone();
        tokio::spawn(async move {
            let code = tokio::select! {
                status = child.wait() => status.ok().and_then(|s| s.code()),
                () = token.cancelled() => {
                    kill_tree(&mut child).await;
                    None
                }
            };
            // Let readers flush remaining output, but never wait forever.
            let drain = async {
                for p in pumps.iter_mut() {
                    let _ = p.await;
                }
            };
            tokio::select! {
                () = drain => {}
                () = tokio::time::sleep(PIPE_DRAIN_GRACE) => {
                    tracing::debug!("output pipes still open after exit; abandoning readers");
                }
            }
            for p in &pumps {
                p.abort();
            }
            if let Some(h) = stdin_task {
                h.abort();
            }
            let _ = tx.send(StreamLine::Exit(code)).await;
        });

        Ok(LineStream::from_parts(rx, cancel))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_success_maps_failure() {
        let spec = CommandSpec::new("x").arg("y");
        let err = CommandOutput::failed(2, "boom")
            .ensure_success(&spec)
            .unwrap_err();
        assert!(err.to_string().contains("boom"));
        let err = CommandOutput {
            code: Some(1),
            stdout: "only stdout".into(),
            stderr: " ".into(),
        }
        .ensure_success(&spec)
        .unwrap_err();
        assert!(err.to_string().contains("only stdout"));
    }

    #[test]
    fn display_redacts_secrets() {
        let spec = CommandSpec::new("zsign")
            .args(["-k", "my cert.p12", "-p"])
            .secret_arg("hunter2")
            .env("SECRET", "x");
        let d = spec.display();
        assert_eq!(d, r#"zsign -k "my cert.p12" -p ***"#);
        assert!(!spec.to_string().contains("hunter2"));
        assert!(spec.has_env("secret"));
    }

    #[test]
    fn display_redacts_password_flags_heuristically() {
        // No secret_arg used: flags alone trigger masking.
        let spec = CommandSpec::new("zsign").args([
            "-k",
            "cert.p12",
            "-p",
            "hunter2",
            "-m",
            "app.mobileprovision",
            "-o",
            "out.ipa",
            "in.ipa",
        ]);
        let d = spec.redacted_display();
        assert_eq!(
            d,
            "zsign -k cert.p12 -p *** -m app.mobileprovision -o out.ipa in.ipa"
        );
        assert!(!d.contains("hunter2"));

        let spec = CommandSpec::new("tool").args([
            "--PASSWORD",
            "s3cr3t",
            "--token=abc",
            "api_token=xyz",
            "-P",
            "pw two",
            "bypass=1",
            "--pass=zz",
            "keychain-password=kp",
        ]);
        let d = spec.display();
        for leaked in ["s3cr3t", "abc", "xyz", "pw two", "zz", "kp"] {
            assert!(!d.contains(leaked), "{leaked} leaked in {d}");
        }
        assert!(d.contains("bypass=1"));
        assert!(d.contains("--token=***"));
        assert_eq!(format!("{spec}"), d);

        // Errors built from the spec are redacted too.
        let err = CommandOutput::failed(1, "bad password")
            .ensure_success(&CommandSpec::new("zsign").args(["-p", "hunter2"]))
            .unwrap_err();
        assert!(!err.to_string().contains("hunter2"));
        let err = timeout_error(
            &CommandSpec::new("x").args(["--password", "hunter2"]),
            Duration::from_secs(1),
        );
        assert!(!err.to_string().contains("hunter2"));
        assert!(is_password_flag("-p") && !is_password_flag("-k"));
    }

    #[test]
    fn decoding() {
        assert_eq!(decode_output(b"hello"), "hello");
        assert_eq!(decode_output(b"\xEF\xBB\xBFhi"), "hi");
        assert_eq!(decode_output(b"bad \xFF byte"), "bad \u{FFFD} byte");
        let utf16: Vec<u8> = "Ubuntu\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(decode_output(&utf16), "Ubuntu\r\n");
        let mut bom = vec![0xFF, 0xFE];
        bom.extend("é".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(decode_output(&bom), "é");
        assert_eq!(decode_output(b""), "");
    }

    #[test]
    fn utf16_lines_split_on_newline() {
        let bytes: Vec<u8> = "a1\r\nb2\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let lines: Vec<String> = bytes
            .split_inclusive(|b| *b == b'\n')
            .map(decode_line)
            .filter(|l| !l.is_empty())
            .collect();
        assert_eq!(lines, vec!["a1", "b2"]);
        assert_eq!(decode_line(b"plain\r\n"), "plain");
    }

    #[test]
    fn which_resolution() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().to_path_buf();
        std::fs::write(d.join("flutter.bat"), "@echo off").unwrap();
        std::fs::write(d.join("tool"), "#!/bin/sh").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(d.join("tool"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        let ext = Some(OsStr::new(".COM;.EXE;.BAT;.CMD"));
        // Windows semantics: PATHEXT expansion, extension-less file ignored.
        assert_eq!(
            which_in("flutter", std::slice::from_ref(&d), None, ext, true),
            Some(d.join("flutter.bat"))
        );
        assert_eq!(
            which_in("tool", std::slice::from_ref(&d), None, ext, true),
            None
        );
        assert_eq!(
            which_in("flutter.bat", std::slice::from_ref(&d), None, ext, true),
            Some(d.join("flutter.bat"))
        );
        // Found through PATH rather than extra dirs.
        let path = std::env::join_paths([d.clone()]).unwrap();
        assert_eq!(
            which_in("flutter", &[], Some(&path), ext, true),
            Some(d.join("flutter.bat"))
        );
        // Unix semantics: exact name only.
        #[cfg(unix)]
        assert_eq!(
            which_in("tool", std::slice::from_ref(&d), None, None, false),
            Some(d.join("tool"))
        );
        assert_eq!(
            which_in("flutter", std::slice::from_ref(&d), None, None, false),
            None
        );
        // Explicit paths are checked directly.
        let full = d.join("flutter").to_string_lossy().into_owned();
        assert_eq!(
            which_in(&full, &[], None, ext, true),
            Some(d.join("flutter.bat"))
        );
        assert_eq!(which_in("missing", &[d], None, ext, true), None);
        assert_eq!(which_in("", &[], None, None, true), None);
    }

    #[test]
    fn timeout_seconds_round_up() {
        let spec = CommandSpec::new("x");
        assert!(matches!(
            timeout_error(&spec, Duration::from_millis(1500)),
            CoreError::Timeout { seconds: 2, .. }
        ));
        assert!(matches!(
            timeout_error(&spec, Duration::from_secs(3)),
            CoreError::Timeout { seconds: 3, .. }
        ));
    }

    // --- Real-process tests (only OS built-ins; no Docker / WSL / devices) ---

    #[cfg(windows)]
    fn shell(script: &str) -> CommandSpec {
        CommandSpec::new("cmd").args(["/D", "/C", script])
    }

    #[cfg(not(windows))]
    fn shell(script: &str) -> CommandSpec {
        CommandSpec::new("sh").args(["-c", script])
    }

    #[cfg(windows)]
    fn sleep_spec(secs: u32) -> CommandSpec {
        CommandSpec::new("ping").args(["-n", &(secs + 1).to_string(), "127.0.0.1"])
    }

    #[cfg(not(windows))]
    fn sleep_spec(secs: u32) -> CommandSpec {
        CommandSpec::new("sleep").arg(secs.to_string())
    }

    #[tokio::test]
    async fn tokio_runner_runs_and_captures() {
        let r = TokioCommandRunner::default();
        let out = r.run(&shell("echo hello")).await.unwrap();
        assert!(out.success());
        assert_eq!(out.stdout.trim(), "hello");

        let out = r.run(&shell("exit 3")).await.unwrap();
        assert_eq!(out.code, Some(3));
        assert!(r.run_checked(&shell("exit 3")).await.is_err());
    }

    #[tokio::test]
    async fn tokio_runner_missing_binary() {
        let r = TokioCommandRunner::default();
        let err = r
            .run(&CommandSpec::new("definitely-not-a-real-binary-winios"))
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::BinaryNotFound(_)), "{err:?}");
    }

    #[tokio::test]
    async fn tokio_runner_stdin() {
        let r = TokioCommandRunner::default();
        #[cfg(windows)]
        let spec = CommandSpec::new("findstr").arg("x");
        #[cfg(not(windows))]
        let spec = CommandSpec::new("cat");
        let out = r.run(&spec.stdin("x marks\n")).await.unwrap();
        assert_eq!(out.stdout.trim(), "x marks");
    }

    #[tokio::test]
    async fn tokio_runner_timeout_kills() {
        let r = TokioCommandRunner::default();
        let started = std::time::Instant::now();
        let err = r
            .run(&sleep_spec(20).timeout(Duration::from_millis(300)))
            .await
            .unwrap_err();
        assert!(
            matches!(err, CoreError::Timeout { seconds: 1, .. }),
            "{err:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(15));
    }

    #[tokio::test]
    async fn tokio_runner_run_with_cancel() {
        let r = TokioCommandRunner::default();
        let token = CancellationToken::new();
        let t2 = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            t2.cancel();
        });
        let started = std::time::Instant::now();
        let err = r
            .run_with_cancel(&sleep_spec(20), &token)
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(15));
    }

    #[tokio::test]
    async fn tokio_runner_streams_lines() {
        let r = TokioCommandRunner::default();
        let mut s = r.stream(&shell("echo one&& echo two")).await.unwrap();
        let mut lines = Vec::new();
        let mut exit = None;
        while let Some(item) = s.next_line().await {
            match item {
                StreamLine::Stdout(l) => lines.push(l.trim().to_string()),
                StreamLine::Stderr(_) => {}
                StreamLine::Exit(c) => exit = Some(c),
            }
        }
        assert_eq!(lines, vec!["one", "two"]);
        assert_eq!(exit, Some(Some(0)));
    }

    #[tokio::test]
    async fn tokio_runner_stream_cancel_kills() {
        let r = TokioCommandRunner::default();
        let mut s = r.stream(&sleep_spec(30)).await.unwrap();
        let started = std::time::Instant::now();
        s.cancel();
        let mut exit = None;
        while let Some(item) = tokio::time::timeout(Duration::from_secs(15), s.next_line())
            .await
            .unwrap()
        {
            if let StreamLine::Exit(c) = item {
                exit = Some(c);
            }
        }
        assert_eq!(exit, Some(None));
        assert!(started.elapsed() < Duration::from_secs(15));
    }
}
