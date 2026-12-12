//! Write-side behaviour: checkout refusals, branch creation, pull paths and the
//! index/working-tree side effects of every mutating operation.

mod support;

use std::sync::Arc;

use revision_core::{Core, GitCli, RepoHandle};
use support::{system_git, Fixture};

async fn demo(fixture: &Fixture) -> (Core, RepoHandle) {
    let git: Arc<dyn GitCli> = Arc::new(system_git());
    let core = Core::with_git(fixture.serve_root(), git)
        .await
        .expect("core");
    let handle = core.repo("demo").await.expect("demo handle");
    (core, handle)
}

/// `demo` with a base commit plus a divergent `other` branch.
fn seed_branch_pair(fixture: &Fixture) -> std::path::PathBuf {
    let repo = fixture.init_repo("fixture-root/demo");
    fixture.write_in(&repo, "tracked.txt", "tracked\n");
    fixture.write_in(&repo, "rename-me.txt", "rename me\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Base"]);
    fixture.git(&repo, &["checkout", "--quiet", "-b", "other"]);
    fixture.write_in(&repo, "other.txt", "other branch\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Other branch"]);
    fixture.git(&repo, &["checkout", "--quiet", "main"]);
    repo
}

#[tokio::test]
async fn checkout_refuses_a_dirty_working_tree_and_leaves_head_alone() {
    let fixture = Fixture::new();
    let repo = seed_branch_pair(&fixture);
    let before = fixture.head(&repo);
    fixture.write_in(&repo, "tracked.txt", "tracked\ndirty\n");

    let (core, handle) = demo(&fixture).await;
    let error = core
        .checkout(&handle, "other")
        .await
        .expect_err("must refuse");
    assert_eq!(error.status(), 409);
    assert_eq!(
        error.api_message(),
        "Checkout blocked: commit, stash, or remove all tracked and untracked changes first"
    );
    assert_eq!(
        fixture.head(&repo),
        before,
        "a blocked checkout must not move HEAD"
    );
    assert_eq!(
        fixture
            .git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"])
            .trim(),
        "main"
    );
}

#[tokio::test]
async fn checkout_switches_a_clean_tree() {
    let fixture = Fixture::new();
    let repo = seed_branch_pair(&fixture);
    let other = fixture
        .git(&repo, &["rev-parse", "other"])
        .trim()
        .to_string();

    let (core, handle) = demo(&fixture).await;
    let result = core.checkout(&handle, "other").await.expect("checkout");
    assert_eq!(result.branch, "other");
    assert!(!result.created);
    assert_eq!(fixture.head(&repo), other);
    assert!(repo.join("other.txt").is_file());

    // Checking out the current branch is a no-op, not an error.
    let again = core.checkout(&handle, "other").await.expect("noop");
    assert_eq!(again.branch, "other");
    assert!(!again.created);

    let missing = core
        .checkout(&handle, "nope")
        .await
        .expect_err("unknown branch");
    assert_eq!(missing.status(), 502);
    assert_eq!(missing.api_message(), "git: not a branch: nope");
}

