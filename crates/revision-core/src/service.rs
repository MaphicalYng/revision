//! Operation layer: everything the HTTP/desktop boundary can ask for.
//!
//! Each method mirrors one reference behaviour (including its error messages
//! and its deliberate quirks), and takes a [`RepoHandle`] so no operation can
//! address a directory outside the served root. Write operations additionally
//! re-validate the repository membership and the repo-relative path before they
//! touch the index or the working tree.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

use regex::Regex;

use crate::diff::{count_changes, parse_git_diff, to_side_by_side};
use crate::error::CoreError;
use crate::git::{
    describe_failure, Cancellation, CancellingGit, GitCli, GitSpec, StreamControl, SystemGit,
    DEFAULT_TIMEOUT, REMOTE_TIMEOUT,
};
use crate::model::{
    BlobText, BranchInfo, ChangeCounts, CheckoutResult, CommitDetail, CommitFile, CommitFileDiff,
    CommitFileText, CommitSummary, FileDiff, FileStatus, Hunk, HunkWithRows, LogPage, RepoInfo,
    WorkFile, WorkFileDiff, WorkFileText, WorkStatus,
};
use crate::repo::{validate_revision, RepoHandle, RepoRegistry};
use crate::{utf16_len, CONTENT_CHAR_CAP, DIFF_CHAR_CAP, LOG_PAGE};

/// Pretty format for one log line; `\x1f` separates the fields.
pub const LOG_FORMAT: &str = "--pretty=format:%H%x1f%h%x1f%an%x1f%ae%x1f%aI%x1f%P%x1f%s";
/// Log format used by search, which appends the ref the commit was reached from.
pub const SEARCH_LOG_FORMAT: &str =
    "--pretty=format:%H%x1f%h%x1f%an%x1f%ae%x1f%aI%x1f%P%x1f%s%x1f%S";
/// Commit metadata format for [`Core::commit_detail`].
const COMMIT_FORMAT: &str = "--format=%H%x1f%h%x1f%an%x1f%ae%x1f%aI%x1f%P%x1f%s%x1f%b";
/// Longest accepted branch name.
pub const MAX_BRANCH_LEN: usize = 300;
/// Longest accepted search query.
pub const MAX_QUERY_LEN: usize = 300;
/// Longest accepted commit message.
pub const MAX_MESSAGE_LEN: usize = 10_000;

static SHORTSTAT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(\d+) files? changed(?:, (\d+) insertions?\(\+\))?(?:, (\d+) deletions?\(-\))?")
        .expect("shortstat regex")
});

/// Validate a branch name the way the reference does.
pub fn validate_branch(branch: &str) -> Result<(), CoreError> {
    if branch.is_empty() || utf16_len(branch) > MAX_BRANCH_LEN {
        return Err(CoreError::bad_request("invalid branch"));
    }
    Ok(())
}

/// Validate a search query length.
pub fn validate_query(query: &str) -> Result<(), CoreError> {
    if utf16_len(query) > MAX_QUERY_LEN {
        return Err(CoreError::bad_request("invalid search query"));
    }
    Ok(())
}

/// Validate and normalise a commit message, returning the trimmed value.
pub fn validate_message(message: &str) -> Result<String, CoreError> {
    if utf16_len(message) > MAX_MESSAGE_LEN {
        return Err(CoreError::bad_request("invalid commit message"));
    }
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return Err(CoreError::bad_request("commit message must not be empty"));
    }
    Ok(trimmed.to_string())
}

/// Parse one `\x1f`-separated log line.
pub fn parse_commit(line: &str, current_branch: Option<&str>) -> CommitSummary {
    let parts: Vec<&str> = line.split('\x1f').collect();
    let field = |index: usize| parts.get(index).copied().unwrap_or("");
    let parents = field(5);
    let source = field(7);
    CommitSummary {
        sha: field(0).to_string(),
        short_sha: field(1).to_string(),
        author: field(2).to_string(),
        email: field(3).to_string(),
        date: field(4).to_string(),
        parents: if parents.is_empty() {
            0
        } else {
            parents.split(' ').count()
        },
        subject: field(6).to_string(),
        source_branch: if source.is_empty() || Some(source) == current_branch {
            None
        } else {
            Some(source.to_string())
        },
    }
}

fn commit_matches(commit: &CommitSummary, query: &str) -> bool {
    let haystack = format!(
        "{} {} {} {} {}",
        commit.subject, commit.author, commit.email, commit.short_sha, commit.sha
    )
    .to_lowercase();
    haystack.contains(query)
}

/// Lenient integer parse that mirrors `parseInt` on trimmed output.
fn parse_leading_u64(text: &str) -> Option<u64> {
    let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

struct NumStat {
    additions: Option<u64>,
    deletions: Option<u64>,
}

impl NumStat {
    fn binary(&self) -> bool {
        self.additions.is_none() || self.deletions.is_none()
    }
}

/// Parse `--numstat` output into path -> counts, collapsing `old => new` renames.
fn parse_numstat(output: &str) -> HashMap<String, NumStat> {
    let mut map = HashMap::new();
    for line in output.split('\n') {
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 3 {
            continue;
        }
        let additions = if parts[0] == "-" {
            None
        } else {
            parts[0].parse().ok()
        };
        let deletions = if parts[1] == "-" {
            None
        } else {
            parts[1].parse().ok()
        };
        let mut path = parts[2..].join("\t");
        // numstat renders renames as "old => new"; the pattern is greedy, so the
        // split happens at the last separator.
        if let Some(position) = path.rfind(" => ") {
            let tail = path.split_off(position + 4);
            path = tail;
        }
        map.insert(
            path,
            NumStat {
                additions,
                deletions,
            },
        );
    }
    map
}

fn find_file_diff<'a>(parsed: &'a [FileDiff], file: &str) -> Option<&'a FileDiff> {
    parsed
        .iter()
        .find(|diff| diff.new_path.as_deref().or(diff.old_path.as_deref()) == Some(file))
        .or_else(|| parsed.first())
}

fn with_rows(diffs: &[Hunk]) -> Vec<HunkWithRows> {
    diffs
        .iter()
        .map(|hunk| HunkWithRows {
            hunk: hunk.clone(),
            rows: to_side_by_side(std::slice::from_ref(hunk)),
        })
        .collect()
}

/// Served root plus the operation surface.
#[derive(Clone)]
pub struct Core {
    git: Arc<dyn GitCli>,
    registry: RepoRegistry,
    /// The token every git call of this core is cancelled by, when one was
    /// injected. The `git` and `registry` fields already carry the decorator
    /// that installs it; this is the handle the owner calls `cancel()` on.
    cancellation: Option<Cancellation>,
}

impl std::fmt::Debug for Core {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Core")
            .field("root", &self.registry.root())
            .field("cancellable", &self.cancellation.is_some())
            .finish()
    }
}

