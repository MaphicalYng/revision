//! Cancellation contract of the core: the shared token really reaches every
//! [`GitSpec`], an explicit per-call token composes with it, and a cancelled
//! call kills the `git` child instead of waiting for the timeout.

mod support;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use revision_core::{
    Cancellation, CancellingGit, Core, CoreError, GitCli, GitSpec, StreamControl, StreamOutcome,
    SystemGit,
};
use support::Fixture;

/// One decorated call, as the inner backend saw it.
struct Record {
    args: Vec<String>,
    cancellation: Option<Cancellation>,
}

/// Inner backend that records the spec it was handed and returns immediately.
#[derive(Default)]
struct RecordingGit {
    records: Mutex<Vec<Record>>,
}

impl RecordingGit {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn records(&self) -> Vec<(Vec<String>, Option<Cancellation>)> {
        self.records
            .lock()
            .expect("records lock")
            .iter()
            .map(|record| (record.args.clone(), record.cancellation.clone()))
            .collect()
    }

    fn push(&self, spec: &GitSpec) {
        self.records.lock().expect("records lock").push(Record {
            args: spec.args.clone(),
            cancellation: spec.cancellation.clone(),
        });
    }
}

#[async_trait::async_trait]
impl GitCli for RecordingGit {
    async fn run(&self, _repo: &Path, spec: &GitSpec) -> Result<String, CoreError> {
        self.push(spec);
        Ok(String::new())
    }

    async fn stream(
        &self,
        _repo: &Path,
        spec: &GitSpec,
        _on_line: &mut (dyn for<'a> FnMut(&'a str) -> StreamControl + Send),
    ) -> Result<StreamOutcome, CoreError> {
        self.push(spec);
        Ok(StreamOutcome {
            code: 0,
            stopped: false,
        })
    }
}

#[tokio::test]
async fn the_shared_token_is_installed_on_run_and_stream_specs() {
    let inner = RecordingGit::new();
    let shared = Cancellation::new();
    let git = CancellingGit::wrap(inner.clone(), shared.clone());

    git.run(
        Path::new("/tmp"),
        &GitSpec::new(["rev-parse", "--abbrev-ref", "HEAD"]),
    )
    .await
    .expect("run");
    let mut on_line = |_line: &str| StreamControl::Continue;
    git.stream(Path::new("/tmp"), &GitSpec::new(["log"]), &mut on_line)
        .await
        .expect("stream");

    let records = inner.records();
    assert_eq!(records.len(), 2);
    for (args, cancellation) in &records {
        let token = cancellation
            .as_ref()
            .unwrap_or_else(|| panic!("spec {args:?} reached the backend without a token"));
        assert!(!token.is_cancelled());
    }

    // The tokens on the specs are not copies that merely look similar: they
    // fire with the server token.
    shared.cancel();
    for (args, cancellation) in &records {
        let token = cancellation.as_ref().expect("token");
        assert!(token.is_cancelled(), "spec {args:?} carries a dead token");
    }
}

/// Inner backend that blocks until the token it was handed fires, recording it
/// first so the test can tell *which* token the spec carried.
#[derive(Default)]
struct BlockingGit {
    seen: Mutex<Vec<Option<Cancellation>>>,
}

impl BlockingGit {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn seen(&self) -> Vec<Option<Cancellation>> {
        self.seen.lock().expect("seen lock").clone()
    }

    async fn block_on(&self, spec: &GitSpec) -> Result<(), CoreError> {
        self.seen
            .lock()
            .expect("seen lock")
            .push(spec.cancellation.clone());
        match &spec.cancellation {
            Some(token) => {
                token.cancelled().await;
                Err(CoreError::cancelled())
            }
            // No token means the decorator did not install one: fail instead of
            // hanging the test.
            None => Err(CoreError::git("blocking fake git got no token", -1)),
        }
    }
}

#[async_trait::async_trait]
impl GitCli for BlockingGit {
    async fn run(&self, _repo: &Path, spec: &GitSpec) -> Result<String, CoreError> {
        self.block_on(spec).await.map(|()| String::new())
    }

    async fn stream(
        &self,
        _repo: &Path,
        spec: &GitSpec,
        _on_line: &mut (dyn for<'a> FnMut(&'a str) -> StreamControl + Send),
    ) -> Result<StreamOutcome, CoreError> {
        self.block_on(spec).await?;
        Ok(StreamOutcome {
            code: 0,
            stopped: false,
        })
    }
}

