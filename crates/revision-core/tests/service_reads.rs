//! Read-side behaviour against a real git binary: working-tree status, diffs,
//! file expansion, the size caps, commit detail and log pagination/search.

mod support;

use std::sync::Arc;

use revision_core::{ChangeCounts, Core, FileStatus, GitCli, RepoHandle};
use support::{system_git, Fixture};

async fn demo(fixture: &Fixture) -> (Core, RepoHandle) {
    let git: Arc<dyn GitCli> = Arc::new(system_git());
    let core = Core::with_git(fixture.serve_root(), git)
        .await
        .expect("core");
    let handle = core.repo("demo").await.expect("demo handle");
    (core, handle)
}

/// The full staged/unstaged/untracked matrix, mirroring the golden fixture.
fn build_matrix(fixture: &Fixture) -> std::path::PathBuf {
    let repo = fixture.init_repo("fixture-root/demo");
    for name in [
        "tracked.txt",
        "both.txt",
        "dir/tracked2.txt",
        "gone.txt",
        "deleted-unstaged.txt",
        "rename-old.txt",
        "mixed/tracked-inside.txt",
    ] {
        fixture.write_in(&repo, name, &format!("seed {name}\n"));
    }
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(
        &repo,
        &["commit", "--quiet", "-m", "Seed working tree matrix"],
    );

    // Staged modification.
    fixture.write_in(&repo, "tracked.txt", "seed tracked.txt\nstaged line\n");
    fixture.git(&repo, &["add", "--", "tracked.txt"]);

    // Unstaged modification.
    fixture.write_in(
        &repo,
        "dir/tracked2.txt",
        "seed dir/tracked2.txt\nunstaged line\n",
    );

    // Staged and unstaged modification of the same file.
    fixture.write_in(&repo, "both.txt", "seed both.txt\nstaged line\n");
    fixture.git(&repo, &["add", "--", "both.txt"]);
    fixture.write_in(
        &repo,
        "both.txt",
        "seed both.txt\nstaged line\nworktree line\n",
    );

    // Staged deletion.
    fixture.git(&repo, &["rm", "--quiet", "gone.txt"]);
    // Unstaged deletion: removed on disk, index untouched.
    std::fs::remove_file(repo.join("deleted-unstaged.txt")).expect("remove");

    // Staged rename.
    fixture.git(&repo, &["mv", "rename-old.txt", "rename-new.txt"]);

    // Staged additions.
    fixture.write_in(&repo, "added-dir/one.txt", "added one\n");
    fixture.write_in(&repo, "added-dir/two.txt", "added two\n");
    fixture.git(&repo, &["add", "--", "added-dir"]);

    // Untracked tree, pure and mixed with a tracked change.
    fixture.write_in(&repo, "pure-untracked/a.txt", "pure a\n");
    fixture.write_in(&repo, "pure-untracked/nested/b.txt", "pure b\n");
    fixture.write_in(&repo, "mixed/untracked-inside.txt", "mixed untracked\n");
    fixture.write_in(
        &repo,
        "mixed/tracked-inside.txt",
        "seed mixed/tracked-inside.txt\nmixed line\n",
    );

    repo
}

