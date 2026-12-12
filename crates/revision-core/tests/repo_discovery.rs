//! Repository discovery: root handling, metadata, duplicate ids, the 100 cap and
//! the worktree/submodule `.git`-file variants.

mod support;

use std::sync::Arc;

use revision_core::{Core, GitCli, RepoInfo};
use support::{system_git, Fixture};

async fn open(fixture: &Fixture) -> Core {
    let git: Arc<dyn GitCli> = Arc::new(system_git());
    Core::with_git(fixture.serve_root(), git)
        .await
        .expect("core")
}

fn ids(repos: &[RepoInfo]) -> Vec<String> {
    repos.iter().map(|repo| repo.id.clone()).collect()
}

#[tokio::test]
async fn lists_the_root_repository_and_its_children_in_name_order() {
    let fixture = Fixture::new();
    let root = fixture.init_repo("fixture-root");
    fixture.write("fixture-root/root.txt", "root\n");
    fixture.commit(&root, "Root repo initial");

    let alpha = fixture.init_repo("fixture-root/alpha");
    fixture.write("fixture-root/alpha/a.txt", "alpha\n");
    fixture.commit(&alpha, "Alpha initial");

    let beta = fixture.init_repo("fixture-root/beta");
    fixture.write("fixture-root/beta/b.txt", "beta\n");
    fixture.commit(&beta, "Beta initial");

    // Plain directories are not repositories.
    fixture.mkdir("fixture-root/notes");

    let core = open(&fixture).await;
    let repos = core.list_repos().await.expect("list");
    assert_eq!(ids(&repos), vec!["fixture-root", "alpha", "beta"]);
    assert_eq!(repos[0].name, "fixture-root");
    assert_eq!(repos[0].branch.as_deref(), Some("main"));
    let last = repos[0].last_commit.as_ref().expect("last commit");
    assert_eq!(last.subject, "Root repo initial");
    assert_eq!(last.author, "Golden Author");
    assert!(last.sha.len() == 40);
    assert_eq!(
        repos[2].last_commit.as_ref().expect("beta").subject,
        "Beta initial"
    );
    assert!(repos.iter().all(|repo| repo
        .path
        .starts_with(core.root().to_string_lossy().as_ref())));
}

#[tokio::test]
async fn unborn_and_detached_repositories_keep_useful_metadata() {
    let fixture = Fixture::new();
    fixture.init_repo("fixture-root/unborn");
    fixture.write("fixture-root/unborn/staged.txt", "staged\n");

    let detached = fixture.init_repo("fixture-root/detached");
    fixture.write("fixture-root/detached/one.txt", "one\n");
    fixture.commit(&detached, "First");
    fixture.write("fixture-root/detached/two.txt", "two\n");
    fixture.commit(&detached, "Second");
    let first = fixture.git(&detached, &["rev-list", "--max-parents=0", "HEAD"]);
    fixture.git(
        &detached,
        &["checkout", "--quiet", "--detach", first.trim()],
    );

    let core = open(&fixture).await;
    let repos = core.list_repos().await.expect("list");

    let unborn_info = repos
        .iter()
        .find(|repo| repo.id == "unborn")
        .expect("unborn");
    // Before the first commit git refuses `rev-parse --abbrev-ref HEAD`, so the
    // reference reports no branch either (metadata failures degrade to nulls).
    assert_eq!(unborn_info.branch, None);
    assert!(unborn_info.last_commit.is_none());

    let detached_info = repos
        .iter()
        .find(|repo| repo.id == "detached")
        .expect("detached");
    assert_eq!(
        detached_info.branch, None,
        "detached HEAD must not report a branch"
    );
    assert!(detached_info.last_commit.is_some());
}

#[tokio::test]
async fn worktrees_with_a_git_file_are_discovered() {
    let fixture = Fixture::new();
    let alpha = fixture.init_repo("fixture-root/alpha");
    fixture.write("fixture-root/alpha/a.txt", "alpha\n");
    fixture.commit(&alpha, "Alpha initial");

    let linked = fixture.path("fixture-root/linked");
    fixture.git(
        &alpha,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "side",
            linked.to_str().expect("utf8"),
        ],
    );
    assert!(
        linked.join(".git").is_file(),
        "worktree .git must be a file"
    );

    let core = open(&fixture).await;
    let repos = core.list_repos().await.expect("list");
    assert_eq!(ids(&repos), vec!["alpha", "linked"]);
    assert_eq!(repos[1].branch.as_deref(), Some("side"));
}