impl Core {
    /// Open `root` with the real git CLI.
    pub async fn open(root: impl Into<PathBuf>) -> Result<Self, CoreError> {
        Self::with_git(root, Arc::new(SystemGit::new())).await
    }

    /// Open `root` with an injected git backend.
    pub async fn with_git(
        root: impl Into<PathBuf>,
        git: Arc<dyn GitCli>,
    ) -> Result<Self, CoreError> {
        let registry = RepoRegistry::new(root, git.clone()).await?;
        Ok(Self {
            git,
            registry,
            cancellation: None,
        })
    }

    /// Open `root` with an injected backend *and* a shared cancellation token.
    ///
    /// The token is installed by a decorator *before* the registry is built, so
    /// every git call this core makes — `run`, `stream`, the repository scan
    /// and its metadata probes — carries it. Nothing keeps a reference to the
    /// undecorated backend.
    pub async fn with_git_and_cancellation(
        root: impl Into<PathBuf>,
        git: Arc<dyn GitCli>,
        cancellation: Cancellation,
    ) -> Result<Self, CoreError> {
        Self::with_git(root, CancellingGit::wrap(git, cancellation.clone()))
            .await
            .map(|core| Self {
                cancellation: Some(cancellation),
                ..core
            })
    }

    /// Same core, additionally cancelled by `cancellation`.
    ///
    /// Both backends are rebuilt from the new decorator — the registry included
    /// — so no call can bypass the token. A core that already carried a token
    /// keeps it as a second source: cancelling either one stops the call.
    pub fn with_cancellation(&self, cancellation: Cancellation) -> Self {
        let git = CancellingGit::wrap(self.git.clone(), cancellation.clone());
        Self {
            git: git.clone(),
            registry: self.registry.rewrapped(git),
            cancellation: Some(cancellation),
        }
    }

    pub fn root(&self) -> &std::path::Path {
        self.registry.root()
    }

    pub fn registry(&self) -> &RepoRegistry {
        &self.registry
    }

    pub fn git(&self) -> &Arc<dyn GitCli> {
        &self.git
    }

    /// The shared token this core was built with, when it has one.
    pub fn cancellation(&self) -> Option<&Cancellation> {
        self.cancellation.as_ref()
    }

    /// Fresh repository listing (the endpoint that must not be stale).
    pub async fn list_repos(&self) -> Result<Vec<RepoInfo>, CoreError> {
        self.registry.scan().await
    }

    /// Resolve a repository id; this is the only way to obtain a handle.
    pub async fn repo(&self, id: &str) -> Result<RepoHandle, CoreError> {
        self.registry.resolve(id).await
    }

    // ------------------------------------------------------------ reads ---

    /// Local and remote-tracking branches.
    pub async fn branches(&self, repo: &RepoHandle) -> Result<Vec<BranchInfo>, CoreError> {
        let parse = |line: &str, remote: bool| -> Option<BranchInfo> {
            // `%(HEAD)` is one character: "*" for the checked-out branch.
            let mut chars = line.chars();
            let marker = chars.next_back()?;
            let name: String = line.chars().take(line.chars().count() - 2).collect();
            Some(BranchInfo {
                name,
                current: marker == '*',
                remote,
            })
        };

        let output = self
            .git
            .run(
                repo.path(),
                &GitSpec::new(["branch", "--list", "--format=%(refname:short) %(HEAD)"]),
            )
            .await?;
        let locals: Vec<BranchInfo> = output
            .split('\n')
            .filter(|line| !line.is_empty())
            .filter_map(|line| parse(line, false))
            .collect();

        let mut remotes = Vec::new();
        if let Ok(remote_output) = self
            .git
            .run(
                repo.path(),
                &GitSpec::new([
                    "branch",
                    "-r",
                    "--list",
                    "--format=%(refname:short) %(HEAD)",
                ]),
            )
            .await
        {
            // `origin/HEAD -> origin/main` is a symref, not a branch.
            remotes = remote_output
                .split('\n')
                .filter(|line| !line.is_empty() && !line.contains("->"))
                .filter_map(|line| parse(line, true))
                .collect();
        }

        let mut all = locals;
        all.extend(remotes);
        Ok(all)
    }

    /// One page of the log, or a streamed search when `query` is non-empty.
    pub async fn log(
        &self,
        repo: &RepoHandle,
        branch: &str,
        skip: usize,
        query: &str,
    ) -> Result<LogPage, CoreError> {
        validate_branch(branch)?;
        validate_query(query)?;
        let query = query.trim().to_lowercase();
        if !query.is_empty() {
            return self.search_log(repo, branch, skip, &query).await;
        }

        let output = self
            .git
            .run(
                repo.path(),
                &GitSpec::new(["log", branch, LOG_FORMAT, "-n", "101", "--skip"])
                    .arg(skip.to_string()),
            )
            .await?;
        let lines: Vec<&str> = output.split('\n').filter(|line| !line.is_empty()).collect();
        let has_more = lines.len() > LOG_PAGE;
        let commits = lines
            .iter()
            .take(LOG_PAGE)
            .map(|line| parse_commit(line, None))
            .collect();
        Ok(LogPage { commits, has_more })
    }

    /// Search the history of every local and remote branch.
    ///
    /// Streaming matters: the reference stops reading as soon as it knows the
    /// page overflows, so a huge history is never materialised.
    async fn search_log(
        &self,
        repo: &RepoHandle,
        branch: &str,
        skip: usize,
        query: &str,
    ) -> Result<LogPage, CoreError> {
        let mut commits: Vec<CommitSummary> = Vec::new();
        let mut matched: usize = 0;
        let mut has_more = false;

        let mut on_line = |line: &str| -> StreamControl {
            if line.is_empty() {
                return StreamControl::Continue;
            }
            let commit = parse_commit(line, Some(branch));
            if !commit_matches(&commit, query) {
                return StreamControl::Continue;
            }
            matched += 1;
            if matched <= skip {
                return StreamControl::Continue;
            }
            if commits.len() < LOG_PAGE {
                commits.push(commit);
                return StreamControl::Continue;
            }
            has_more = true;
            StreamControl::Stop
        };

        let spec = GitSpec::new([
            "log",
            "--branches",
            "--remotes",
            SEARCH_LOG_FORMAT,
            "--source",
        ])
        .timeout(DEFAULT_TIMEOUT);
        // A stopped stream is a successful early exit (the page is full).
        self.git.stream(repo.path(), &spec, &mut on_line).await?;
        Ok(LogPage { commits, has_more })
    }

