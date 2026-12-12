//! Safe wrappers around the `git` CLI.
//!
//! Every invocation uses an argument array (never a shell string), so repository
//! paths and revisions cannot inject commands. Each call carries a timeout, an
//! output cap, an accepted exit-code set and an optional cancellation token, and
//! failures are collapsed into one diagnostic line by [`describe_failure`].

use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use async_trait::async_trait;
use regex::Regex;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep_until, Instant};

use crate::error::CoreError;

/// Default per-call timeout, matching the reference.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);
/// Timeout used by network-touching commands (`pull`, `fetch`).
pub const REMOTE_TIMEOUT: Duration = Duration::from_secs(180);
/// Default stdout cap (32 MiB).
pub const DEFAULT_MAX_BUFFER: usize = 32 * 1024 * 1024;
/// How much stderr is kept for diagnostics; git's cause is always at the head.
pub const STDERR_LIMIT: usize = 64 * 1024;

/// Lines git prefixes with its actual diagnosis rather than generic advice.
static DIAGNOSTIC_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:fatal|error|warning|remote|ssh|hint):").expect("diagnostic regex")
});

/// Collapse git's stderr into one short line that keeps the root cause.
///
/// Git prints the cause on a prefixed line and follows it with generic advice,
/// so prefixed lines win; at most three are joined, and the result is capped.
pub fn describe_failure(stderr: &str, fallback: &str) -> String {
    let lines: Vec<&str> = stderr
        .split('\n')
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return fallback.to_string();
    }
    let diagnostic: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| DIAGNOSTIC_LINE.is_match(line))
        .collect();
    let source = if diagnostic.is_empty() {
        &lines
    } else {
        &diagnostic
    };
    let text = source
        .iter()
        .take(3)
        .copied()
        .collect::<Vec<_>>()
        .join(" · ");
    if text.chars().count() > 400 {
        let mut truncated: String = text.chars().take(399).collect();
        truncated.push('…');
        truncated
    } else {
        text
    }
}

/// Cooperative cancellation shared by every git call of one request.
#[derive(Debug, Clone)]
pub struct Cancellation {
    sender: watch::Sender<bool>,
}

impl Cancellation {
    pub fn new() -> Self {
        let (sender, _receiver) = watch::channel(false);
        Self { sender }
    }

    /// Ask every in-flight call to stop.
    ///
    /// `send_replace` updates the stored value even when no receiver exists
    /// yet, so a token cancelled before a call starts still reports
    /// [`Cancellation::is_cancelled`] afterwards.
    pub fn cancel(&self) {
        self.sender.send_replace(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.sender.borrow()
    }

    /// Resolves once [`Cancellation::cancel`] has been called.
    pub async fn cancelled(&self) {
        let mut receiver = self.sender.subscribe();
        if *receiver.borrow() {
            return;
        }
        while receiver.changed().await.is_ok() {
            if *receiver.borrow() {
                return;
            }
        }
    }
}

impl Default for Cancellation {
    fn default() -> Self {
        Self::new()
    }
}

/// One fully-specified git invocation.
#[derive(Debug, Clone)]
pub struct GitSpec {
    pub args: Vec<String>,
    pub max_buffer: usize,
    pub ok_codes: Vec<i32>,
    pub timeout: Duration,
    pub cancellation: Option<Cancellation>,
}

impl GitSpec {
    /// Build a spec from the arguments that follow `git -C <repo>`.
    pub fn new<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            args: args.into_iter().map(Into::into).collect(),
            max_buffer: DEFAULT_MAX_BUFFER,
            ok_codes: vec![0],
            timeout: DEFAULT_TIMEOUT,
            cancellation: None,
        }
    }

    /// Append one argument (useful for values that must not be pre-joined).
    pub fn arg(mut self, argument: impl Into<String>) -> Self {
        self.args.push(argument.into());
        self
    }

    /// Cap how much stdout is accepted before the call is killed.
    pub fn max_buffer(mut self, bytes: usize) -> Self {
        self.max_buffer = bytes;
        self
    }

    /// Exit codes that count as success (`git diff --no-index` uses 1).
    pub fn ok_codes(mut self, codes: impl IntoIterator<Item = i32>) -> Self {
        self.ok_codes = codes.into_iter().collect();
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn cancellation(mut self, cancellation: Cancellation) -> Self {
        self.cancellation = Some(cancellation);
        self
    }
}

/// What a streaming consumer wants to happen after a line was handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamControl {
    Continue,
    Stop,
}