#[tokio::test]
async fn work_status_reports_every_two_letter_code() {
    let fixture = Fixture::new();
    let repo = build_matrix(&fixture);
    let (core, handle) = demo(&fixture).await;
    assert!(repo.exists());

    let status = core.work_status(&handle).await.expect("status");
    assert!(status.has_head);
    let by_path = |path: &str| -> revision_core::WorkFile {
        status
            .files
            .iter()
            .find(|file| file.path == path)
            .unwrap_or_else(|| panic!("missing {path}: {:?}", status.files))
            .clone()
    };

    let tracked = by_path("tracked.txt");
    assert_eq!(tracked.code, "M ");
    assert!(tracked.staged && !tracked.unstaged && !tracked.untracked);

    let unstaged = by_path("dir/tracked2.txt");
    assert_eq!(unstaged.code, " M");
    assert!(!unstaged.staged && unstaged.unstaged);

    let both = by_path("both.txt");
    assert_eq!(both.code, "MM");
    assert!(both.staged && both.unstaged);

    assert_eq!(by_path("gone.txt").code, "D ");
    assert_eq!(by_path("deleted-unstaged.txt").code, " D");

    let renamed = by_path("rename-new.txt");
    assert_eq!(renamed.code, "R ");
    assert_eq!(renamed.old_path.as_deref(), Some("rename-old.txt"));

    let added = by_path("added-dir/one.txt");
    assert_eq!(added.code, "A ");
    assert!(added.staged);

    let untracked = by_path("pure-untracked/a.txt");
    assert_eq!(untracked.code, "??");
    assert!(untracked.untracked && !untracked.staged && !untracked.unstaged);
    assert_eq!(
        untracked.additions, None,
        "untracked files have no numstat entry"
    );

    assert_eq!(by_path("mixed/tracked-inside.txt").code, " M");
    assert_eq!(by_path("mixed/untracked-inside.txt").code, "??");
}

#[tokio::test]
async fn work_diff_for_a_pure_rename_has_no_hunks() {
    let fixture = Fixture::new();
    build_matrix(&fixture);
    let (core, handle) = demo(&fixture).await;

    let diff = core
        .work_diff(&handle, "rename-new.txt")
        .await
        .expect("diff");
    assert_eq!(diff.file, "rename-new.txt");
    assert!(!diff.binary);
    assert!(!diff.too_large);
    assert!(diff.hunks.is_empty(), "a 100% rename has no hunks");
    assert_eq!(
        diff.counts,
        Some(ChangeCounts {
            additions: 0,
            deletions: 0
        })
    );
}

#[tokio::test]
async fn work_diff_for_an_untracked_file_is_a_new_file_patch() {
    let fixture = Fixture::new();
    build_matrix(&fixture);
    let (core, handle) = demo(&fixture).await;

    let diff = core
        .work_diff(&handle, "pure-untracked/a.txt")
        .await
        .expect("diff");
    assert!(!diff.binary);
    assert!(!diff.too_large);
    assert!(diff.bytes > 0);
    assert_eq!(diff.hunks.len(), 1);
    assert_eq!(
        diff.counts,
        Some(ChangeCounts {
            additions: 1,
            deletions: 0
        })
    );
    assert_eq!(diff.hunks[0].hunk.new_start, 1);
    assert!(!diff.hunks[0].rows.is_empty());
}

#[tokio::test]
async fn work_diff_for_an_unmodified_file_is_not_found() {
    let fixture = Fixture::new();
    build_matrix(&fixture);
    let (core, handle) = demo(&fixture).await;

    let error = core
        .work_diff(&handle, "absent.txt")
        .await
        .expect_err("404");
    assert_eq!(error.status(), 404);
    assert_eq!(
        error.api_message(),
        "file not among working tree changes: absent.txt"
    );
}

#[tokio::test]
async fn binary_files_short_circuit_the_work_diff() {
    let fixture = Fixture::new();
    let repo = fixture.init_repo("fixture-root/demo");
    fixture.write_bytes("fixture-root/demo/blob.bin", &[0x00, 0x01, 0x02, 0x03]);
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Seed binary"]);
    fixture.write_bytes("fixture-root/demo/blob.bin", &[0x00, 0x09, 0x09, 0x00]);

    let (core, handle) = demo(&fixture).await;
    let status = core.work_status(&handle).await.expect("status");
    let blob = status
        .files
        .iter()
        .find(|file| file.path == "blob.bin")
        .expect("blob");
    assert!(blob.binary);
    assert_eq!(blob.additions, None);
    assert_eq!(blob.deletions, None);

    let diff = core.work_diff(&handle, "blob.bin").await.expect("diff");
    assert!(diff.binary);
    assert!(!diff.too_large);
    assert_eq!(diff.bytes, 0);
    assert_eq!(diff.counts, None);
    assert!(diff.hunks.is_empty());
}