    /// Full commit metadata plus the file list of its diff against the first parent.
    pub async fn commit_detail(
        &self,
        repo: &RepoHandle,
        sha: &str,
    ) -> Result<CommitDetail, CoreError> {
        validate_revision(sha)?;
        let meta = self
            .git
            .run(
                repo.path(),
                &GitSpec::new(["show", "-s", COMMIT_FORMAT]).arg(sha),
            )
            .await?;
        let trimmed = meta.strip_suffix('\n').unwrap_or(&meta);
        let parts: Vec<&str> = trimmed.split('\x1f').collect();
        let field = |index: usize| parts.get(index).copied().unwrap_or("");

        let full_sha = field(0).to_string();
        let short_sha = field(1).to_string();
        let author = field(2).to_string();
        let email = field(3).to_string();
        let date = field(4).to_string();
        let parents: Vec<String> = field(5)
            .split_whitespace()
            .map(ToString::to_string)
            .collect();
        let subject = field(6).to_string();
        let body = field(7).to_string();
        let diff_base = parents.first().cloned();

        let mut files = self
            .commit_files(repo, &full_sha, diff_base.as_deref())
            .await?;

        let (mut additions, mut deletions, mut files_changed) = (None, None, None);
        match self
            .commit_shortstat(repo, &full_sha, diff_base.as_deref())
            .await
        {
            Ok(stat) => {
                if let Some(captures) = SHORTSTAT_RE.captures(&stat) {
                    files_changed = captures.get(1).and_then(|m| m.as_str().parse().ok());
                    additions = Some(
                        captures
                            .get(2)
                            .and_then(|m| m.as_str().parse().ok())
                            .unwrap_or(0),
                    );
                    deletions = Some(
                        captures
                            .get(3)
                            .and_then(|m| m.as_str().parse().ok())
                            .unwrap_or(0),
                    );
                }
            }
            // A count that could not be read stays unknown; a cancellation is
            // not an unknown count and must not be reported as success.
            Err(error) if error.is_cancelled() => return Err(error),
            Err(_) => {}
        }

        match self
            .commit_numstat(repo, &full_sha, diff_base.as_deref())
            .await
        {
            Ok(output) => {
                let stats = parse_numstat(&output);
                for file in &mut files {
                    if let Some(entry) = stats.get(&file.path) {
                        file.binary = entry.binary();
                        file.additions = if file.binary { None } else { entry.additions };
                        file.deletions = if file.binary { None } else { entry.deletions };
                    }
                }
            }
            Err(error) if error.is_cancelled() => return Err(error),
            Err(_) => {}
        }

        Ok(CommitDetail {
            sha: full_sha,
            short_sha,
            subject,
            body,
            author,
            email,
            date,
            parents: parents.clone(),
            files,
            additions,
            deletions,
            files_changed,
            is_merge: parents.len() > 1,
            diff_base,
        })
    }

    async fn commit_files(
        &self,
        repo: &RepoHandle,
        sha: &str,
        base: Option<&str>,
    ) -> Result<Vec<CommitFile>, CoreError> {
        let output = match base {
            Some(base) => {
                self.git
                    .run(
                        repo.path(),
                        &GitSpec::new([
                            "diff-tree",
                            "-r",
                            "-M",
                            "--no-commit-id",
                            "--name-status",
                            "-z",
                            base,
                            sha,
                        ]),
                    )
                    .await?
            }
            None => {
                self.git
                    .run(
                        repo.path(),
                        &GitSpec::new([
                            "diff-tree",
                            "--root",
                            "-r",
                            "-M",
                            "--no-commit-id",
                            "--name-status",
                            "-z",
                            sha,
                        ]),
                    )
                    .await?
            }
        };

        let tokens: Vec<&str> = output
            .split('\0')
            .filter(|token| !token.is_empty())
            .collect();
        let mut files = Vec::new();
        let mut index = 0;
        while index < tokens.len() {
            let code = tokens[index].chars().next().unwrap_or(' ');
            if code == 'R' || code == 'C' {
                let old_path = tokens.get(index + 1).copied().unwrap_or_default();
                let new_path = tokens.get(index + 2).copied().unwrap_or_default();
                index += 3;
                files.push(CommitFile {
                    path: new_path.to_string(),
                    old_path: Some(old_path.to_string()),
                    status: FileStatus::Renamed,
                    binary: false,
                    additions: None,
                    deletions: None,
                });
            } else {
                let path = tokens.get(index + 1).copied().unwrap_or_default();
                index += 2;
                let status = match code {
                    'A' => FileStatus::Added,
                    'D' => FileStatus::Deleted,
                    _ => FileStatus::Modified,
                };
                files.push(CommitFile {
                    path: path.to_string(),
                    old_path: None,
                    status,
                    binary: false,
                    additions: None,
                    deletions: None,
                });
            }
        }
        Ok(files)
    }

    async fn commit_shortstat(
        &self,
        repo: &RepoHandle,
        sha: &str,
        base: Option<&str>,
    ) -> Result<String, CoreError> {
        let spec = match base {
            Some(base) => GitSpec::new(["diff", "--shortstat", "-M", base, sha]),
            None => GitSpec::new(["show", "--root", "--shortstat", "--format=", sha]),
        };
        self.git.run(repo.path(), &spec).await
    }

    async fn commit_numstat(
        &self,
        repo: &RepoHandle,
        sha: &str,
        base: Option<&str>,
    ) -> Result<String, CoreError> {
        let spec = match base {
            Some(base) => GitSpec::new(["diff", "--numstat", "-M", base, sha]),
            None => GitSpec::new(["show", "--root", "--numstat", "--format=", sha]),
        };
        self.git.run(repo.path(), &spec).await
    }

    /// Working-tree status: staged, unstaged and untracked, rename-aware.
    pub async fn work_status(&self, repo: &RepoHandle) -> Result<WorkStatus, CoreError> {
        let head = self.try_has_head(repo).await?;
        let output = self
            .git
            .run(
                repo.path(),
                &GitSpec::new([
                    "status",
                    "--porcelain=v1",
                    "-z",
                    "-M",
                    "--untracked-files=all",
                ]),
            )
            .await?;

        let tokens: Vec<&str> = output
            .split('\0')
            .filter(|token| !token.is_empty())
            .collect();
        let mut files = Vec::new();
        let mut index = 0;
        while index < tokens.len() {
            let token = tokens[index];
            let code: String = token.chars().take(2).collect();
            let path = token.get(3..).unwrap_or("").to_string();
            let (first, second) = {
                let mut chars = code.chars();
                (chars.next().unwrap_or(' '), chars.next().unwrap_or(' '))
            };
            let mut old_path = None;
            if first == 'R' || first == 'C' {
                old_path = tokens.get(index + 1).map(|value| (*value).to_string());
                index += 1;
            }
            index += 1;

            let untracked = code == "??";
            files.push(WorkFile {
                path,
                old_path,
                staged: !untracked && first != ' ',
                unstaged: !untracked && second != ' ',
                untracked,
                code,
                binary: false,
                additions: None,
                deletions: None,
            });
        }

        // numstat is best-effort: a failure only means the counts stay unknown.
        let numstat = if head {
            GitSpec::new(["diff", "HEAD", "--numstat", "-M", "--"])
        } else {
            GitSpec::new(["diff", "--cached", "--numstat", "-M", "--"])
        };
        match self.git.run(repo.path(), &numstat).await {
            Ok(output) => {
                let stats = parse_numstat(&output);
                for file in &mut files {
                    if let Some(entry) = stats.get(&file.path) {
                        file.additions = entry.additions;
                        file.deletions = entry.deletions;
                        file.binary = entry.binary();
                    }
                }
            }
            Err(error) if error.is_cancelled() => return Err(error),
            Err(_) => {}
        }

        Ok(WorkStatus {
            has_head: head,
            files,
        })
    }