#[tokio::test]
async fn checkout_creates_a_local_branch_for_a_remote_tracking_ref() {
    let fixture = Fixture::new();
    let bare = fixture.init_bare("origin.git");
    let repo = fixture.init_repo("fixture-root/demo");
    fixture.write_in(&repo, "a.txt", "alpha\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "First"]);
    fixture.git(
        &repo,
        &["remote", "add", "origin", bare.to_str().expect("utf8")],
    );
    fixture.git(&repo, &["push", "--quiet", "-u", "origin", "main"]);
    fixture.git(
        &repo,
        &["push", "--quiet", "origin", "main:refs/heads/feature"],
    );
    fixture.git(&repo, &["fetch", "--quiet", "origin"]);

    let (core, handle) = demo(&fixture).await;
    let result = core
        .checkout(&handle, "origin/feature")
        .await
        .expect("checkout");
    assert_eq!(result.branch, "feature");
    assert!(result.created);
    assert_eq!(
        fixture
            .git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"])
            .trim(),
        "feature"
    );
    // A real remote config exists, so the new branch tracks it.
    assert_eq!(
        fixture
            .git(&repo, &["config", "--get", "branch.feature.merge"])
            .trim(),
        "refs/heads/feature"
    );
}

#[tokio::test]
async fn checkout_of_an_orphaned_remote_ref_creates_an_untracked_branch() {
    let fixture = Fixture::new();
    let repo = fixture.init_repo("fixture-root/demo");
    fixture.write_in(&repo, "a.txt", "alpha\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "First"]);
    let head = fixture.head(&repo);
    // A remote-tracking ref that outlives its remote configuration.
    fixture.git(&repo, &["update-ref", "refs/remotes/gone/stuck", &head]);

    let (core, handle) = demo(&fixture).await;
    let result = core
        .checkout(&handle, "gone/stuck")
        .await
        .expect("checkout");
    assert_eq!(result.branch, "stuck");
    assert!(result.created);

    let (code, _, _) =
        fixture.git_allow_failure(&repo, &["config", "--get", "branch.stuck.remote"]);
    assert_ne!(code, 0, "an orphaned ref must not configure tracking");
}

#[tokio::test]
async fn pull_fast_forwards_the_checked_out_branch() {
    let fixture = Fixture::new();
    let bare = fixture.init_bare("origin.git");
    let repo = fixture.init_repo("fixture-root/demo");
    fixture.write_in(&repo, "f.txt", "seed\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Seed"]);
    fixture.git(
        &repo,
        &["remote", "add", "origin", bare.to_str().expect("utf8")],
    );
    fixture.git(&repo, &["push", "--quiet", "-u", "origin", "main"]);

    let pusher = fixture.path("pusher");
    fixture.git(
        &fixture.path("fixture-root"),
        &[
            "clone",
            "--quiet",
            bare.to_str().expect("utf8"),
            pusher.to_str().expect("utf8"),
        ],
    );
    fixture.write_in(&pusher, "f.txt", "seed\nupstream\n");
    fixture.git(&pusher, &["add", "-A"]);
    fixture.git(&pusher, &["commit", "--quiet", "-m", "Upstream commit"]);
    fixture.git(&pusher, &["push", "--quiet", "origin", "main"]);
    let upstream = fixture.head(&pusher);

    let (core, handle) = demo(&fixture).await;
    core.pull(&handle, "main").await.expect("pull");
    assert_eq!(fixture.head(&repo), upstream);
    assert_eq!(
        std::fs::read_to_string(repo.join("f.txt")).expect("read"),
        "seed\nupstream\n"
    );
}

#[tokio::test]
async fn pull_updates_a_non_checked_out_branch_by_ref_only() {
    let fixture = Fixture::new();
    let bare = fixture.init_bare("origin.git");
    let repo = fixture.init_repo("fixture-root/demo");
    fixture.write_in(&repo, "f.txt", "seed\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Seed"]);
    fixture.git(
        &repo,
        &["remote", "add", "origin", bare.to_str().expect("utf8")],
    );
    fixture.git(&repo, &["push", "--quiet", "-u", "origin", "main"]);
    fixture.git(
        &repo,
        &["push", "--quiet", "origin", "main:refs/heads/feature"],
    );
    fixture.git(&repo, &["fetch", "--quiet", "origin"]);
    fixture.git(
        &repo,
        &["branch", "--quiet", "--track", "feature", "origin/feature"],
    );
    let main_before = fixture.head(&repo);

    let pusher = fixture.path("pusher");
    fixture.git(
        &fixture.path("fixture-root"),
        &[
            "clone",
            "--quiet",
            bare.to_str().expect("utf8"),
            pusher.to_str().expect("utf8"),
        ],
    );
    fixture.git(
        &pusher,
        &[
            "checkout",
            "--quiet",
            "-b",
            "feature",
            "--track",
            "origin/feature",
        ],
    );
    fixture.write_in(&pusher, "feature.txt", "feature upstream\n");
    fixture.git(&pusher, &["add", "-A"]);
    fixture.git(&pusher, &["commit", "--quiet", "-m", "Feature upstream"]);
    fixture.git(&pusher, &["push", "--quiet", "origin", "feature"]);
    let upstream = fixture.head(&pusher);

    let (core, handle) = demo(&fixture).await;
    core.pull(&handle, "feature").await.expect("pull");
    assert_eq!(
        fixture.git(&repo, &["rev-parse", "feature"]).trim(),
        upstream
    );
    assert_eq!(
        fixture.head(&repo),
        main_before,
        "the worktree must not move"
    );
    assert!(!repo.join("feature.txt").exists());
}

