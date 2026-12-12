//! Shared helpers for the integration tests: a deterministic git fixture.
//!
//! Identity, dates and configuration are pinned per invocation instead of
//! mutating `process.env`, so tests stay isolated from the developer's git setup
//! and from each other.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use revision_core::SystemGit;

static TICK: AtomicU64 = AtomicU64::new(0);

const AUTHOR_NAME: &str = "Golden Author";
const AUTHOR_EMAIL: &str = "author@example.com";
const COMMITTER_NAME: &str = "Golden Committer";
const COMMITTER_EMAIL: &str = "committer@example.com";
/// Fixed epoch; every commit is one minute later than the previous one.
const EPOCH: u64 = 1_700_000_000;

fn next_date() -> String {
    let tick = TICK.fetch_add(1, Ordering::SeqCst) + 1;
    format!("@{} +0000", EPOCH + tick * 60)
}

/// The git backend used by the code under test, pinned to the fixture identity.
pub fn system_git() -> SystemGit {
    SystemGit::new()
        .with_env("GIT_CONFIG_GLOBAL", "/dev/null")
        .with_env("GIT_CONFIG_SYSTEM", "/dev/null")
        .with_env("GIT_CONFIG_NOSYSTEM", "1")
        .with_env("GIT_TERMINAL_PROMPT", "0")
        .with_env("GIT_AUTHOR_NAME", AUTHOR_NAME)
        .with_env("GIT_AUTHOR_EMAIL", AUTHOR_EMAIL)
        .with_env("GIT_COMMITTER_NAME", COMMITTER_NAME)
        .with_env("GIT_COMMITTER_EMAIL", COMMITTER_EMAIL)
        .with_env("TZ", "UTC")
        .with_env("LC_ALL", "C")
}

/// One temporary directory holding every repository of a test.
pub struct Fixture {
    temp: tempfile::TempDir,
}

impl Fixture {
    pub fn new() -> Self {
        Self {
            temp: tempfile::tempdir().expect("tempdir"),
        }
    }

    /// Path inside the fixture; refuses to escape it.
    pub fn path(&self, relative: &str) -> PathBuf {
        let full = self.temp.path().join(relative);
        assert!(
            full.starts_with(self.temp.path()),
            "fixture path escaped the sandbox: {}",
            full.display()
        );
        full
    }

    /// Absolute path as a string, for `Core::open`.
    pub fn serve_root(&self) -> String {
        self.path("fixture-root").to_string_lossy().into_owned()
    }

    pub fn mkdir(&self, relative: &str) -> PathBuf {
        let full = self.path(relative);
        std::fs::create_dir_all(&full).expect("mkdir");
        full
    }

    pub fn write(&self, relative: &str, content: &str) -> PathBuf {
        self.write_bytes(relative, content.as_bytes())
    }

    pub fn write_bytes(&self, relative: &str, content: &[u8]) -> PathBuf {
        let full = self.path(relative);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir parent");
        }
        std::fs::write(&full, content).expect("write file");
        full
    }

    /// Run git with the fixture identity and a fixed date.
    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        let date = next_date();
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_NAME", AUTHOR_NAME)
            .env("GIT_AUTHOR_EMAIL", AUTHOR_EMAIL)
            .env("GIT_COMMITTER_NAME", COMMITTER_NAME)
            .env("GIT_COMMITTER_EMAIL", COMMITTER_EMAIL)
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .env("TZ", "UTC")
            .env("LC_ALL", "C")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// Run git, allowing a non-zero exit (returns stdout and stderr).
    pub fn git_allow_failure(&self, dir: &Path, args: &[&str]) -> (i32, String, String) {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .expect("run git");
        (
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }

    pub fn init_repo(&self, relative: &str) -> PathBuf {
        let dir = self.mkdir(relative);
        self.git(&dir, &["init", "--quiet", "--initial-branch=main"]);
        dir
    }

    pub fn init_bare(&self, relative: &str) -> PathBuf {
        let dir = self.mkdir(relative);
        self.git(
            &dir,
            &["init", "--quiet", "--bare", "--initial-branch=main"],
        );
        dir
    }

    /// Stage everything and commit; returns the new HEAD sha.
    pub fn commit(&self, dir: &Path, message: &str) -> String {
        self.git(dir, &["add", "-A"]);
        self.git(dir, &["commit", "--quiet", "-m", message]);
        self.head(dir)
    }

    /// Write a file relative to an arbitrary repository directory.
    pub fn write_in(&self, dir: &Path, relative: &str, content: &str) -> PathBuf {
        let full = dir.join(relative);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir parent");
        }
        std::fs::write(&full, content).expect("write");
        full
    }

    pub fn commit_file(&self, dir: &Path, relative: &str, content: &str, message: &str) -> String {
        self.write_in(dir, relative, content);
        self.git(dir, &["add", "--", relative]);
        self.git(dir, &["commit", "--quiet", "-m", message]);
        self.head(dir)
    }

    /// Feed `stdin` to a git command (used for `fast-import`).
    pub fn git_stdin(&self, dir: &Path, args: &[&str], stdin: &[u8]) -> String {
        use std::io::Write;
        use std::process::Stdio;

        let mut child = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", AUTHOR_NAME)
            .env("GIT_AUTHOR_EMAIL", AUTHOR_EMAIL)
            .env("GIT_COMMITTER_NAME", COMMITTER_NAME)
            .env("GIT_COMMITTER_EMAIL", COMMITTER_EMAIL)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn git");
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(stdin)
            .expect("write stdin");
        let output = child.wait_with_output().expect("wait");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// Set the executable bit (or clear it) on a path.
    pub fn chmod(&self, path: &Path, executable: bool) {
        use std::os::unix::fs::PermissionsExt;
        let mode = if executable { 0o755 } else { 0o644 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    }

    pub fn head(&self, dir: &Path) -> String {
        self.git(dir, &["rev-parse", "HEAD"]).trim().to_string()
    }

    pub fn branch(&self, dir: &Path, name: &str) {
        self.git(dir, &["checkout", "--quiet", "-b", name]);
    }

    pub fn checkout(&self, dir: &Path, name: &str) {
        self.git(dir, &["checkout", "--quiet", name]);
    }
}

impl Default for Fixture {
    fn default() -> Self {
        Self::new()
    }
}

/// Convenience: a repository at `<root>/demo`.
pub fn demo_repo(fixture: &Fixture) -> PathBuf {
    fixture.init_repo("fixture-root/demo")
}