    /// True when HEAD points at a commit.
    pub async fn has_head(&self, repo: &RepoHandle) -> bool {
        self.try_has_head(repo).await.unwrap_or(false)
    }

    /// [`Core::has_head`], with cancellation kept distinct from "no HEAD".
    async fn try_has_head(&self, repo: &RepoHandle) -> Result<bool, CoreError> {
        match self
            .git
            .run(
                repo.path(),
                &GitSpec::new(["rev-parse", "--verify", "--quiet", "HEAD"]),
            )
            .await
        {
            Ok(_) => Ok(true),
            Err(error) if error.is_cancelled() => Err(error),
            Err(_) => Ok(false),
        }
    }

    /// First remote URL, preferring `origin`.
    pub async fn remote_url(&self, repo: &RepoHandle) -> Option<String> {
        let names = match self.git.run(repo.path(), &GitSpec::new(["remote"])).await {
            Ok(output) => output
                .split('\n')
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            Err(_) => return None,
        };
        let name = if names.iter().any(|name| name == "origin") {
            "origin".to_string()
        } else {
            names.first()?.clone()
        };
        match self
            .git
            .run(repo.path(), &GitSpec::new(["remote", "get-url"]).arg(name))
            .await
        {
            Ok(url) => {
                let url = url.trim().to_string();
                if url.is_empty() {
                    None
                } else {
                    Some(url)
                }
            }
            Err(_) => None,
        }
    }

    // ------------------------------------------------------------ blobs ---

    /// Full text of `rev:path`; distinguishes "absent" from "too large".
    pub async fn blob_at_rev(
        &self,
        repo: &RepoHandle,
        revision: &str,
        file: &str,
    ) -> Result<BlobText, CoreError> {
        repo.validate_file(file)?;
        let spec = GitSpec::new(["cat-file", "-s"]).arg(format!("{revision}:{file}"));
        let size = match self.git.run(repo.path(), &spec).await {
            Ok(output) => output.trim().to_string(),
            Err(error) if error.is_cancelled() => return Err(error),
            Err(_) => return Ok(BlobText::none()),
        };
        let Some(size) = parse_leading_u64(&size) else {
            // `parseInt` yielded NaN in the reference, which counts as too large.
            return Ok(BlobText {
                text: None,
                too_large: true,
            });
        };
        if size > CONTENT_CHAR_CAP as u64 {
            return Ok(BlobText {
                text: None,
                too_large: true,
            });
        }
        let spec = GitSpec::new(["cat-file", "-p"])
            .arg(format!("{revision}:{file}"))
            .max_buffer(CONTENT_CHAR_CAP + 1024);
        match self.git.run(repo.path(), &spec).await {
            Ok(text) => Ok(BlobText {
                text: Some(text),
                too_large: false,
            }),
            Err(error) if error.is_cancelled() => Err(error),
            Err(_) => Ok(BlobText::none()),
        }
    }

    /// Full text of a working-tree file.
    pub async fn work_file_text(
        &self,
        repo: &RepoHandle,
        file: &str,
    ) -> Result<BlobText, CoreError> {
        repo.validate_file(file)?;
        let full = repo.path().join(file);
        let metadata = match tokio::fs::metadata(&full).await {
            Ok(metadata) => metadata,
            Err(_) => return Ok(BlobText::none()),
        };
        let is_file = metadata.is_file();
        if !is_file || metadata.len() > CONTENT_CHAR_CAP as u64 {
            return Ok(BlobText {
                text: None,
                too_large: is_file,
            });
        }
        match tokio::fs::read(&full).await {
            Ok(bytes) => Ok(BlobText {
                text: Some(String::from_utf8_lossy(&bytes).into_owned()),
                too_large: false,
            }),
            Err(_) => Ok(BlobText::none()),
        }
    }

    // ------------------------------------------------------------ diffs ---

    /// Raw unified diff for one file in a commit.
    pub async fn file_diff(
        &self,
        repo: &RepoHandle,
        sha: &str,
        base: Option<&str>,
        file: &str,
    ) -> Result<String, CoreError> {
        let spec = match base {
            Some(base) => GitSpec::new(["diff", base, sha, "--"]).arg(file),
            None => GitSpec::new(["show", "--root", "--format=", "--patch", sha, "--"]).arg(file),
        }
        .max_buffer(DIFF_CHAR_CAP + 1024);
        self.git.run(repo.path(), &spec).await
    }

    /// Raw unified diff for one working-tree file, versus HEAD.
    ///
    /// A rename needs *both* paths in the pathspec: restricting to the new path
    /// leaves rename detection nothing to pair with.
    pub async fn work_diff_text(
        &self,
        repo: &RepoHandle,
        file: &str,
        untracked: bool,
        has_head: bool,
        old_path: Option<&str>,
    ) -> Result<String, CoreError> {
        if untracked {
            return self
                .git
                .run(
                    repo.path(),
                    &GitSpec::new(["diff", "--no-index", "--", "/dev/null"])
                        .arg(file)
                        .ok_codes([0, 1]),
                )
                .await;
        }
        let mut spec = GitSpec::new([
            "diff",
            if has_head { "HEAD" } else { "--cached" },
            "-M",
            "--",
        ]);
        if let Some(old_path) = old_path {
            spec = spec.arg(old_path);
        }
        self.git.run(repo.path(), &spec.arg(file)).await
    }

    /// Working-tree diff payload for one changed file.
    pub async fn work_diff(
        &self,
        repo: &RepoHandle,
        file: &str,
    ) -> Result<WorkFileDiff, CoreError> {
        repo.validate_file(file)?;
        let status = self.work_status(repo).await?;
        let meta = status
            .files
            .iter()
            .find(|entry| entry.path == file)
            .cloned()
            .ok_or_else(|| {
                CoreError::not_found(format!("file not among working tree changes: {file}"))
            })?;

        if meta.binary {
            return Ok(WorkFileDiff {
                file: file.to_string(),
                binary: true,
                too_large: false,
                bytes: 0,
                counts: None,
                hunks: Vec::new(),
            });
        }

        let raw = match self
            .work_diff_text(
                repo,
                file,
                meta.untracked,
                status.has_head,
                meta.old_path.as_deref(),
            )
            .await
        {
            Ok(raw) => raw,
            Err(error) if error.is_git() => String::new(),
            Err(error) => return Err(error),
        };

        let bytes = utf16_len(&raw);
        if bytes > DIFF_CHAR_CAP {
            return Ok(WorkFileDiff {
                file: file.to_string(),
                binary: false,
                too_large: true,
                bytes,
                counts: None,
                hunks: Vec::new(),
            });
        }

        let parsed = parse_git_diff(&raw);
        let diff = find_file_diff(&parsed, file);
        Ok(WorkFileDiff {
            file: file.to_string(),
            binary: diff.map(|entry| entry.binary).unwrap_or(false),
            too_large: false,
            bytes,
            // The reference reports zero counts (not null) when the patch parsed
            // to no file section; only the too-large path is null.
            counts: Some(
                diff.map(|entry| count_changes(&entry.hunks))
                    .unwrap_or(ChangeCounts {
                        additions: 0,
                        deletions: 0,
                    }),
            ),
            hunks: diff
                .map(|entry| with_rows(&entry.hunks))
                .unwrap_or_default(),
        })
    }