/// Wait until the fake backend is inside `n` calls.
async fn wait_for_calls(inner: &BlockingGit, n: usize) {
    for _ in 0..500 {
        if inner.seen().len() >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the fake backend never reached call {n}");
}

#[tokio::test]
async fn an_explicit_spec_token_is_kept_and_the_shared_token_still_applies() {
    let inner = BlockingGit::new();
    let shared = Cancellation::new();
    let git = CancellingGit::wrap(inner.clone(), shared.clone());

    // 1. An explicit per-call token reaches the backend and cancels its call.
    let explicit = Cancellation::new();
    let spec = GitSpec::new(["log"]).cancellation(explicit.clone());
    let first_git = git.clone();
    let caller = tokio::spawn(async move { first_git.run(Path::new("/tmp"), &spec).await });
    wait_for_calls(&inner, 1).await;
    let seen = inner.seen()[0].clone().expect("the explicit token is kept");
    assert!(!seen.is_cancelled());
    assert!(!shared.is_cancelled());
    explicit.cancel();
    let error = tokio::time::timeout(Duration::from_secs(2), caller)
        .await
        .expect("the explicit token must cancel the call it scoped")
        .expect("task")
        .expect_err("cancelled");
    assert!(error.is_cancelled());

    // 2. A per-call token never shields a call from the server token.
    let explicit = Cancellation::new();
    let spec = GitSpec::new(["pull"]).cancellation(explicit.clone());
    let second_git = git.clone();
    let caller = tokio::spawn(async move { second_git.run(Path::new("/tmp"), &spec).await });
    wait_for_calls(&inner, 2).await;
    shared.cancel();
    let error = tokio::time::timeout(Duration::from_secs(2), caller)
        .await
        .expect("the shared token must cancel every in-flight call")
        .expect("task")
        .expect_err("cancelled");
    assert!(error.is_cancelled());
    assert!(
        !explicit.is_cancelled(),
        "the decorator must not cancel the request's own token"
    );
}

#[tokio::test]
async fn a_call_that_carries_no_spec_token_gets_the_shared_one() {
    let inner = RecordingGit::new();
    let shared = Cancellation::new();
    let git = CancellingGit::wrap(inner.clone(), shared.clone());

    git.run(Path::new("/tmp"), &GitSpec::new(["status"]))
        .await
        .expect("run");
    let token = inner.records()[0].1.clone().expect("token");
    shared.cancel();
    assert!(token.is_cancelled());
}

// ---------------------------------------------------------------------------
// Real subprocess behaviour. The fake `git` answers metadata instantly and
// blocks (recording its pid) on the invocation named by `FAKE_GIT_MATCH`, so a
// cancelled call has to kill an actual OS process rather than a mock.
// ---------------------------------------------------------------------------

/// A fake `git` that blocks on the invocation containing `FAKE_GIT_MATCH`.
const FAKE_GIT: &str = r#"#!/bin/sh
# Drop the `-C <repo>` pair, then decide.
shift 2
joined="$*"
if [ -n "$FAKE_GIT_MATCH" ]; then
  case "$joined" in
    *"$FAKE_GIT_MATCH"*)
      echo "$$" > "$FAKE_GIT_PIDS/$$.pid"
      exec sleep 60
      ;;
  esac
fi
case "$1" in
  branch) echo "main *" ;;
  rev-parse) echo "main" ;;
  log) printf '0123456789abcdef0123456789abcdef01234567\037Author\0372024-01-01T00:00:00+00:00\037Subject\n' ;;
  remote) echo "origin" ;;
  *) : ;;
esac
exit 0
"#;

#[cfg(unix)]
fn fake_git(fixture: &Fixture, pids: &Path, blocked: &str) -> SystemGit {
    use std::os::unix::fs::PermissionsExt;

    let script = fixture.path("fake-git");
    std::fs::write(&script, FAKE_GIT).expect("write fake git");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    SystemGit::with_program(script.to_string_lossy().into_owned())
        .with_env("FAKE_GIT_PIDS", pids.to_string_lossy().into_owned())
        .with_env("FAKE_GIT_MATCH", blocked)
}