#[tokio::test]
async fn work_file_returns_both_sides_and_respects_deletions() {
    let fixture = Fixture::new();
    build_matrix(&fixture);
    let (core, handle) = demo(&fixture).await;

    let modified = core
        .work_file(&handle, "tracked.txt")
        .await
        .expect("modified");
    assert_eq!(modified.old.as_deref(), Some("seed tracked.txt\n"));
    assert_eq!(
        modified.new.as_deref(),
        Some("seed tracked.txt\nstaged line\n")
    );
    assert!(!modified.too_large);

    // The reference leaves BOTH sides null for an untracked file; the content
    // is served by `work_diff` instead. Pinned so the port keeps parity.
    let untracked = core
        .work_file(&handle, "pure-untracked/a.txt")
        .await
        .expect("untracked");
    assert_eq!(untracked.old, None);
    assert_eq!(untracked.new, None);

    let staged_deletion = core
        .work_file(&handle, "gone.txt")
        .await
        .expect("staged deletion");
    assert_eq!(staged_deletion.old.as_deref(), Some("seed gone.txt\n"));
    assert_eq!(staged_deletion.new, None);

    let unstaged_deletion = core
        .work_file(&handle, "deleted-unstaged.txt")
        .await
        .expect("unstaged deletion");
    assert_eq!(
        unstaged_deletion.old.as_deref(),
        Some("seed deleted-unstaged.txt\n")
    );
    assert_eq!(unstaged_deletion.new, None);

    let renamed = core
        .work_file(&handle, "rename-new.txt")
        .await
        .expect("rename");
    assert_eq!(renamed.old.as_deref(), Some("seed rename-old.txt\n"));
    assert_eq!(renamed.new.as_deref(), Some("seed rename-old.txt\n"));

    let added = core
        .work_file(&handle, "added-dir/one.txt")
        .await
        .expect("added");
    assert_eq!(added.old, None, "a newly added file has no HEAD side");
    assert_eq!(added.new.as_deref(), Some("added one\n"));
}

#[tokio::test]
async fn content_cap_is_byte_based_and_exclusive() {
    let fixture = Fixture::new();
    let repo = fixture.init_repo("fixture-root/demo");
    fixture.write_in(&repo, "exact.txt", "seed\n");
    fixture.write_in(&repo, "big.txt", "seed\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Seed caps"]);

    fixture.write_in(&repo, "exact.txt", &"b".repeat(1_000_000));
    fixture.write_in(&repo, "big.txt", &"a".repeat(1_000_001));

    let (core, handle) = demo(&fixture).await;

    let exact = core.work_file(&handle, "exact.txt").await.expect("exact");
    assert!(!exact.too_large, "exactly at the cap is still readable");
    assert_eq!(exact.new.as_ref().map(String::len), Some(1_000_000));

    let big = core.work_file(&handle, "big.txt").await.expect("big");
    assert!(big.too_large);
    assert_eq!(big.new, None);
}

#[tokio::test]
async fn diff_cap_counts_code_units_while_content_cap_counts_bytes() {
    let fixture = Fixture::new();
    let repo = fixture.init_repo("fixture-root/demo");
    fixture.write_in(&repo, "multibyte.txt", "seed\n");
    fixture.write_in(&repo, "huge.txt", "seed\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Seed caps"]);

    // 400k CJK characters: 400k UTF-16 units but 1.2 MB on disk.
    let multibyte = "你".repeat(400_000);
    fixture.write_in(&repo, "multibyte.txt", &multibyte);
    fixture.write_in(&repo, "huge.txt", &"x".repeat(1_600_000));

    let (core, handle) = demo(&fixture).await;

    let content = core
        .work_file(&handle, "multibyte.txt")
        .await
        .expect("content");
    assert!(content.too_large, "1.2 MB of UTF-8 exceeds the byte cap");

    let diff = core
        .work_diff(&handle, "multibyte.txt")
        .await
        .expect("diff");
    assert!(!diff.too_large, "400k code units stay under the diff cap");
    assert!(diff.bytes < revision_core::DIFF_CHAR_CAP);
    assert_eq!(diff.counts.map(|counts| counts.additions), Some(1));

    let huge = core
        .work_diff(&handle, "huge.txt")
        .await
        .expect("huge diff");
    assert!(huge.too_large);
    assert!(huge.bytes > revision_core::DIFF_CHAR_CAP);
    assert_eq!(huge.counts, None);
    assert!(huge.hunks.is_empty());
}