    /// Working-tree file text with the old side from HEAD.
    pub async fn work_file(
        &self,
        repo: &RepoHandle,
        file: &str,
    ) -> Result<WorkFileText, CoreError> {
        repo.validate_file(file)?;
        let status = self.work_status(repo).await?;
        let meta = status
            .files
            .iter()
            .find(|entry| entry.path == file)
            .cloned()
            .ok_or_else(|| {
                CoreError::not_found(format!("file not among working tree changes: {file}"))
            })?;

        let old = if !status.has_head || meta.untracked {
            BlobText::none()
        } else {
            let path = meta.old_path.as_deref().unwrap_or(file);
            self.blob_at_rev(repo, "HEAD", path).await?
        };
        let new = if !meta.untracked && meta.code.chars().nth(1) != Some('D') {
            self.work_file_text(repo, file).await?
        } else {
            BlobText::none()
        };

        Ok(WorkFileText {
            file: file.to_string(),
            old: old.text,
            new: new.text,
            too_large: old.too_large || new.too_large,
        })
    }

    /// Commit diff payload for one file.
    pub async fn commit_diff(
        &self,
        repo: &RepoHandle,
        sha: &str,
        file: &str,
    ) -> Result<CommitFileDiff, CoreError> {
        validate_revision(sha)?;
        repo.validate_file(file)?;
        let detail = self.commit_detail(repo, sha).await?;
        let meta = detail
            .files
            .iter()
            .find(|entry| entry.path == file)
            .cloned()
            .ok_or_else(|| CoreError::not_found(format!("file not in commit: {file}")))?;

        let raw = match self
            .file_diff(repo, &detail.sha, detail.diff_base.as_deref(), file)
            .await
        {
            Ok(raw) => raw,
            Err(error) if error.is_git() => String::new(),
            Err(error) => return Err(error),
        };
        let bytes = utf16_len(&raw);
        let base = detail.diff_base.clone();

        if bytes > DIFF_CHAR_CAP {
            return Ok(CommitFileDiff {
                file: file.to_string(),
                sha: detail.sha.clone(),
                base,
                status: meta.status,
                binary: meta.binary,
                too_large: true,
                bytes,
                counts: None,
                hunks: Vec::new(),
            });
        }

        let parsed = parse_git_diff(&raw);
        let diff = find_file_diff(&parsed, file);
        Ok(CommitFileDiff {
            file: file.to_string(),
            sha: detail.sha.clone(),
            base,
            status: meta.status,
            binary: meta.binary || diff.map(|entry| entry.binary).unwrap_or(false),
            too_large: false,
            bytes,
            counts: Some(
                diff.map(|entry| count_changes(&entry.hunks))
                    .unwrap_or(ChangeCounts {
                        additions: 0,
                        deletions: 0,
                    }),
            ),
            hunks: diff
                .map(|entry| with_rows(&entry.hunks))
                .unwrap_or_default(),
        })
    }

    /// Commit file text for both sides of the diff.
    pub async fn commit_file(
        &self,
        repo: &RepoHandle,
        sha: &str,
        file: &str,
    ) -> Result<CommitFileText, CoreError> {
        validate_revision(sha)?;
        repo.validate_file(file)?;
        let detail = self.commit_detail(repo, sha).await?;
        let meta = detail
            .files
            .iter()
            .find(|entry| entry.path == file)
            .cloned()
            .ok_or_else(|| CoreError::not_found(format!("file not in commit: {file}")))?;

        let old = match (detail.diff_base.as_deref(), meta.status) {
            (Some(base), status) if status != FileStatus::Added => {
                let path = meta.old_path.as_deref().unwrap_or(file);
                self.blob_at_rev(repo, base, path).await?
            }
            _ => BlobText::none(),
        };
        let new = if meta.status == FileStatus::Deleted {
            BlobText::none()
        } else {
            self.blob_at_rev(repo, &detail.sha, file).await?
        };

        Ok(CommitFileText {
            file: file.to_string(),
            old: old.text,
            new: new.text,
            too_large: old.too_large || new.too_large,
        })
    }

    // ------------------------------------------------------- write ops ---

    /// Switch to a branch, creating a local branch for a remote-tracking ref
    /// when needed. Refuses on a dirty working tree.
    pub async fn checkout(
        &self,
        repo: &RepoHandle,
        branch: &str,
    ) -> Result<CheckoutResult, CoreError> {
        validate_branch(branch)?;
        let all = self.branches(repo).await?;
        let selected = all
            .iter()
            .find(|entry| entry.name == branch)
            .cloned()
            .ok_or_else(|| CoreError::git(format!("not a branch: {branch}"), -1))?;

        let mut local_name = selected.name.clone();
        let mut existing_local = if selected.remote {
            None
        } else {
            Some(selected.clone())
        };
        if selected.remote {
            let position = selected.name.find('/');
            local_name = match position {
                Some(0) | None => selected.name.clone(),
                Some(index) => selected.name[index + 1..].to_string(),
            };
            existing_local = all
                .iter()
                .find(|entry| !entry.remote && entry.name == local_name)
                .cloned();
        }

        if existing_local.as_ref().is_some_and(|entry| entry.current) {
            return Ok(CheckoutResult {
                branch: local_name,
                created: false,
            });
        }

        let status = self
            .git
            .run(
                repo.path(),
                &GitSpec::new(["status", "--porcelain=v1", "-z", "--untracked-files=all"]),
            )
            .await?;
        if !status.is_empty() {
            return Err(CoreError::DirtyWorktree);
        }

        if selected.remote && existing_local.is_none() {
            let position = selected.name.find('/');
            let remote_name = match position {
                Some(0) | None => String::new(),
                Some(index) => selected.name[..index].to_string(),
            };
            let mut has_remote_config = false;
            if !remote_name.is_empty() {
                has_remote_config = self
                    .git
                    .run(
                        repo.path(),
                        &GitSpec::new(["config", "--get"]).arg(format!("remote.{remote_name}.url")),
                    )
                    .await
                    .is_ok();
            }
            let tracking = if has_remote_config {
                "--track"
            } else {
                "--no-track"
            };
            self.git
                .run(
                    repo.path(),
                    &GitSpec::new(["checkout", "--quiet", tracking, "-b"])
                        .arg(&local_name)
                        .arg(&selected.name),
                )
                .await?;
            return Ok(CheckoutResult {
                branch: local_name,
                created: true,
            });
        }

        self.git
            .run(
                repo.path(),
                &GitSpec::new(["checkout", "--quiet"]).arg(&local_name),
            )
            .await?;
        Ok(CheckoutResult {
            branch: local_name,
            created: false,
        })
    }