/// Block until the fake git recorded a pid.
#[cfg(unix)]
async fn wait_for_pid(pids: &Path) -> u32 {
    for _ in 0..500 {
        if let Some(pid) = recorded_pids(pids).first().copied() {
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the fake git never started");
}

#[cfg(unix)]
fn recorded_pids(pids: &Path) -> Vec<u32> {
    let mut found = Vec::new();
    if let Ok(entries) = std::fs::read_dir(pids) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(stem) = name.strip_suffix(".pid") {
                if let Ok(pid) = stem.parse() {
                    found.push(pid);
                }
            }
        }
    }
    found.sort_unstable();
    found
}

/// `kill -0` says whether a pid still exists; a cancelled git must be reaped.
#[cfg(unix)]
fn process_exists(pid: u32) -> bool {
    std::process::Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

#[cfg(unix)]
async fn wait_until_gone(pid: u32) {
    for _ in 0..500 {
        if !process_exists(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("cancelled git child {pid} is still running");
}

#[cfg(unix)]
#[tokio::test]
async fn cancelling_the_shared_token_kills_a_running_run_child() {
    let fixture = Fixture::new();
    let repo = fixture.mkdir("repo");
    let pids: PathBuf = fixture.mkdir("pids");
    let shared = Cancellation::new();
    let git = CancellingGit::wrap(
        Arc::new(fake_git(&fixture, &pids, "pull")) as Arc<dyn GitCli>,
        shared.clone(),
    );

    let spec = GitSpec::new(["pull"]).timeout(Duration::from_secs(30));
    let caller = tokio::spawn(async move { git.run(&repo, &spec).await });
    let pid = wait_for_pid(&pids).await;
    assert!(process_exists(pid), "the fake git should be running");

    let started = Instant::now();
    shared.cancel();
    let error = tokio::time::timeout(Duration::from_secs(5), caller)
        .await
        .expect("cancellation must not wait for the 30 s timeout")
        .expect("task")
        .expect_err("a cancelled call is not a success");
    assert!(error.is_cancelled());
    assert_eq!(error.status(), 503);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "cancellation was not prompt"
    );
    wait_until_gone(pid).await;
}

#[cfg(unix)]
#[tokio::test]
async fn cancelling_the_shared_token_kills_a_running_stream_child() {
    let fixture = Fixture::new();
    let repo = fixture.mkdir("repo");
    let pids = fixture.mkdir("pids");
    let shared = Cancellation::new();
    let git = CancellingGit::wrap(
        Arc::new(fake_git(&fixture, &pids, "--branches")) as Arc<dyn GitCli>,
        shared.clone(),
    );

    let caller = tokio::spawn(async move {
        let mut seen = 0usize;
        let mut on_line = |_line: &str| {
            seen += 1;
            StreamControl::Continue
        };
        let spec = GitSpec::new(["log", "--branches"]).timeout(Duration::from_secs(30));
        let outcome = git.stream(&repo, &spec, &mut on_line).await;
        (outcome, seen)
    });
    let pid = wait_for_pid(&pids).await;

    let started = Instant::now();
    shared.cancel();
    let (outcome, seen) = tokio::time::timeout(Duration::from_secs(5), caller)
        .await
        .expect("cancellation must not wait for the 30 s timeout")
        .expect("task");
    assert_eq!(seen, 0);
    let error = outcome.expect_err("a cancelled stream is not a success");
    assert!(error.is_cancelled());
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "cancellation was not prompt"
    );
    wait_until_gone(pid).await;
}

#[cfg(unix)]
#[tokio::test]
async fn the_repository_scan_honours_the_shared_token() {
    let fixture = Fixture::new();
    let root = fixture.serve_root();
    fixture.mkdir("fixture-root/demo/.git");
    let pids = fixture.mkdir("pids");
    let shared = Cancellation::new();
    let core = Core::with_git_and_cancellation(
        &root,
        Arc::new(fake_git(&fixture, &pids, "rev-parse")) as Arc<dyn GitCli>,
        shared.clone(),
    )
    .await
    .expect("core");

    let scanner = tokio::spawn(async move { core.list_repos().await });
    let pid = wait_for_pid(&pids).await;

    shared.cancel();
    let error = tokio::time::timeout(Duration::from_secs(5), scanner)
        .await
        .expect("the scan must not wait for the metadata timeout")
        .expect("task")
        .expect_err("a cancelled scan is not an empty listing");
    assert!(error.is_cancelled());
    wait_until_gone(pid).await;
}