#[tokio::test]
async fn pull_without_an_upstream_is_rejected() {
    let fixture = Fixture::new();
    let repo = fixture.init_repo("fixture-root/demo");
    fixture.write_in(&repo, "a.txt", "alpha\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "First"]);
    fixture.git(&repo, &["branch", "--quiet", "solo"]);

    let (core, handle) = demo(&fixture).await;
    let error = core.pull(&handle, "solo").await.expect_err("no upstream");
    assert_eq!(
        error.api_message(),
        "git: no upstream configured for branch: solo"
    );

    let missing = core
        .pull(&handle, "nope")
        .await
        .expect_err("unknown branch");
    assert_eq!(missing.api_message(), "git: not a local branch: nope");
}

#[tokio::test]
async fn pull_rejects_a_non_fast_forward_update() {
    let fixture = Fixture::new();
    let bare = fixture.init_bare("origin.git");
    let repo = fixture.init_repo("fixture-root/demo");
    fixture.write_in(&repo, "f.txt", "seed\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Seed"]);
    fixture.git(
        &repo,
        &["remote", "add", "origin", bare.to_str().expect("utf8")],
    );
    fixture.git(&repo, &["push", "--quiet", "-u", "origin", "main"]);
    fixture.git(
        &repo,
        &["push", "--quiet", "origin", "main:refs/heads/feature"],
    );
    fixture.git(&repo, &["fetch", "--quiet", "origin"]);
    fixture.git(
        &repo,
        &["branch", "--quiet", "--track", "feature", "origin/feature"],
    );
    // Local divergence on the tracked branch.
    fixture.git(&repo, &["checkout", "--quiet", "feature"]);
    fixture.write_in(&repo, "local.txt", "local\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Local divergence"]);
    let local = fixture.head(&repo);
    fixture.git(&repo, &["checkout", "--quiet", "main"]);

    // Rewrite the upstream history.
    let pusher = fixture.path("pusher");
    fixture.git(
        &fixture.path("fixture-root"),
        &[
            "clone",
            "--quiet",
            bare.to_str().expect("utf8"),
            pusher.to_str().expect("utf8"),
        ],
    );
    fixture.git(
        &pusher,
        &[
            "checkout",
            "--quiet",
            "-b",
            "feature",
            "--track",
            "origin/feature",
        ],
    );
    fixture.write_in(&pusher, "rewritten.txt", "rewritten\n");
    fixture.git(&pusher, &["add", "-A"]);
    fixture.git(&pusher, &["commit", "--quiet", "-m", "Upstream rewrite"]);
    fixture.git(
        &pusher,
        &["push", "--quiet", "--force", "origin", "feature"],
    );

    let (core, handle) = demo(&fixture).await;
    let error = core.pull(&handle, "feature").await.expect_err("non-ff");
    assert!(error.is_git());
    assert_eq!(error.status(), 502);
    assert_eq!(
        fixture.git(&repo, &["rev-parse", "feature"]).trim(),
        local,
        "a rejected fetch must leave the branch untouched"
    );
}

#[tokio::test]
async fn add_untracked_stages_a_whole_directory() {
    let fixture = Fixture::new();
    let repo = fixture.init_repo("fixture-root/demo");
    fixture.write_in(&repo, "keep.txt", "keep\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Base"]);
    fixture.write_in(&repo, "notes/a.md", "a\n");
    fixture.write_in(&repo, "notes/nested/b.md", "b\n");

    let (core, handle) = demo(&fixture).await;
    core.add_untracked(&handle, "notes").await.expect("add");

    let staged = fixture.git(&repo, &["diff", "--cached", "--name-only"]);
    let mut staged: Vec<&str> = staged.split('\n').filter(|line| !line.is_empty()).collect();
    staged.sort_unstable();
    assert_eq!(staged, vec!["notes/a.md", "notes/nested/b.md"]);

    // Adding again now fails: the files are tracked rather than untracked.
    let again = core
        .add_untracked(&handle, "notes")
        .await
        .expect_err("already staged");
    assert_eq!(again.status(), 400);
}

#[tokio::test]
async fn unstage_added_keeps_the_working_tree_files() {
    let fixture = Fixture::new();
    let repo = fixture.init_repo("fixture-root/demo");
    fixture.write_in(&repo, "base.txt", "base\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Base"]);
    fixture.write_in(&repo, "newdir/x.txt", "x\n");
    fixture.write_in(&repo, "newdir/y.txt", "y\n");
    fixture.git(&repo, &["add", "--", "newdir"]);

    let (core, handle) = demo(&fixture).await;
    core.unstage_added(&handle, "newdir")
        .await
        .expect("unstage");

    assert!(
        repo.join("newdir/x.txt").is_file(),
        "files must survive unstaging"
    );
    assert!(repo.join("newdir/y.txt").is_file());
    let status = fixture.git(&repo, &["status", "--porcelain"]);
    assert!(status.contains("?? newdir/"), "unexpected status: {status}");

    let again = core
        .unstage_added(&handle, "newdir")
        .await
        .expect_err("not added anymore");
    assert_eq!(again.status(), 400);
}

