//! Process-level behaviour of [`SystemGit`]: timeouts, output caps, accepted
//! exit codes, cancellation and streaming against a real git binary.

mod support;

use std::time::{Duration, Instant};

use revision_core::{Cancellation, GitCli, GitSpec, StreamControl};
use support::{system_git, Fixture};

fn repo_with_commits(fixture: &Fixture) -> std::path::PathBuf {
    let repo = fixture.init_repo("fixture-root/demo");
    fixture.write("fixture-root/demo/a.txt", "one\n");
    fixture.commit(&repo, "First commit");
    fixture.write("fixture-root/demo/b.txt", "two\n");
    fixture.commit(&repo, "Second commit");
    repo
}

#[tokio::test]
async fn run_returns_stdout_of_a_successful_command() {
    let fixture = Fixture::new();
    let repo = repo_with_commits(&fixture);
    let git = system_git();

    let output = git
        .run(&repo, &GitSpec::new(["rev-parse", "--is-inside-work-tree"]))
        .await
        .expect("rev-parse");
    assert_eq!(output.trim(), "true");

    let subject = git
        .run(&repo, &GitSpec::new(["log", "-1", "--format=%s"]))
        .await
        .expect("log");
    assert_eq!(subject.trim(), "Second commit");
}

#[tokio::test]
async fn timeout_kills_the_child_and_reports_a_git_error() {
    let fixture = Fixture::new();
    let repo = repo_with_commits(&fixture);
    let git = system_git();

    let started = Instant::now();
    let error = git
        .run(
            &repo,
            &GitSpec::new(["-c", "alias.slow=!sleep 2", "slow"])
                .timeout(Duration::from_millis(120)),
        )
        .await
        .expect_err("must time out");

    assert!(
        started.elapsed() < Duration::from_secs(2),
        "kill was not prompt"
    );
    assert!(error.is_git());
    assert_eq!(error.api_message(), "git: git command timed out");
    assert_eq!(error.status(), 502);
}

#[tokio::test]
async fn output_cap_kills_the_child() {
    let fixture = Fixture::new();
    let repo = repo_with_commits(&fixture);
    let git = system_git();

    let error = git
        .run(&repo, &GitSpec::new(["log", "--format=%H"]).max_buffer(16))
        .await
        .expect_err("must exceed the cap");
    assert!(error.is_git());
    assert_eq!(error.api_message(), "git: stdout maxBuffer length exceeded");
}

#[tokio::test]
async fn ok_codes_turn_a_diff_exit_status_into_success() {
    let fixture = Fixture::new();
    let repo = repo_with_commits(&fixture);
    let outside = fixture.write("outside.txt", "hello\n");
    let outside = outside.to_string_lossy().into_owned();
    let git = system_git();
    let args = ["diff", "--no-index", "--", "/dev/null", outside.as_str()];

    let strict = git
        .run(&repo, &GitSpec::new(args))
        .await
        .expect_err("exit 1 must be an error by default");
    assert!(strict.is_git());

    let lenient = git
        .run(&repo, &GitSpec::new(args).ok_codes([0, 1]))
        .await
        .expect("exit 1 is accepted");
    assert!(lenient.contains("+hello"), "unexpected patch: {lenient}");
}

#[tokio::test]
async fn cancellation_stops_a_running_command() {
    let fixture = Fixture::new();
    let repo = repo_with_commits(&fixture);
    let git = system_git();

    let token = Cancellation::new();
    let trigger = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        trigger.cancel();
    });

    let started = Instant::now();
    let error = git
        .run(
            &repo,
            &GitSpec::new(["-c", "alias.slow=!sleep 2", "slow"]).cancellation(token),
        )
        .await
        .expect_err("must be cancelled");
    assert!(started.elapsed() < Duration::from_secs(2));
    // Cancellation is its own failure class: 503 and never a git diagnosis,
    // so best-effort call sites cannot mistake it for an empty result.
    assert!(error.is_cancelled());
    assert!(!error.is_git());
    assert_eq!(error.status(), 503);
    assert_eq!(
        error.api_message(),
        "request cancelled: the server is shutting down"
    );
}

#[tokio::test]
async fn cancellation_stops_a_running_stream() {
    let fixture = Fixture::new();
    let repo = repo_with_commits(&fixture);
    let git = system_git();

    let token = Cancellation::new();
    let trigger = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        trigger.cancel();
    });

    let mut seen = 0usize;
    let mut on_line = |_line: &str| {
        seen += 1;
        StreamControl::Continue
    };
    let started = Instant::now();
    let error = git
        .stream(
            &repo,
            &GitSpec::new(["-c", "alias.slow=!sleep 2", "slow"]).cancellation(token),
            &mut on_line,
        )
        .await
        .expect_err("must be cancelled");
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(seen, 0);
    assert!(error.is_cancelled());
}

#[tokio::test]
async fn streaming_stops_early_when_the_consumer_is_satisfied() {
    let fixture = Fixture::new();
    let repo = repo_with_commits(&fixture);
    let git = system_git();

    let mut seen: Vec<String> = Vec::new();
    let mut on_line = |line: &str| {
        seen.push(line.to_string());
        StreamControl::Stop
    };
    let outcome = git
        .stream(&repo, &GitSpec::new(["log", "--format=%s"]), &mut on_line)
        .await
        .expect("stream");
    assert!(outcome.stopped);
    assert_eq!(seen, vec!["Second commit".to_string()]);
}

#[tokio::test]
async fn streaming_consumes_every_line_without_stopping() {
    let fixture = Fixture::new();
    let repo = repo_with_commits(&fixture);
    let git = system_git();

    let mut seen = 0usize;
    let mut on_line = |_line: &str| {
        seen += 1;
        StreamControl::Continue
    };
    let outcome = git
        .stream(&repo, &GitSpec::new(["log", "--format=%s"]), &mut on_line)
        .await
        .expect("stream");
    assert!(!outcome.stopped);
    assert_eq!(seen, 2);
}

#[tokio::test]
async fn streaming_propagates_a_git_failure_with_its_diagnosis() {
    let fixture = Fixture::new();
    let repo = repo_with_commits(&fixture);
    let git = system_git();

    let mut on_line = |_line: &str| StreamControl::Continue;
    let error = git
        .stream(
            &repo,
            &GitSpec::new(["log", "--definitely-not-a-flag"]),
            &mut on_line,
        )
        .await
        .expect_err("must fail");
    assert!(error.is_git());
    let message = error.api_message();
    assert!(
        message.starts_with("git: "),
        "unexpected message: {message}"
    );
    assert!(
        message.contains("error:")
            || message.contains("unknown option")
            || message.contains("fatal:"),
        "unexpected message: {message}"
    );
}

#[tokio::test]
async fn failure_outside_a_repository_keeps_the_fatal_line() {
    let fixture = Fixture::new();
    let plain = fixture.mkdir("not-a-repo");
    let git = system_git();

    let error = git
        .run(&plain, &GitSpec::new(["rev-parse", "--show-toplevel"]))
        .await
        .expect_err("must fail");
    let message = error.api_message();
    assert!(
        message.starts_with("git: fatal:"),
        "unexpected message: {message}"
    );
}