    /// Pull one branch.
    ///
    /// A checked-out branch merges through its worktree; any other branch is
    /// updated ref-only and git itself rejects a non-fast-forward update.
    pub async fn pull(&self, repo: &RepoHandle, branch: &str) -> Result<(), CoreError> {
        validate_branch(branch)?;
        let selected = self
            .branches(repo)
            .await?
            .into_iter()
            .find(|entry| entry.name == branch && !entry.remote)
            .ok_or_else(|| CoreError::git(format!("not a local branch: {branch}"), -1))?;

        if selected.current {
            self.git
                .run(repo.path(), &GitSpec::new(["pull"]).timeout(REMOTE_TIMEOUT))
                .await?;
            return Ok(());
        }

        let no_upstream =
            || CoreError::git(format!("no upstream configured for branch: {branch}"), -1);
        let remote = self
            .git
            .run(
                repo.path(),
                &GitSpec::new(["config", "--get"]).arg(format!("branch.{branch}.remote")),
            )
            .await
            .map_err(|_| no_upstream())?;
        let upstream = self
            .git
            .run(
                repo.path(),
                &GitSpec::new(["config", "--get"]).arg(format!("branch.{branch}.merge")),
            )
            .await
            .map_err(|_| no_upstream())?;
        let remote = remote.trim().to_string();
        let upstream = upstream.trim().to_string();
        if remote.is_empty() || !upstream.starts_with("refs/heads/") {
            return Err(no_upstream());
        }

        self.git
            .run(
                repo.path(),
                &GitSpec::new(["fetch", "--"])
                    .arg(&remote)
                    .arg(format!("{upstream}:refs/heads/{branch}"))
                    .timeout(REMOTE_TIMEOUT),
            )
            .await?;
        Ok(())
    }

    /// Stage an untracked file or a fully untracked directory.
    pub async fn add_untracked(&self, repo: &RepoHandle, file: &str) -> Result<(), CoreError> {
        repo.validate_file(file)?;
        let status = self.work_status(repo).await?;
        let exact = status.files.iter().find(|entry| entry.path == file);
        let prefix = format!("{file}/");
        let descendants: Vec<&WorkFile> = if exact.is_some() {
            Vec::new()
        } else {
            status
                .files
                .iter()
                .filter(|entry| entry.path.starts_with(&prefix))
                .collect()
        };

        if let Some(entry) = exact {
            if !entry.untracked {
                return Err(CoreError::bad_request(format!(
                    "not an untracked file: {file}"
                )));
            }
        }
        if exact.is_none() && descendants.is_empty() {
            return Err(CoreError::not_found(format!(
                "path not among working tree changes: {file}"
            )));
        }
        if descendants.iter().any(|entry| !entry.untracked) {
            return Err(CoreError::bad_request(format!(
                "directory contains tracked changes; add untracked files individually: {file}"
            )));
        }

        self.git
            .run(repo.path(), &GitSpec::new(["add", "--"]).arg(file))
            .await?;
        Ok(())
    }

    /// Unstage newly added paths, leaving the working-tree files in place.
    pub async fn unstage_added(&self, repo: &RepoHandle, file: &str) -> Result<(), CoreError> {
        repo.validate_file(file)?;
        let status = self.work_status(repo).await?;
        let exact = status.files.iter().find(|entry| entry.path == file);
        let prefix = format!("{file}/");
        let descendants: Vec<&WorkFile> = if exact.is_some() {
            Vec::new()
        } else {
            status
                .files
                .iter()
                .filter(|entry| entry.path.starts_with(&prefix))
                .collect()
        };
        let newly_added = |entry: &WorkFile| entry.code.starts_with('A');

        if let Some(entry) = exact {
            if !newly_added(entry) {
                return Err(CoreError::bad_request(format!(
                    "not a newly added file: {file}"
                )));
            }
        }
        if exact.is_none() && descendants.is_empty() {
            return Err(CoreError::not_found(format!(
                "path not among working tree changes: {file}"
            )));
        }
        if descendants.iter().any(|entry| !newly_added(entry)) {
            return Err(CoreError::bad_request(format!(
                "directory contains changes that are not newly added: {file}"
            )));
        }

        self.git
            .run(
                repo.path(),
                &GitSpec::new(["rm", "--cached", "-r", "-q", "-f", "--"]).arg(file),
            )
            .await?;
        Ok(())
    }

    /// Delete an untracked file from disk.
    pub async fn remove_untracked(&self, repo: &RepoHandle, file: &str) -> Result<(), CoreError> {
        repo.validate_file(file)?;
        let status = self.work_status(repo).await?;
        let meta = status
            .files
            .iter()
            .find(|entry| entry.path == file)
            .ok_or_else(|| {
                CoreError::not_found(format!("file not among working tree changes: {file}"))
            })?;
        if !meta.untracked {
            return Err(CoreError::bad_request(format!(
                "not an untracked file: {file}"
            )));
        }
        self.git
            .run(repo.path(), &GitSpec::new(["clean", "-f", "--"]).arg(file))
            .await?;
        Ok(())
    }

    /// Commit tracked modifications together with anything already staged.
    pub async fn commit_tracked(&self, repo: &RepoHandle, message: &str) -> Result<(), CoreError> {
        let message = validate_message(message)?;
        let status = self.work_status(repo).await?;
        if !status.files.iter().any(|entry| !entry.untracked) {
            return Err(CoreError::bad_request("no tracked changes to commit"));
        }
        self.git
            .run(
                repo.path(),
                &GitSpec::new(["commit", "-a", "-m"]).arg(message).arg("--"),
            )
            .await?;
        Ok(())
    }
}

/// Describe a failed git call for the API layer (kept public for reuse).
pub fn describe_git_failure(stderr: &str, fallback: &str) -> String {
    describe_failure(stderr, fallback)
}

