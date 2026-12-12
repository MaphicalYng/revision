//! End-to-end cancellation: a request blocked in `git` must stop when the
//! server shuts down, and the OS process behind it must die.
//!
//! The HTTP side is exercised over a real socket (raw HTTP/1.1, no client
//! dependency) because the point is the *server* path: handler → dispatch →
//! `Core` → `git` child. A mock that merely records "I saw a token" would not
//! prove any of that, so the primary tests spawn a fake `git` that sleeps, and
//! assert both the prompt response and the death of the recorded child pid.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use revision_api::{serve, ServeOptions};
use revision_core::{Core, CoreError, GitCli, GitSpec, StreamControl, StreamOutcome, SystemGit};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// How long a cancelled call may take before the test calls it a failure.
const PROMPT: Duration = Duration::from_secs(5);

/// A served root containing one repository, plus a directory for fake-git pids.
fn fixture() -> (tempfile::TempDir, String, PathBuf) {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("root");
    std::fs::create_dir_all(root.join("demo/.git")).expect("mkdir repo");
    let pids = temp.path().join("pids");
    std::fs::create_dir_all(&pids).expect("mkdir pids");
    (temp, root.to_string_lossy().into_owned(), pids)
}

async fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    listener.local_addr().expect("addr").port()
}

/// One raw HTTP/1.1 request, returning the status code and the whole reply.
async fn request(addr: std::net::SocketAddr, method: &str, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let head = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).await.expect("write");
    let mut buffer = Vec::new();
    stream.read_to_end(&mut buffer).await.expect("read");
    let text = String::from_utf8_lossy(&buffer).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    (status, text)
}

/// A fake `git` that blocks (recording its pid) on any invocation matching one
/// of the whitespace-separated patterns in `FAKE_GIT_MATCH`.
#[cfg(unix)]
const FAKE_GIT: &str = r#"#!/bin/sh
shift 2
joined="$*"
for pattern in $FAKE_GIT_MATCH; do
  case "$joined" in
    *"$pattern"*)
      echo "$$" > "$FAKE_GIT_PIDS/$$.pid"
      exec sleep 60
      ;;
  esac