#[tokio::test]
async fn remove_untracked_deletes_the_file_but_refuses_tracked_paths() {
    let fixture = Fixture::new();
    let repo = fixture.init_repo("fixture-root/demo");
    fixture.write_in(&repo, "keep.txt", "keep\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Base"]);
    fixture.write_in(&repo, "one.txt", "one\n");

    let (core, handle) = demo(&fixture).await;
    core.remove_untracked(&handle, "one.txt")
        .await
        .expect("remove");
    assert!(!repo.join("one.txt").exists());

    // A clean tracked file is not part of the working-tree changes at all.
    let clean = core
        .remove_untracked(&handle, "keep.txt")
        .await
        .expect_err("clean");
    assert_eq!(clean.status(), 404);

    // A modified tracked file is listed, but deleting it is refused.
    fixture.write_in(&repo, "keep.txt", "keep changed\n");
    let tracked = core
        .remove_untracked(&handle, "keep.txt")
        .await
        .expect_err("tracked");
    assert_eq!(tracked.status(), 400);
    assert_eq!(tracked.api_message(), "not an untracked file: keep.txt");

    let missing = core
        .remove_untracked(&handle, "absent.txt")
        .await
        .expect_err("absent");
    assert_eq!(missing.status(), 404);
}

#[tokio::test]
async fn commit_tracked_includes_staged_work_but_never_untracked_files() {
    let fixture = Fixture::new();
    let repo = fixture.init_repo("fixture-root/demo");
    fixture.write_in(&repo, "base.txt", "base\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Base"]);
    fixture.write_in(&repo, "staged-new.txt", "staged new\n");
    fixture.git(&repo, &["add", "--", "staged-new.txt"]);
    fixture.write_in(&repo, "base.txt", "base\nunstaged tracked edit\n");
    fixture.write_in(&repo, "loose.txt", "loose\n");

    let (core, handle) = demo(&fixture).await;
    core.commit_tracked(&handle, "  Mixed commit  ")
        .await
        .expect("commit");

    let tree = fixture.git(&repo, &["ls-tree", "-r", "--name-only", "HEAD"]);
    assert!(tree.contains("staged-new.txt"));
    assert!(
        !tree.contains("loose.txt"),
        "untracked files must not be committed"
    );
    assert_eq!(
        fixture.git(&repo, &["log", "-1", "--format=%s"]).trim(),
        "Mixed commit",
        "the message must be trimmed"
    );
    let status = fixture.git(&repo, &["status", "--porcelain"]);
    assert_eq!(status.trim(), "?? loose.txt");
}

#[tokio::test]
async fn commit_tracked_rejects_empty_messages_and_empty_changesets() {
    let fixture = Fixture::new();
    let repo = fixture.init_repo("fixture-root/demo");
    fixture.write_in(&repo, "base.txt", "base\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Base"]);

    let (core, handle) = demo(&fixture).await;
    let blank = core
        .commit_tracked(&handle, "   \n ")
        .await
        .expect_err("blank");
    assert_eq!(blank.api_message(), "commit message must not be empty");

    let nothing = core
        .commit_tracked(&handle, "nothing to do")
        .await
        .expect_err("empty");
    assert_eq!(nothing.api_message(), "no tracked changes to commit");
}

#[tokio::test]
async fn commit_tracked_commits_a_mode_only_change() {
    let fixture = Fixture::new();
    let repo = fixture.init_repo("fixture-root/demo");
    let tool = fixture.write_in(&repo, "tool.sh", "#!/bin/sh\necho hi\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Base"]);
    fixture.chmod(&tool, true);

    let (core, handle) = demo(&fixture).await;
    let status = core.work_status(&handle).await.expect("status");
    assert_eq!(status.files.len(), 1);
    assert_eq!(status.files[0].code, " M");

    core.commit_tracked(&handle, "Mode only")
        .await
        .expect("commit");
    let entry = fixture.git(&repo, &["ls-tree", "HEAD", "tool.sh"]);
    assert!(entry.starts_with("100755"), "unexpected mode: {entry}");
}

#[tokio::test]
async fn write_operations_reject_unsafe_paths_before_touching_git() {
    let fixture = Fixture::new();
    let repo = fixture.init_repo("fixture-root/demo");
    fixture.write_in(&repo, "keep.txt", "keep\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Base"]);
    let before = fixture.head(&repo);

    let (core, handle) = demo(&fixture).await;
    for path in ["../escape.txt", "/etc/passwd", "a/../../escape.txt", ""] {
        let error = core
            .add_untracked(&handle, path)
            .await
            .expect_err("unsafe path must be rejected");
        assert_eq!(error.status(), 400, "path {path:?}");
        assert_eq!(error.api_message(), "invalid file path");
    }
    assert_eq!(fixture.head(&repo), before);
    assert!(fixture
        .git(&repo, &["diff", "--cached", "--name-only"])
        .trim()
        .is_empty());

    // Repositories outside the served root are not addressable at all.
    let outside = Core::with_git(
        fixture.serve_root(),
        Arc::new(system_git()) as Arc<dyn GitCli>,
    )
    .await
    .expect("core");
    for id in ["../demo", "/etc", ".."] {
        let error = outside.repo(id).await.expect_err("outside root");
        assert_eq!(error.status(), 404);
        assert_eq!(error.api_message(), format!("unknown repo: {id}"));
    }
}