#[tokio::test]
async fn duplicate_basenames_get_a_numeric_suffix() {
    let fixture = Fixture::new();
    let root = fixture.init_repo("fixture-root");
    fixture.write("fixture-root/root.txt", "root\n");
    fixture.commit(&root, "Root");

    let nested = fixture.init_repo("fixture-root/fixture-root");
    fixture.write("fixture-root/fixture-root/dup.txt", "dup\n");
    fixture.commit(&nested, "Duplicate");

    let core = open(&fixture).await;
    let repos = core.list_repos().await.expect("list");
    assert_eq!(ids(&repos), vec!["fixture-root", "fixture-root-2"]);
    assert_eq!(repos[0].name, "fixture-root");
    assert_eq!(repos[1].name, "fixture-root");
    assert_ne!(repos[0].path, repos[1].path);
}

#[tokio::test]
async fn a_scan_never_returns_more_than_one_hundred_repositories() {
    let fixture = Fixture::new();
    fixture.mkdir("fixture-root");
    for index in 0..105 {
        fixture.mkdir(&format!("fixture-root/repo-{index:03}/.git"));
    }
    fixture.mkdir("fixture-root/zzz-not-a-repo");

    let core = open(&fixture).await;
    let repos = core.list_repos().await.expect("list");
    assert_eq!(repos.len(), 100);
    assert_eq!(repos[0].id, "repo-000");
    assert_eq!(repos[99].id, "repo-099");
    assert!(!repos.iter().any(|repo| repo.id == "repo-100"));
    assert!(!repos.iter().any(|repo| repo.id == "zzz-not-a-repo"));
    // Metadata failures degrade to nulls instead of dropping the entry.
    assert!(repos[0].branch.is_none());
    assert!(repos[0].last_commit.is_none());
}

#[tokio::test]
async fn missing_and_non_directory_roots_are_rejected() {
    let fixture = Fixture::new();
    let git: Arc<dyn GitCli> = Arc::new(system_git());

    let missing = fixture.path("fixture-root/absent");
    let error = Core::with_git(missing, git.clone())
        .await
        .expect_err("missing root");
    assert_eq!(error.status(), 500);

    let file = fixture.write("fixture-root/not-a-dir", "file\n");
    let error = Core::with_git(file, git).await.expect_err("file root");
    assert!(
        error.api_message().starts_with("not a directory: "),
        "{}",
        error.api_message()
    );
}

#[tokio::test]
async fn resolve_returns_a_handle_only_for_a_discovered_id() {
    let fixture = Fixture::new();
    let demo = fixture.init_repo("fixture-root/demo");
    fixture.write("fixture-root/demo/a.txt", "a\n");
    fixture.commit(&demo, "Demo");

    let core = open(&fixture).await;
    let handle = core.repo("demo").await.expect("handle");
    assert_eq!(handle.id(), "demo");
    assert_eq!(handle.path(), demo.as_path());

    let error = core.repo("does-not-exist").await.expect_err("unknown");
    assert_eq!(error.status(), 404);
    assert_eq!(error.api_message(), "unknown repo: does-not-exist");
}

#[tokio::test]
async fn remote_url_prefers_origin() {
    let fixture = Fixture::new();
    let bare = fixture.init_bare("origin.git");
    let demo = fixture.init_repo("fixture-root/demo");
    fixture.write("fixture-root/demo/a.txt", "a\n");
    fixture.commit(&demo, "Demo");
    fixture.git(
        &demo,
        &["remote", "add", "upstream", bare.to_str().expect("utf8")],
    );
    fixture.git(
        &demo,
        &["remote", "add", "origin", bare.to_str().expect("utf8")],
    );

    // A repository without remotes, created before the first scan so the
    // registry cache already knows it.
    let plain = fixture.init_repo("fixture-root/plain");
    fixture.write_in(&plain, "p.txt", "p\n");
    fixture.commit(&plain, "Plain");

    let core = open(&fixture).await;
    let handle = core.repo("demo").await.expect("handle");
    let url = core.remote_url(&handle).await.expect("url");
    assert!(url.ends_with("origin.git"), "unexpected url: {url}");

    let handle = core.repo("plain").await.expect("plain handle");
    assert!(core.remote_url(&handle).await.is_none());
}