done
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
fn fake_git(root: &Path, pids: &Path, blocked: &str) -> SystemGit {
    use std::os::unix::fs::PermissionsExt;

    let script = root.join("fake-git");
    std::fs::write(&script, FAKE_GIT).expect("write fake git");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    SystemGit::with_program(script.to_string_lossy().into_owned())
        .with_env("FAKE_GIT_PIDS", pids.to_string_lossy().into_owned())
        .with_env("FAKE_GIT_MATCH", blocked)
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

#[cfg(unix)]
async fn wait_for_pids(pids: &Path, wanted: usize) -> Vec<u32> {
    for _ in 0..1000 {
        let found = recorded_pids(pids);
        if found.len() >= wanted {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("expected {wanted} blocking git child(ren), fake git never started");
}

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
async fn wait_until_gone(pids: &[u32]) {
    for _ in 0..1000 {
        if pids.iter().all(|pid| !process_exists(*pid)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("cancelled git children {pids:?} are still running");
}

fn options(core: Core, port: u16) -> ServeOptions {
    ServeOptions {
        core,
        host: "127.0.0.1".to_string(),
        port,
        token: None,
        desktop_actions: false,
        access_log: false,
    }
}

/// A backend that blocks in `run`/`stream` until the spec's token fires.
///
/// Portable counterpart of the fake script: it proves the token reached the
/// [`GitSpec`] the handler produced (otherwise it can only return after the
/// 10 s guard) without depending on Unix process semantics.
#[derive(Clone)]
struct BlockingGit;

impl BlockingGit {
    fn metadata(&self, spec: &GitSpec) -> Option<String> {
        match spec.args.first().map(String::as_str) {
            Some("branch") => Some("main *\n".to_string()),
            Some("rev-parse") if spec.args.iter().any(|arg| arg == "main") => {
                Some("main\n".to_string())
            }
            Some("rev-parse") => Some("0123456789abcdef0123456789abcdef01234567\n".to_string()),
            Some("log") if !spec.args.iter().any(|arg| arg == "--branches") => Some(
                "0123456789abcdef0123456789abcdef01234567\u{1f}Author\u{1f}2024-01-01T00:00:00+00:00\u{1f}Subject\n"
                    .to_string(),
            ),
            Some("remote") => Some("origin\n".to_string()),
            _ => None,
        }
    }

    fn blocks(spec: &GitSpec) -> bool {
        spec.args.first().map(String::as_str) == Some("pull")
            || spec.args.iter().any(|arg| arg == "--branches")
    }

    async fn wait_for_cancellation(spec: &GitSpec) -> Result<(), CoreError> {
        match &spec.cancellation {
            Some(token) => {
                token.cancelled().await;
                Err(CoreError::cancelled())
            }
            // No token installed means the decorator is missing: fail loudly
            // (and late) instead of hanging the test forever.
            None => {
                tokio::time::sleep(Duration::from_secs(10)).await;
                Err(CoreError::git(
                    "blocking fake git got no cancellation token",
                    -1,
                ))
            }
        }
    }
}

#[async_trait::async_trait]
impl GitCli for BlockingGit {
    async fn run(&self, _repo: &Path, spec: &GitSpec) -> Result<String, CoreError> {
        if Self::blocks(spec) {
            return Self::wait_for_cancellation(spec)
                .await
                .map(|()| String::new());
        }
        Ok(self.metadata(spec).unwrap_or_default())
    }

    async fn stream(
        &self,
        _repo: &Path,
        spec: &GitSpec,
        _on_line: &mut (dyn for<'a> FnMut(&'a str) -> StreamControl + Send),
    ) -> Result<StreamOutcome, CoreError> {
        if Self::blocks(spec) {
            Self::wait_for_cancellation(spec).await?;
        }
        Ok(StreamOutcome {
            code: 0,
            stopped: false,
        })
    }
}

/// Both a `run` and a `stream` handler block; one shutdown must end both with a
/// cancelled error, not a 200 and not their own timeouts.
#[tokio::test]
async fn shutdown_cancels_every_in_flight_call() {
    let (temp, root, _pids) = fixture();
    let port = free_port().await;
    let core = Core::with_git(&root, Arc::new(BlockingGit))
        .await
        .expect("core");
    let server = serve(options(core, port)).await.expect("serve");
    let addr = server.local_addr;
    let token = server.cancellation();

    let pulling =
        tokio::spawn(async move { request(addr, "POST", "/api/repo/demo/pull?branch=main").await });
    let searching =
        tokio::spawn(async move { request(addr, "GET", "/api/repo/demo/log?q=fix").await });
    // Give both handlers time to reach the blocking git call; the fake has no
    // side channel, so this is a bounded sleep rather than a pidfile watch.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !token.is_cancelled(),
        "a running request must not cancel itself"
    );

    let started = Instant::now();
    tokio::time::timeout(PROMPT, server.shutdown())
        .await
        .expect("shutdown must not wait for the git timeout");
    assert!(started.elapsed() < PROMPT, "shutdown was not prompt");
    assert!(token.is_cancelled());

    let (pull_status, pull_body) = pulling.await.expect("pull task");
    let (log_status, log_body) = searching.await.expect("log task");
    assert_eq!(pull_status, 503, "body: {pull_body}");
    assert_eq!(log_status, 503, "body: {log_body}");
    assert!(pull_body.contains("cancelled"), "body: {pull_body}");
    assert!(log_body.contains("cancelled"), "body: {log_body}");
    drop(temp);
}

/// A request that finishes normally must not cancel the token the next request
/// shares — the token belongs to the server, not to one request.
#[tokio::test]
async fn a_finished_request_does_not_cancel_later_requests() {
    let (_temp, root, _pids) = fixture();
    let port = free_port().await;
    let core = Core::with_git(&root, Arc::new(BlockingGit))
        .await
        .expect("core");
    let server = serve(options(core, port)).await.expect("serve");
    let addr = server.local_addr;
    let token = server.cancellation();

    for _ in 0..3 {
        let (status, body) = request(addr, "GET", "/api/health").await;
        assert_eq!(status, 200, "body: {body}");
        assert!(body.contains("\"ok\":true"), "body: {body}");
        assert!(!token.is_cancelled());
    }

    // Metadata reads are not cancelled either, so a real API route still works
    // after the earlier requests completed.
    let (status, body) = request(addr, "GET", "/api/repos").await;
    assert_eq!(status, 200, "body: {body}");
    assert!(body.contains("\"demo\""), "body: {body}");
    assert!(!token.is_cancelled());

    server.shutdown().await;
    assert!(token.is_cancelled());
}

#[cfg(unix)]
#[tokio::test]
async fn shutdown_kills_the_child_of_an_in_flight_pull() {
    let (_temp, root, pids) = fixture();
    let port = free_port().await;
    let core = Core::with_git(&root, Arc::new(fake_git(Path::new(&root), &pids, "pull")))
        .await
        .expect("core");
    let server = serve(options(core, port)).await.expect("serve");
    let addr = server.local_addr;

    let client =
        tokio::spawn(async move { request(addr, "POST", "/api/repo/demo/pull?branch=main").await });
    let children = wait_for_pids(&pids, 1).await;
    assert!(process_exists(children[0]));

    let started = Instant::now();
    tokio::time::timeout(PROMPT, server.shutdown())
        .await
        .expect("shutdown must not wait for the 20 s pull timeout");
    assert!(started.elapsed() < PROMPT);

    let (status, body) = client.await.expect("client");
    assert_eq!(status, 503, "body: {body}");
    assert!(body.contains("cancelled"), "body: {body}");
    wait_until_gone(&children).await;
}

#[cfg(unix)]
#[tokio::test]
async fn shutdown_kills_the_child_of_an_in_flight_log_search() {
    let (_temp, root, pids) = fixture();
    let port = free_port().await;
    let core = Core::with_git(
        &root,
        Arc::new(fake_git(Path::new(&root), &pids, "--branches")),
    )
    .await
    .expect("core");
    let server = serve(options(core, port)).await.expect("serve");
    let addr = server.local_addr;

    let client =
        tokio::spawn(async move { request(addr, "GET", "/api/repo/demo/log?q=fix").await });
    let children = wait_for_pids(&pids, 1).await;

    tokio::time::timeout(PROMPT, server.shutdown())
        .await
        .expect("shutdown must not wait for the stream timeout");

    let (status, body) = client.await.expect("client");
    assert_eq!(status, 503, "body: {body}");
    assert!(body.contains("cancelled"), "body: {body}");
    wait_until_gone(&children).await;
}

#[cfg(unix)]
#[tokio::test]
async fn shutdown_cancels_the_repository_scan_and_kills_its_child() {
    let (_temp, root, pids) = fixture();
    let port = free_port().await;
    let core = Core::with_git(
        &root,
        Arc::new(fake_git(Path::new(&root), &pids, "rev-parse")),
    )
    .await
    .expect("core");
    let server = serve(options(core, port)).await.expect("serve");
    let addr = server.local_addr;

    let client = tokio::spawn(async move { request(addr, "GET", "/api/repos").await });
    let children = wait_for_pids(&pids, 1).await;

    tokio::time::timeout(PROMPT, server.shutdown())
        .await
        .expect("shutdown must not wait for the metadata timeout");

    let (status, body) = client.await.expect("client");
    // The scan never completes: cancellation is not an empty listing.
    assert_eq!(status, 503, "body: {body}");
    assert!(body.contains("cancelled"), "body: {body}");
    wait_until_gone(&children).await;
}

#[cfg(unix)]
#[tokio::test]
async fn one_shutdown_cancels_two_requests_at_once() {
    let (_temp, root, pids) = fixture();
    let port = free_port().await;
    let core = Core::with_git(
        &root,
        Arc::new(fake_git(Path::new(&root), &pids, "pull --branches")),
    )
    .await
    .expect("core");
    let server = serve(options(core, port)).await.expect("serve");
    let addr = server.local_addr;

    let pulling =
        tokio::spawn(async move { request(addr, "POST", "/api/repo/demo/pull?branch=main").await });
    let searching =
        tokio::spawn(async move { request(addr, "GET", "/api/repo/demo/log?q=fix").await });
    let children = wait_for_pids(&pids, 2).await;

    tokio::time::timeout(PROMPT, server.shutdown())
        .await
        .expect("one token must cancel every in-flight git child");

    let (pull_status, pull_body) = pulling.await.expect("pull task");
    let (log_status, log_body) = searching.await.expect("log task");
    assert_eq!(pull_status, 503, "body: {pull_body}");
    assert_eq!(log_status, 503, "body: {log_body}");
    wait_until_gone(&children).await;
}

/// Guards the portability of the token plumbing on platforms where the script
/// based fake git above is unavailable: the handler still sees a cancelled
/// [`Cancellation`] rather than waiting for its own timeout.
#[tokio::test]
async fn a_cancellation_token_reaches_the_spec_of_a_stream_handler() {
    let (_temp, root, _pids) = fixture();
    let port = free_port().await;
    let core = Core::with_git(&root, Arc::new(BlockingGit))
        .await
        .expect("core");
    let server = serve(options(core, port)).await.expect("serve");
    let addr = server.local_addr;

    let client =
        tokio::spawn(async move { request(addr, "GET", "/api/repo/demo/log?q=fix").await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    server.shutdown().await;

    let (status, body) = client.await.expect("client");
    assert_eq!(status, 503, "body: {body}");
}