/// Result of a streaming git call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamOutcome {
    pub code: i32,
    /// True when the consumer stopped the stream early.
    pub stopped: bool,
}

/// Injectable git backend.
///
/// The trait exists so the service layer can be tested against a scripted
/// implementation without spawning processes, and so a future in-process
/// backend can replace the CLI without touching the operation semantics.
#[async_trait]
pub trait GitCli: Send + Sync {
    /// Run git and return its stdout.
    async fn run(&self, repo: &Path, spec: &GitSpec) -> Result<String, CoreError>;

    /// Run git and hand every stdout line to `on_line` until it stops or the
    /// stream ends.
    async fn stream(
        &self,
        repo: &Path,
        spec: &GitSpec,
        on_line: &mut (dyn for<'a> FnMut(&'a str) -> StreamControl + Send),
    ) -> Result<StreamOutcome, CoreError>;
}

/// A [`GitCli`] that installs one shared [`Cancellation`] on every call.
///
/// The operation layer builds specs ad hoc, one per git invocation, so a
/// server-wide token cannot be threaded through call sites by hand without
/// missing one. This decorator applies it at the backend boundary instead:
/// every [`GitSpec`] that reaches the real backend carries a token, whether it
/// came from `run`, `stream`, the repository scan or a metadata probe.
///
/// Precedence: a spec that already carries its own token keeps it — the backend
/// cancels on it — and the shared token is enforced on top, so cancelling
/// either one cancels the call. An explicit per-request token therefore narrows
/// a call, it never outlives the server token: shutdown cannot be bypassed by a
/// request that scoped its own cancellation. The shared token is *enforced*
/// here rather than folded into the spec because folding would need one
/// forwarder task per call; aborting the future is enough, since a dropped
/// `git` child is killed by `kill_on_drop`.
#[derive(Clone)]
pub struct CancellingGit {
    inner: Arc<dyn GitCli>,
    cancellation: Cancellation,
}

impl CancellingGit {
    /// Wrap `inner`, ready to be handed to [`crate::Core`].
    pub fn wrap(inner: Arc<dyn GitCli>, cancellation: Cancellation) -> Arc<dyn GitCli> {
        Arc::new(Self {
            inner,
            cancellation,
        })
    }

    /// The shared token this backend installs while one is not supplied.
    pub fn cancellation(&self) -> &Cancellation {
        &self.cancellation
    }

    /// The spec the inner backend actually sees.
    pub fn effective_spec(&self, spec: &GitSpec) -> GitSpec {
        let mut effective = spec.clone();
        if effective.cancellation.is_none() {
            effective.cancellation = Some(self.cancellation.clone());
        }
        effective
    }

    /// Await `call`, aborting it as soon as the shared token fires.
    ///
    /// A token that is already cancelled never spawns anything: that is what
    /// makes `shutdown_and_wait` cheap when requests are still queued.
    async fn guard<T>(
        &self,
        call: impl std::future::Future<Output = Result<T, CoreError>>,
    ) -> Result<T, CoreError> {
        if self.cancellation.is_cancelled() {
            return Err(CoreError::cancelled());
        }
        tokio::select! {
            result = call => result,
            () = self.cancellation.cancelled() => Err(CoreError::cancelled()),
        }
    }
}

impl std::fmt::Debug for CancellingGit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CancellingGit")
            .field("cancelled", &self.cancellation.is_cancelled())
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl GitCli for CancellingGit {
    async fn run(&self, repo: &Path, spec: &GitSpec) -> Result<String, CoreError> {
        let effective = self.effective_spec(spec);
        self.guard(self.inner.run(repo, &effective)).await
    }

    async fn stream(
        &self,
        repo: &Path,
        spec: &GitSpec,
        on_line: &mut (dyn for<'a> FnMut(&'a str) -> StreamControl + Send),
    ) -> Result<StreamOutcome, CoreError> {
        let effective = self.effective_spec(spec);
        self.guard(self.inner.stream(repo, &effective, on_line))
            .await
    }
}

/// The real `git` executable.
#[derive(Debug, Clone)]
pub struct SystemGit {
    program: String,
    default_timeout: Duration,
    default_max_buffer: usize,
    extra_env: Vec<(String, String)>,
}

impl SystemGit {
    pub fn new() -> Self {
        Self {
            program: "git".to_string(),
            default_timeout: DEFAULT_TIMEOUT,
            default_max_buffer: DEFAULT_MAX_BUFFER,
            extra_env: Vec::new(),
        }
    }