#[tokio::test]
async fn commit_detail_covers_root_add_modify_delete_and_merge() {
    let fixture = Fixture::new();
    let repo = fixture.init_repo("fixture-root/demo");
    fixture.write_in(&repo, "a.txt", "alpha\n");
    fixture.write_in(&repo, "dir/b.txt", "bravo\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Root commit"]);
    let root = fixture.head(&repo);

    fixture.write_in(&repo, "a.txt", "alpha\nsecond line\n");
    fixture.write_in(&repo, "c.txt", "charlie\n");
    fixture.git(&repo, &["rm", "--quiet", "dir/b.txt"]);
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(
        &repo,
        &["commit", "--quiet", "-m", "Modify, add and delete"],
    );
    let second = fixture.head(&repo);

    fixture.git(&repo, &["checkout", "--quiet", "-b", "feature", &root]);
    fixture.write_in(&repo, "feature.txt", "feature body\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Feature commit"]);
    fixture.git(&repo, &["checkout", "--quiet", "main"]);
    fixture.write_in(&repo, "other.txt", "main body\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Main commit"]);
    let main_tip = fixture.head(&repo);
    fixture.git(
        &repo,
        &[
            "merge",
            "--quiet",
            "--no-ff",
            "-m",
            "Merge feature",
            "feature",
        ],
    );
    let merge = fixture.head(&repo);

    let (core, handle) = demo(&fixture).await;

    let root_detail = core
        .commit_detail(&handle, &root)
        .await
        .expect("root detail");
    assert_eq!(root_detail.diff_base, None);
    assert!(!root_detail.is_merge);
    assert!(root_detail.parents.is_empty());
    assert_eq!(root_detail.subject, "Root commit");
    assert_eq!(root_detail.files_changed, Some(2));
    assert_eq!(root_detail.additions, Some(2));
    assert_eq!(root_detail.deletions, Some(0));
    let paths: Vec<&str> = root_detail
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    assert_eq!(paths, vec!["a.txt", "dir/b.txt"]);
    assert!(root_detail
        .files
        .iter()
        .all(|file| file.status == FileStatus::Added));

    let second_detail = core.commit_detail(&handle, &second).await.expect("second");
    assert_eq!(second_detail.diff_base.as_deref(), Some(root.as_str()));
    let status_of = |path: &str| {
        second_detail
            .files
            .iter()
            .find(|file| file.path == path)
            .unwrap_or_else(|| panic!("missing {path}"))
            .status
    };
    assert_eq!(status_of("a.txt"), FileStatus::Modified);
    assert_eq!(status_of("c.txt"), FileStatus::Added);
    assert_eq!(status_of("dir/b.txt"), FileStatus::Deleted);
    assert_eq!(second_detail.files_changed, Some(3));

    let merge_detail = core.commit_detail(&handle, &merge).await.expect("merge");
    assert!(merge_detail.is_merge);
    assert_eq!(merge_detail.parents.len(), 2);
    assert_eq!(merge_detail.parents[0], main_tip);
    assert_eq!(merge_detail.diff_base.as_deref(), Some(main_tip.as_str()));
    assert!(merge_detail
        .files
        .iter()
        .any(|file| file.path == "feature.txt" && file.status == FileStatus::Added));

    // Short revisions are accepted, non-hex ones are rejected before git runs.
    let short = core
        .commit_detail(&handle, &second[..7])
        .await
        .expect("short sha");
    assert_eq!(short.sha, second);
    let invalid = core
        .commit_detail(&handle, "not-a-sha")
        .await
        .expect_err("invalid");
    assert_eq!(invalid.status(), 400);
    assert_eq!(invalid.api_message(), "invalid revision: not-a-sha");
}