/// Truncate a diff for logging without splitting a character.
pub fn truncate_preview(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use async_trait::async_trait;

    use super::*;
    use crate::git::StreamOutcome;

    /// One canned response: either consumed once or replayable.
    enum Canned {
        Once(Result<String, CoreError>),
        Repeat(String),
    }

    /// Scripted git backend: records calls and replays canned responses.
    #[derive(Default)]
    struct FakeGit {
        responses: Mutex<VecDeque<(String, Canned)>>,
        stream_lines: Mutex<Vec<String>>,
        calls: Mutex<Vec<Vec<String>>>,
    }

    impl FakeGit {
        fn expect(&self, args: &[&str], response: Result<String, CoreError>) {
            self.responses
                .lock()
                .expect("lock")
                .push_back((args.join("\u{1f}"), Canned::Once(response)));
        }

        /// A response that can be replayed by every call to the same command.
        fn expect_repeat(&self, args: &[&str], response: &str) {
            self.responses
                .lock()
                .expect("lock")
                .push_back((args.join("\u{1f}"), Canned::Repeat(response.to_string())));
        }

        fn stream<S: AsRef<str>>(&self, lines: &[S]) {
            let mut buffer = self.stream_lines.lock().expect("lock");
            for line in lines {
                buffer.push(line.as_ref().to_string());
            }
        }
    }

    #[async_trait]
    impl GitCli for FakeGit {
        async fn run(&self, _repo: &std::path::Path, spec: &GitSpec) -> Result<String, CoreError> {
            self.calls.lock().expect("lock").push(spec.args.clone());
            let key = spec.args.join("\u{1f}");
            let mut responses = self.responses.lock().expect("lock");
            if let Some(position) = responses.iter().position(|(expected, _)| *expected == key) {
                return match &responses[position].1 {
                    Canned::Repeat(text) => Ok(text.clone()),
                    Canned::Once(_) => match responses.remove(position).expect("entry").1 {
                        Canned::Once(response) => response,
                        Canned::Repeat(_) => unreachable!("checked above"),
                    },
                };
            }
            Err(CoreError::git(format!("unexpected call: {key}"), -1))
        }

        async fn stream(
            &self,
            _repo: &std::path::Path,
            spec: &GitSpec,
            on_line: &mut (dyn for<'a> FnMut(&'a str) -> StreamControl + Send),
        ) -> Result<StreamOutcome, CoreError> {
            self.calls.lock().expect("lock").push(spec.args.clone());
            let lines = self.stream_lines.lock().expect("lock").clone();
            for line in lines {
                if on_line(&line) == StreamControl::Stop {
                    return Ok(StreamOutcome {
                        code: 0,
                        stopped: true,
                    });
                }
            }
            Ok(StreamOutcome {
                code: 0,
                stopped: false,
            })
        }
    }

    fn log_line(sha: &str, subject: &str) -> String {
        format!("{sha}\x1f{sha}\x1fGolden Author\x1fauthor@example.com\x1f2023-11-14T22:13:20+00:00\x1f\x1f{subject}")
    }

    #[test]
    fn parse_commit_counts_parents_and_drops_matching_source_branch() {
        let line = "aaaa\x1faaaa\x1fA\x1fa@example.com\x1f2023-11-14T22:13:20+00:00\x1fp1 p2\x1fsubject\x1frefs/heads/main";
        let commit = parse_commit(line, Some("refs/heads/main"));
        assert_eq!(commit.parents, 2);
        assert_eq!(commit.subject, "subject");
        assert_eq!(commit.source_branch, None);

        let other = parse_commit(line, Some("HEAD"));
        assert_eq!(other.source_branch.as_deref(), Some("refs/heads/main"));
    }

    #[test]
    fn parse_commit_tolerates_missing_fields() {
        let commit = parse_commit("abc", None);
        assert_eq!(commit.sha, "abc");
        assert_eq!(commit.parents, 0);
        assert_eq!(commit.subject, "");
        assert_eq!(commit.source_branch, None);
    }

    #[test]
    fn commit_matching_is_case_insensitive_across_all_fields() {
        let commit = parse_commit(&log_line("abc123", "Fix the thing"), None);
        assert!(commit_matches(&commit, "fix the thing"));
        assert!(commit_matches(&commit, "golden author"));
        assert!(commit_matches(&commit, "author@example.com"));
        assert!(commit_matches(&commit, "abc123"));
        assert!(!commit_matches(&commit, "unrelated"));
    }

    #[test]
    fn message_validation_trims_and_rejects_blank() {
        assert_eq!(validate_message("  hello  ").expect("ok"), "hello");
        assert_eq!(
            validate_message("   ").expect_err("blank").api_message(),
            "commit message must not be empty"
        );
        assert_eq!(
            validate_message(&"m".repeat(MAX_MESSAGE_LEN + 1))
                .expect_err("too long")
                .api_message(),
            "invalid commit message"
        );
        assert!(validate_message(&"m".repeat(MAX_MESSAGE_LEN)).is_ok());
    }

    #[test]
    fn branch_and_query_validation_match_the_reference_limits() {
        assert!(validate_branch("main").is_ok());
        assert_eq!(
            validate_branch("").expect_err("empty").api_message(),
            "invalid branch"
        );
        assert!(validate_branch(&"b".repeat(MAX_BRANCH_LEN)).is_ok());
        assert!(validate_branch(&"b".repeat(MAX_BRANCH_LEN + 1)).is_err());
        assert!(validate_query(&"q".repeat(MAX_QUERY_LEN)).is_ok());
        assert_eq!(
            validate_query(&"q".repeat(MAX_QUERY_LEN + 1))
                .expect_err("long")
                .api_message(),
            "invalid search query"
        );
    }

    #[test]
    fn numstat_parsing_handles_binary_and_renames() {
        let stats = parse_numstat("1\t2\ta.txt\n-\t-\tblob.bin\n0\t0\told name => new name");
        assert_eq!(stats["a.txt"].additions, Some(1));
        assert_eq!(stats["a.txt"].deletions, Some(2));
        assert!(!stats["a.txt"].binary());
        assert!(stats["blob.bin"].binary());
        assert!(stats.contains_key("new name"));
    }

    #[test]
    fn shortstat_regex_accepts_every_variant() {
        let captures = SHORTSTAT_RE
            .captures(" 1 file changed, 2 insertions(+)")
            .expect("match");
        assert_eq!(captures.get(1).expect("files").as_str(), "1");
        assert_eq!(captures.get(2).expect("adds").as_str(), "2");
        assert!(captures.get(3).is_none());

        let captures = SHORTSTAT_RE
            .captures(" 3 files changed, 4 deletions(-)")
            .expect("match");
        assert!(captures.get(2).is_none());
        assert_eq!(captures.get(3).expect("dels").as_str(), "4");
    }

    async fn core_with(fake: Arc<FakeGit>) -> Core {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("fixture-root");
        std::fs::create_dir_all(root.join("demo").join(".git")).expect("mkdir");
        // Keep the tempdir alive for the duration of the test process.
        std::mem::forget(dir);
        Core::with_git(root, fake).await.expect("core")
    }

    #[tokio::test]
    async fn log_uses_one_extra_entry_to_detect_more_pages() {
        let fake = Arc::new(FakeGit::default());
        let lines: Vec<String> = (0..101)
            .map(|index| log_line(&format!("{index:040x}"), &format!("commit {index}")))
            .collect();
        fake.expect(
            &["log", "HEAD", LOG_FORMAT, "-n", "101", "--skip", "0"],
            Ok(format!("{}\n", lines.join("\n"))),
        );
        let core = core_with(fake).await;
        let page = core
            .log(&RepoHandle::new("demo", "/tmp/demo"), "HEAD", 0, "")
            .await
            .expect("log");
        assert_eq!(page.commits.len(), LOG_PAGE);
        assert!(page.has_more);
    }

    #[tokio::test]
    async fn log_search_skips_before_collecting_and_reports_more() {
        let fake = Arc::new(FakeGit::default());
        let mut lines = Vec::new();
        for index in 0..102 {
            lines.push(log_line(&format!("{index:040x}"), "golden history"));
        }
        fake.stream(&lines);
        let core = core_with(fake).await;
        let page = core
            .log(&RepoHandle::new("demo", "/tmp/demo"), "main", 0, "golden")
            .await
            .expect("search");
        assert_eq!(page.commits.len(), LOG_PAGE);
        assert!(page.has_more);

        let fake = Arc::new(FakeGit::default());
        let lines: Vec<String> = (0..5)
            .map(|index| log_line(&format!("{index:040x}"), "golden history"))
            .collect();
        fake.stream(&lines);
        let core = core_with(fake).await;
        let page = core
            .log(&RepoHandle::new("demo", "/tmp/demo"), "main", 2, "GOLDEN")
            .await
            .expect("search");
        assert_eq!(page.commits.len(), 3);
        assert!(!page.has_more);
    }

    #[tokio::test]
    async fn search_ignores_non_matching_commits_and_drops_matching_source_branch() {
        let fake = Arc::new(FakeGit::default());
        let matching = format!("{}\x1frefs/heads/main", log_line("abc123", "golden one"));
        let other = log_line("def456", "unrelated");
        fake.stream(&[matching, other]);
        let core = core_with(fake).await;
        let page = core
            .log(
                &RepoHandle::new("demo", "/tmp/demo"),
                "refs/heads/main",
                0,
                "golden one",
            )
            .await
            .expect("search");
        assert_eq!(page.commits.len(), 1);
        assert_eq!(page.commits[0].source_branch, None);
    }

    #[tokio::test]
    async fn commit_with_only_untracked_changes_is_rejected() {
        let fake = Arc::new(FakeGit::default());
        fake.expect(
            &["rev-parse", "--verify", "--quiet", "HEAD"],
            Ok("abc\n".to_string()),
        );
        fake.expect(
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "-M",
                "--untracked-files=all",
            ],
            Ok("?? loose.txt\u{0}".to_string()),
        );
        fake.expect(
            &["diff", "HEAD", "--numstat", "-M", "--"],
            Ok(String::new()),
        );
        let core = core_with(fake).await;
        let error = core
            .commit_tracked(&RepoHandle::new("demo", "/tmp/demo"), "nope")
            .await
            .expect_err("must reject");
        assert_eq!(error.api_message(), "no tracked changes to commit");
    }

    #[tokio::test]
    async fn adding_a_tracked_or_mixed_path_is_rejected_before_git_runs() {
        let fake = Arc::new(FakeGit::default());
        fake.expect(
            &["rev-parse", "--verify", "--quiet", "HEAD"],
            Ok("abc\n".to_string()),
        );
        fake.expect(
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "-M",
                "--untracked-files=all",
            ],
            Ok("M  tracked.txt\u{0}?? mixed/one.txt\u{0}M  mixed/tracked.txt\u{0}".to_string()),
        );
        fake.expect(
            &["diff", "HEAD", "--numstat", "-M", "--"],
            Ok(String::new()),
        );
        // Every call re-reads the status, so the same answers must replay.
        fake.expect_repeat(&["rev-parse", "--verify", "--quiet", "HEAD"], "abc\n");
        fake.expect_repeat(
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "-M",
                "--untracked-files=all",
            ],
            "M  tracked.txt\u{0}?? mixed/one.txt\u{0}M  mixed/tracked.txt\u{0}",
        );
        fake.expect_repeat(&["diff", "HEAD", "--numstat", "-M", "--"], "");
        let core = core_with(fake).await;
        let repo = RepoHandle::new("demo", "/tmp/demo");

        let tracked = core
            .add_untracked(&repo, "tracked.txt")
            .await
            .expect_err("tracked");
        assert_eq!(tracked.api_message(), "not an untracked file: tracked.txt");

        let mixed = core.add_untracked(&repo, "mixed").await.expect_err("mixed");
        assert_eq!(
            mixed.api_message(),
            "directory contains tracked changes; add untracked files individually: mixed"
        );

        let absent = core
            .add_untracked(&repo, "absent.txt")
            .await
            .expect_err("absent");
        assert_eq!(absent.status(), 404);
    }

    #[tokio::test]
    async fn unstage_added_requires_newly_added_paths() {
        let fake = Arc::new(FakeGit::default());
        fake.expect(
            &["rev-parse", "--verify", "--quiet", "HEAD"],
            Ok("abc\n".to_string()),
        );
        fake.expect(
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "-M",
                "--untracked-files=all",
            ],
            Ok("D  gone.txt\u{0}?? loose.txt\u{0}".to_string()),
        );
        fake.expect(
            &["diff", "HEAD", "--numstat", "-M", "--"],
            Ok(String::new()),
        );
        fake.expect_repeat(&["rev-parse", "--verify", "--quiet", "HEAD"], "abc\n");
        fake.expect_repeat(
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "-M",
                "--untracked-files=all",
            ],
            "D  gone.txt\u{0}?? loose.txt\u{0}",
        );
        fake.expect_repeat(&["diff", "HEAD", "--numstat", "-M", "--"], "");
        let core = core_with(fake).await;
        let repo = RepoHandle::new("demo", "/tmp/demo");
        let error = core
            .unstage_added(&repo, "gone.txt")
            .await
            .expect_err("reject");
        assert_eq!(error.api_message(), "not a newly added file: gone.txt");
        // An untracked file exists but was never added to the index.
        let untracked = core
            .unstage_added(&repo, "loose.txt")
            .await
            .expect_err("reject");
        assert_eq!(untracked.api_message(), "not a newly added file: loose.txt");
        let missing = core
            .unstage_added(&repo, "absent.txt")
            .await
            .expect_err("reject");
        assert_eq!(missing.status(), 404);
    }

    #[tokio::test]
    async fn membership_is_required_before_any_operation() {
        let fake = Arc::new(FakeGit::default());
        let core = core_with(fake).await;
        let error = core.repo("nope").await.expect_err("unknown repo");
        assert_eq!(error.status(), 404);
        assert_eq!(error.api_message(), "unknown repo: nope");
    }
}