    /// Point at a different executable (tests, or a bundled git).
    pub fn with_program(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            ..Self::new()
        }
    }

    pub fn with_default_timeout(mut self, timeout: Duration) -> Self {
        self.default_timeout = timeout;
        self
    }

    pub fn with_default_max_buffer(mut self, bytes: usize) -> Self {
        self.default_max_buffer = bytes;
        self
    }

    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.extra_env.push((key.into(), value.into()));
        self
    }

    fn command(&self, repo: &Path, spec: &GitSpec) -> Command {
        let mut command = Command::new(&self.program);
        command.arg("-C").arg(repo).args(&spec.args);
        // Read-only commands must not take the index lock.
        command.env("GIT_OPTIONAL_LOCKS", "0");
        for (key, value) in &self.extra_env {
            command.env(key, value);
        }
        // These would silently point git at a repository we never resolved.
        for key in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY",
        ] {
            command.env_remove(key);
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    }

    fn timeout_for(&self, spec: &GitSpec) -> Duration {
        if spec.timeout.is_zero() {
            self.default_timeout
        } else {
            spec.timeout
        }
    }

    fn max_buffer_for(&self, spec: &GitSpec) -> usize {
        if spec.max_buffer == 0 {
            self.default_max_buffer
        } else {
            spec.max_buffer
        }
    }
}

impl Default for SystemGit {
    fn default() -> Self {
        Self::new()
    }
}

enum CappedRead {
    Complete(Vec<u8>),
    TooLarge,
}

async fn read_capped<R>(mut reader: R, limit: usize) -> CappedRead
where
    R: AsyncRead + Unpin,
{
    let mut collected = Vec::new();
    let mut chunk = vec![0u8; 16 * 1024];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => return CappedRead::Complete(collected),
            Ok(read) => {
                collected.extend_from_slice(&chunk[..read]);
                if collected.len() > limit {
                    return CappedRead::TooLarge;
                }
            }
            Err(_) => return CappedRead::Complete(collected),
        }
    }
}

enum RunOutcome {
    Exited(std::io::Result<std::process::ExitStatus>),
    TimedOut,
    Cancelled,
    TooLarge,
}

fn spawn_failure(error: std::io::Error) -> CoreError {
    CoreError::git(format!("spawn git: {error}"), -1)
}

fn no_pipe(stream: &str) -> CoreError {
    CoreError::git(format!("spawn git: {stream} pipe unavailable"), -1)
}