#[tokio::test]
async fn commit_diff_and_commit_file_cover_both_sides() {
    let fixture = Fixture::new();
    let repo = fixture.init_repo("fixture-root/demo");
    fixture.write_in(&repo, "a.txt", "alpha\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Root commit"]);
    let root = fixture.head(&repo);

    fixture.git(&repo, &["rm", "--quiet", "a.txt"]);
    fixture.write_in(&repo, "b.txt", "bravo\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Delete a, add b"]);
    let second = fixture.head(&repo);

    let (core, handle) = demo(&fixture).await;

    let root_diff = core
        .commit_diff(&handle, &root, "a.txt")
        .await
        .expect("root diff");
    assert_eq!(root_diff.base, None);
    assert_eq!(root_diff.status, FileStatus::Added);
    assert!(!root_diff.too_large);
    assert_eq!(root_diff.hunks.len(), 1);
    assert_eq!(
        root_diff.counts,
        Some(ChangeCounts {
            additions: 1,
            deletions: 0
        })
    );
    assert_eq!(root_diff.hunks[0].rows.len(), 1);

    let deleted_diff = core
        .commit_diff(&handle, &second, "a.txt")
        .await
        .expect("deleted");
    assert_eq!(deleted_diff.status, FileStatus::Deleted);
    assert_eq!(deleted_diff.base.as_deref(), Some(root.as_str()));

    let deleted_file = core
        .commit_file(&handle, &second, "a.txt")
        .await
        .expect("file");
    assert_eq!(deleted_file.old.as_deref(), Some("alpha\n"));
    assert_eq!(deleted_file.new, None);

    let added_file = core
        .commit_file(&handle, &second, "b.txt")
        .await
        .expect("file");
    assert_eq!(added_file.old, None);
    assert_eq!(added_file.new.as_deref(), Some("bravo\n"));

    let missing = core
        .commit_diff(&handle, &second, "nope.txt")
        .await
        .expect_err("404");
    assert_eq!(missing.status(), 404);
    assert_eq!(missing.api_message(), "file not in commit: nope.txt");
}

#[tokio::test]
async fn commit_diff_above_the_buffer_cap_degrades_to_an_empty_patch() {
    let fixture = Fixture::new();
    let repo = fixture.init_repo("fixture-root/demo");
    fixture.write_in(&repo, "seed.txt", "seed\n");
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Seed"]);

    fixture.write_in(&repo, "big.txt", &"x".repeat(1_600_000));
    fixture.git(&repo, &["add", "-A"]);
    fixture.git(&repo, &["commit", "--quiet", "-m", "Big file"]);
    let big = fixture.head(&repo);

    let (core, handle) = demo(&fixture).await;
    let diff = core
        .commit_diff(&handle, &big, "big.txt")
        .await
        .expect("diff");

    // Known reference behaviour: reading the patch with a maxBuffer of
    // DIFF_CHAR_CAP+1024 fails, and the failure is downgraded to an empty patch
    // instead of `tooLarge: true`. Pinned here so the port does not silently
    // "fix" it into a different contract.
    assert!(!diff.too_large);
    assert_eq!(diff.bytes, 0);
    assert!(diff.hunks.is_empty());
    assert_eq!(
        diff.counts,
        Some(ChangeCounts {
            additions: 0,
            deletions: 0
        })
    );

    // The blob endpoint still reports the oversize correctly.
    let file = core
        .commit_file(&handle, &big, "big.txt")
        .await
        .expect("file");
    assert!(file.too_large);
    assert_eq!(file.new, None);
}