#[async_trait]
impl GitCli for SystemGit {
    async fn run(&self, repo: &Path, spec: &GitSpec) -> Result<String, CoreError> {
        let mut child = self.command(repo, spec).spawn().map_err(spawn_failure)?;
        let stdout = child.stdout.take().ok_or_else(|| no_pipe("stdout"))?;
        let stderr = child.stderr.take().ok_or_else(|| no_pipe("stderr"))?;

        let limit = self.max_buffer_for(spec);
        let (sender, mut receiver) = mpsc::channel::<CappedRead>(1);
        tokio::spawn(async move {
            let result = read_capped(stdout, limit).await;
            let _ = sender.send(result).await;
        });
        let stderr_task = tokio::spawn(read_capped(stderr, STDERR_LIMIT));

        let cancellation = spec.cancellation.clone();
        let cancelled = async move {
            match cancellation {
                Some(token) => token.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::pin!(cancelled);
        let deadline = sleep_until(Instant::now() + self.timeout_for(spec));
        tokio::pin!(deadline);

        let mut stdout_bytes: Option<Vec<u8>> = None;
        let mut stdout_done = false;

        let outcome = {
            let waiter = child.wait();
            tokio::pin!(waiter);
            loop {
                tokio::select! {
                    biased;
                    () = &mut cancelled => break RunOutcome::Cancelled,
                    () = &mut deadline => break RunOutcome::TimedOut,
                    message = receiver.recv(), if !stdout_done => {
                        match message {
                            Some(CappedRead::Complete(bytes)) => {
                                stdout_bytes = Some(bytes);
                                stdout_done = true;
                            }
                            Some(CappedRead::TooLarge) => break RunOutcome::TooLarge,
                            None => stdout_done = true,
                        }
                    }
                    status = &mut waiter => break RunOutcome::Exited(status),
                }
            }
        };

        let status = match outcome {
            RunOutcome::Exited(Ok(status)) => status,
            RunOutcome::Exited(Err(error)) => return Err(error.into()),
            RunOutcome::TimedOut => {
                let _ = child.kill().await;
                return Err(CoreError::git("git command timed out", -1));
            }
            RunOutcome::Cancelled => {
                let _ = child.kill().await;
                return Err(CoreError::cancelled());
            }
            RunOutcome::TooLarge => {
                let _ = child.kill().await;
                return Err(CoreError::git("stdout maxBuffer length exceeded", -1));
            }
        };

        if !stdout_done {
            match receiver.recv().await {
                Some(CappedRead::Complete(bytes)) => stdout_bytes = Some(bytes),
                Some(CappedRead::TooLarge) => {
                    return Err(CoreError::git("stdout maxBuffer length exceeded", -1));
                }
                None => stdout_bytes = Some(Vec::new()),
            }
        }
        let stdout_bytes = stdout_bytes.unwrap_or_default();
        let stderr_bytes = match stderr_task.await {
            Ok(CappedRead::Complete(bytes)) => bytes,
            Ok(CappedRead::TooLarge) => Vec::new(),
            Err(_) => Vec::new(),
        };

        let code = status.code().unwrap_or(-1);
        if !spec.ok_codes.contains(&code) {
            let stderr = String::from_utf8_lossy(&stderr_bytes);
            let fallback = format!(
                "Command failed: git -C {} {}",
                repo.display(),
                spec.args.join(" ")
            );
            return Err(CoreError::git(describe_failure(&stderr, &fallback), code));
        }
        Ok(String::from_utf8_lossy(&stdout_bytes).into_owned())
    }

    async fn stream(
        &self,
        repo: &Path,
        spec: &GitSpec,
        on_line: &mut (dyn for<'a> FnMut(&'a str) -> StreamControl + Send),
    ) -> Result<StreamOutcome, CoreError> {
        let mut child = self.command(repo, spec).spawn().map_err(spawn_failure)?;
        let stdout = child.stdout.take().ok_or_else(|| no_pipe("stdout"))?;
        let stderr = child.stderr.take().ok_or_else(|| no_pipe("stderr"))?;
        let stderr_task = tokio::spawn(read_capped(stderr, STDERR_LIMIT));

        let mut lines = BufReader::new(stdout).lines();
        let cancellation = spec.cancellation.clone();
        let cancelled = async move {
            match cancellation {
                Some(token) => token.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::pin!(cancelled);
        let deadline = sleep_until(Instant::now() + self.timeout_for(spec));
        tokio::pin!(deadline);

        let mut stopped = false;
        let mut timed_out = false;
        let mut cancelled_early = false;
        let mut read_error: Option<std::io::Error> = None;

        loop {
            tokio::select! {
                biased;
                () = &mut cancelled => {
                    cancelled_early = true;
                    let _ = child.start_kill();
                    break;
                }
                () = &mut deadline => {
                    timed_out = true;
                    let _ = child.start_kill();
                    break;
                }
                line = lines.next_line() => match line {
                    Ok(Some(text)) => {
                        if on_line(&text) == StreamControl::Stop {
                            stopped = true;
                            let _ = child.start_kill();
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        read_error = Some(error);
                        let _ = child.start_kill();
                        break;
                    }
                },
            }
        }

        let status = child.wait().await;

        // Only a genuine failure needs the stderr diagnosis. Everything else
        // (cancelled, timed out, consumer satisfied, accepted exit code) is
        // decided without it, and must not drain a pipe that a killed child's
        // grandchildren can still hold open: that would turn a prompt
        // cancellation back into a wait for the command's own timeout.
        if cancelled_early {
            stderr_task.abort();
            return Err(CoreError::cancelled());
        }
        if timed_out {
            stderr_task.abort();
            return Err(CoreError::git("git command timed out", -1));
        }
        if let Some(error) = read_error {
            stderr_task.abort();
            return Err(error.into());
        }

        let code = match &status {
            Ok(status) => status.code().unwrap_or(-1),
            Err(error) => {
                stderr_task.abort();
                return Err(CoreError::git(format!("git command failed: {error}"), -1));
            }
        };
        if stopped {
            stderr_task.abort();
            return Ok(StreamOutcome {
                code,
                stopped: true,
            });
        }
        if code == 0 {
            stderr_task.abort();
            return Ok(StreamOutcome {
                code,
                stopped: false,
            });
        }

        let stderr_bytes = match stderr_task.await {
            Ok(CappedRead::Complete(bytes)) => bytes,
            Ok(CappedRead::TooLarge) => Vec::new(),
            Err(_) => Vec::new(),
        };
        let stderr = String::from_utf8_lossy(&stderr_bytes);
        let fallback = format!(
            "Command failed: git -C {} {}",
            repo.display(),
            spec.args.join(" ")
        );
        Err(CoreError::git(describe_failure(&stderr, &fallback), code))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describe_failure_prefers_diagnostic_lines() {
        let stderr = "Cloning into 'x'...\nfatal: repository 'x' does not exist\nPlease make sure you have the correct access rights";
        assert_eq!(
            describe_failure(stderr, "fallback"),
            "fatal: repository 'x' does not exist"
        );
    }

    #[test]
    fn describe_failure_keeps_at_most_three_lines() {
        let stderr = "fatal: one\nerror: two\nwarning: three\nremote: four";
        assert_eq!(
            describe_failure(stderr, "fallback"),
            "fatal: one · error: two · warning: three"
        );
    }

    #[test]
    fn describe_failure_uses_all_lines_when_none_are_diagnostic() {
        let stderr = "From /repo/origin.git\n ! [rejected] feature -> feature (non-fast-forward)";
        assert_eq!(
            describe_failure(stderr, "fallback"),
            "From /repo/origin.git · ! [rejected] feature -> feature (non-fast-forward)"
        );
    }

    #[test]
    fn describe_failure_falls_back_on_empty_stderr() {
        assert_eq!(
            describe_failure("  \n\t\n", "Command failed"),
            "Command failed"
        );
    }

    #[test]
    fn describe_failure_truncates_long_diagnostics() {
        let stderr = format!("fatal: {}", "x".repeat(500));
        let described = describe_failure(&stderr, "fallback");
        assert_eq!(described.chars().count(), 400);
        assert!(described.ends_with('…'));
    }

    #[test]
    fn describe_failure_is_case_insensitive_for_prefixes() {
        assert_eq!(
            describe_failure("FATAL: nope\nmore", "fallback"),
            "FATAL: nope"
        );
    }

    #[test]
    fn git_spec_defaults_match_the_reference_limits() {
        let spec = GitSpec::new(["status"]);
        assert_eq!(spec.max_buffer, DEFAULT_MAX_BUFFER);
        assert_eq!(spec.timeout, DEFAULT_TIMEOUT);
        assert_eq!(spec.ok_codes, vec![0]);
        assert!(spec.cancellation.is_none());
    }

    #[test]
    fn git_spec_builder_overrides_limits_and_keeps_argument_order() {
        let cancellation = Cancellation::new();
        let spec = GitSpec::new(["diff", "--no-index"])
            .arg("--")
            .arg("/dev/null")
            .max_buffer(1024)
            .ok_codes([0, 1])
            .timeout(Duration::from_millis(5))
            .cancellation(cancellation.clone());
        assert_eq!(spec.args, vec!["diff", "--no-index", "--", "/dev/null"]);
        assert_eq!(spec.max_buffer, 1024);
        assert_eq!(spec.ok_codes, vec![0, 1]);
        assert_eq!(spec.timeout, Duration::from_millis(5));
        assert!(spec.cancellation.is_some());
        assert!(!cancellation.is_cancelled());
        cancellation.cancel();
        assert!(cancellation.is_cancelled());
    }

    #[tokio::test]
    async fn cancellation_resolves_after_cancel() {
        let cancellation = Cancellation::new();
        let trigger = cancellation.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            trigger.cancel();
        });
        tokio::time::timeout(Duration::from_secs(2), cancellation.cancelled())
            .await
            .expect("cancellation should resolve");
    }

    #[tokio::test]
    async fn missing_repository_reports_a_git_error() {
        let git = SystemGit::new();
        let error = git
            .run(
                Path::new("/nonexistent/revision-core-test"),
                &GitSpec::new(["status"]),
            )
            .await
            .expect_err("git must fail outside a repository");
        assert!(error.is_git());
        assert_eq!(error.status(), 502);
    }

    #[tokio::test]
    async fn unknown_program_reports_a_spawn_error() {
        let git = SystemGit::with_program("/nonexistent/git-binary");
        let error = git
            .run(Path::new("/tmp"), &GitSpec::new(["status"]))
            .await
            .expect_err("spawn must fail");
        assert!(error.is_git());
        assert!(error.api_message().contains("spawn git"));
    }
}