fn fast_import_stream(count: usize) -> String {
    let mut stream = String::new();
    for index in 0..count {
        let own_work = index + 5 >= count;
        let subject = if own_work {
            format!("Other work {index:03}")
        } else {
            format!("Match golden history {index:03}")
        };
        let author = if own_work {
            "Second Author <second@example.com>"
        } else {
            "Golden Author <author@example.com>"
        };
        stream.push_str("commit refs/heads/main\n");
        stream.push_str(&format!("mark :{}\n", index + 1));
        stream.push_str(&format!("author {author} 1700000000 +0000\n"));
        stream.push_str("committer Golden Committer <committer@example.com> 1700000000 +0000\n");
        stream.push_str(&format!("data {}\n{subject}\n", subject.len()));
        if index > 0 {
            stream.push_str(&format!("from :{index}\n"));
        }
    }
    stream.push_str(&format!("reset refs/heads/alias\nfrom :{count}\n"));
    stream
}

#[tokio::test]
async fn log_paginates_at_one_hundred_and_search_refilters() {
    let fixture = Fixture::new();
    let repo = fixture.init_repo("fixture-root/demo");
    fixture.git_stdin(
        &repo,
        &["fast-import", "--quiet"],
        fast_import_stream(110).as_bytes(),
    );
    fixture.git(&repo, &["reset", "--hard", "--quiet", "refs/heads/main"]);
    fixture.git(
        &repo,
        &["update-ref", "refs/remotes/origin/main", "refs/heads/main"],
    );

    let (core, handle) = demo(&fixture).await;

    let first_page = core.log(&handle, "HEAD", 0, "").await.expect("page 1");
    assert_eq!(first_page.commits.len(), 100);
    assert!(first_page.has_more);
    assert_eq!(first_page.commits[0].subject, "Other work 109");
    assert_eq!(first_page.commits[0].parents, 1);

    let second_page = core.log(&handle, "HEAD", 100, "").await.expect("page 2");
    assert_eq!(second_page.commits.len(), 10);
    assert!(!second_page.has_more);

    let beyond = core.log(&handle, "HEAD", 1000, "").await.expect("beyond");
    assert!(beyond.commits.is_empty());
    assert!(!beyond.has_more);

    let matches = core
        .log(&handle, "main", 0, "golden history")
        .await
        .expect("search");
    assert_eq!(matches.commits.len(), 100);
    assert!(matches.has_more);

    let tail = core
        .log(&handle, "main", 100, "golden history")
        .await
        .expect("search page 2");
    assert_eq!(tail.commits.len(), 5);
    assert!(!tail.has_more);

    let upper = core
        .log(&handle, "main", 0, "GOLDEN HISTORY")
        .await
        .expect("case-insensitive");
    assert_eq!(upper.commits.len(), 100);

    let other = core
        .log(&handle, "main", 0, "second author")
        .await
        .expect("author search");
    assert_eq!(other.commits.len(), 5);
    assert!(!other.has_more);

    let none = core
        .log(&handle, "main", 0, "nothing-matches-this")
        .await
        .expect("no match");
    assert!(none.commits.is_empty());

    let missing_branch = core
        .log(&handle, "nope", 0, "")
        .await
        .expect_err("bad branch");
    assert!(missing_branch.is_git());
    assert_eq!(missing_branch.status(), 502);
}

#[tokio::test]
async fn branches_list_locals_and_remote_tracking_refs() {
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
    fixture.git(&repo, &["remote", "set-head", "origin", "-a"]);

    let (core, handle) = demo(&fixture).await;
    let branches = core.branches(&handle).await.expect("branches");

    let main = branches
        .iter()
        .find(|branch| branch.name == "main")
        .expect("main");
    assert!(main.current);
    assert!(!main.remote);
    assert!(branches
        .iter()
        .any(|branch| branch.name == "origin/feature" && branch.remote && !branch.current));
    assert!(branches
        .iter()
        .any(|branch| branch.name == "origin/main" && branch.remote));

    // A detached HEAD shows up as a current pseudo entry instead of a real
    // branch, and no named branch is current any more.
    fixture.git(&repo, &["checkout", "--quiet", "--detach", "HEAD"]);
    let detached = core.branches(&handle).await.expect("detached branches");
    assert!(detached
        .iter()
        .any(|branch| branch.current && branch.name.starts_with("(HEAD detached")));
    assert!(!detached
        .iter()
        .any(|branch| branch.current && (branch.name == "main" || branch.name == "feature")));
}
