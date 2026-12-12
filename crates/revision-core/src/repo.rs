//! Repository discovery and the handle every operation is scoped to.
//!
//! A [`RepoHandle`] can only be produced by [`RepoRegistry`], which means a
//! write operation can never be pointed at a directory outside the served root.
//! The handle also owns the "is this a safe repo-relative path" check, so path
//! validation and membership validation cannot drift apart.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::error::CoreError;
use crate::git::{describe_failure, GitCli, GitSpec, SystemGit};
use crate::model::{LastCommit, RepoInfo};
use crate::utf16_len;

/// Maximum number of repositories returned by one scan.
pub const REPO_CAP: usize = 100;
/// How long a listing stays usable before it is rescanned.
pub const CACHE_TTL: Duration = Duration::from_secs(3);
/// Longest accepted repo-relative path.
pub const MAX_FILE_PATH_LEN: usize = 4096;

/// A repository proven to live under the registry root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoHandle {
    id: String,
    path: PathBuf,
}

impl RepoHandle {
    pub(crate) fn new(id: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self {
            id: id.into(),
            path: path.into(),
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Validate a repo-relative path exactly like the reference does before it
    /// becomes a git pathspec.
    pub fn validate_file(&self, file: &str) -> Result<(), CoreError> {
        if file.is_empty() || utf16_len(file) > MAX_FILE_PATH_LEN {
            return Err(CoreError::bad_request("invalid file path"));
        }
        if file.contains('\0') || Path::new(file).is_absolute() {
            return Err(CoreError::bad_request("invalid file path"));
        }
        let normalized = posix_normalize(&file.replace('\\', "/"));
        if normalized.split('/').any(|segment| segment == "..") {
            return Err(CoreError::bad_request("invalid file path"));
        }
        Ok(())
    }
}

/// Validate a revision the API is willing to hand to git.
pub fn validate_revision(revision: &str) -> Result<(), CoreError> {
    let acceptable =
        (4..=64).contains(&revision.len()) && revision.bytes().all(|byte| byte.is_ascii_hexdigit());
    if acceptable {
        Ok(())
    } else {
        Err(CoreError::bad_request(format!(
            "invalid revision: {revision}"
        )))
    }
}

/// Resolve `.`/`..`/duplicate separators the way `path.posix.normalize` does.
fn posix_normalize(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => match stack.last() {
                Some(last) if *last != ".." => {
                    stack.pop();
                }
                Some(_) => {}
                None => {
                    if !absolute {
                        stack.push("..");
                    }
                }
            },
            other => stack.push(other),
        }
    }
    let mut normalized = String::new();
    if absolute {
        normalized.push('/');
    }
    normalized.push_str(&stack.join("/"));
    if normalized.is_empty() {
        ".".to_string()
    } else {
        normalized
    }
}

struct ScanCache {
    at: Instant,
    repos: Arc<Vec<RepoInfo>>,
}

/// Discovers repositories under one root and resolves ids to handles.
#[derive(Clone)]
pub struct RepoRegistry {
    root: PathBuf,
    name: String,
    git: Arc<dyn GitCli>,
    cache: Arc<Mutex<Option<ScanCache>>>,
}

impl RepoRegistry {
    /// Build a registry for `root`, the way serving a root does: the path must
    /// exist (`stat`) and be a directory, otherwise there is nothing to serve.
    pub async fn new(root: impl Into<PathBuf>, git: Arc<dyn GitCli>) -> Result<Self, CoreError> {
        let root = Self::resolve_root(root.into())?;
        let metadata = tokio::fs::metadata(&root)
            .await
            .map_err(|error| CoreError::io("stat", &root, error))?;
        if !metadata.is_dir() {
            return Err(CoreError::not_a_directory(&root));
        }
        Ok(Self::at(root, git))
    }

    /// Build a registry that only lists repositories.
    ///
    /// The reference's `listRepos(root)` has no "root must be a directory"
    /// precondition: it calls `fs.readdir` and lets the scan itself report
    /// `ENOENT` / `ENOTDIR` / `EACCES`. Mirroring that split keeps the scan's
    /// own error (with `scandir` and the path) instead of an earlier `stat`.
    pub fn for_listing(root: impl Into<PathBuf>, git: Arc<dyn GitCli>) -> Result<Self, CoreError> {
        let root = Self::resolve_root(root.into())?;
        Ok(Self::at(root, git))
    }

    /// Absolute form of a root the caller handed in.
    fn resolve_root(root: PathBuf) -> Result<PathBuf, CoreError> {
        std::path::absolute(&root).map_err(|error| CoreError::io("realpath", &root, error))
    }

    fn at(root: PathBuf, git: Arc<dyn GitCli>) -> Self {
        let name = root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "/".to_string());
        Self {
            root,
            name,
            git,
            cache: Arc::new(Mutex::new(None)),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// A registry over the same root backed by a different git backend.
    ///
    /// Rebuilding (rather than mutating) is what keeps a server-wide
    /// cancellation token honest: the registry never keeps a reference to the
    /// undecorated backend, so no scan or metadata probe can escape it. The
    /// listing cache is dropped because entries were produced by the old
    /// backend.
    pub fn rewrapped(&self, git: Arc<dyn GitCli>) -> Self {
        Self {
            root: self.root.clone(),
            name: self.name.clone(),
            git,
            cache: Arc::new(Mutex::new(None)),
        }
    }

    fn cached(&self) -> Option<Arc<Vec<RepoInfo>>> {
        let guard = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .as_ref()
            .filter(|cache| cache.at.elapsed() < CACHE_TTL)
            .map(|cache| cache.repos.clone())
    }

    fn store(&self, repos: Arc<Vec<RepoInfo>>) {
        let mut guard = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(ScanCache {
            at: Instant::now(),
            repos,
        });
    }

    /// Cached listing; rescans at most once per [`CACHE_TTL`].
    pub async fn list(&self) -> Result<Arc<Vec<RepoInfo>>, CoreError> {
        if let Some(repos) = self.cached() {
            return Ok(repos);
        }
        let repos = Arc::new(self.scan().await?);
        self.store(repos.clone());
        Ok(repos)
    }

    /// Uncached listing, used by the endpoint that must be accurate.
    pub async fn scan(&self) -> Result<Vec<RepoInfo>, CoreError> {
        let mut found = Vec::new();
        let mut seen: HashMap<String, u32> = HashMap::new();

        if is_git_repo(&self.root).await {
            let name = self.name.clone();
            self.push(&mut found, &mut seen, self.root.clone(), name)
                .await?;
        }

        if found.len() < REPO_CAP {
            let mut entries = tokio::fs::read_dir(&self.root)
                .await
                .map_err(|error| CoreError::io("scandir", &self.root, error))?;
            let mut directories = Vec::new();
            while let Some(entry) = entries
                .next_entry()
                .await
                .map_err(|error| CoreError::io("scandir", &self.root, error))?
            {
                let file_type = entry
                    .file_type()
                    .await
                    .map_err(|error| CoreError::io("scandir", &self.root, error))?;
                if file_type.is_dir() {
                    directories.push(entry.file_name().to_string_lossy().into_owned());
                }
            }
            directories.sort();

            for name in directories {
                if found.len() >= REPO_CAP {
                    break;
                }
                let full = self.root.join(&name);
                if !is_git_repo(&full).await {
                    continue;
                }
                self.push(&mut found, &mut seen, full, name).await?;
            }
        }

        Ok(found)
    }

    /// Resolve an id from the (cached) listing into a handle.
    pub async fn resolve(&self, id: &str) -> Result<RepoHandle, CoreError> {
        let repos = self.list().await?;
        repos
            .iter()
            .find(|repo| repo.id == id)
            .map(|repo| RepoHandle::new(repo.id.clone(), PathBuf::from(&repo.path)))
            .ok_or_else(|| CoreError::not_found(format!("unknown repo: {id}")))
    }

    async fn push(
        &self,
        found: &mut Vec<RepoInfo>,
        seen: &mut HashMap<String, u32>,
        path: PathBuf,
        name: String,
    ) -> Result<(), CoreError> {
        let id = match seen.get_mut(&name) {
            Some(count) => {
                *count += 1;
                format!("{name}-{count}")
            }
            None => {
                seen.insert(name.clone(), 1);
                name.clone()
            }
        };
        let (branch, last_commit) = self.repo_meta(&path).await?;
        found.push(RepoInfo {
            id,
            name,
            path: path.to_string_lossy().into_owned(),
            branch,
            last_commit,
        });
        Ok(())
    }

    /// Branch + last commit; metadata is decorative, so failures degrade to
    /// nulls — except cancellation, which must not look like "no metadata".
    async fn repo_meta(
        &self,
        dir: &Path,
    ) -> Result<(Option<String>, Option<LastCommit>), CoreError> {
        let branch = match self
            .git
            .run(dir, &GitSpec::new(["rev-parse", "--abbrev-ref", "HEAD"]))
            .await
        {
            Ok(output) => {
                let name = output.trim().to_string();
                // A detached HEAD reports the literal name "HEAD".
                if name.is_empty() || name == "HEAD" {
                    None
                } else {
                    Some(name)
                }
            }
            Err(error) if error.is_cancelled() => return Err(error),
            Err(_) => return Ok((None, None)),
        };

        let last_commit = match self
            .git
            .run(
                dir,
                &GitSpec::new(["log", "-1", "--pretty=format:%H%x1f%an%x1f%aI%x1f%s"]),
            )
            .await
        {
            Ok(output) if !output.trim().is_empty() => {
                let mut parts = output.split('\x1f');
                let sha = parts.next().unwrap_or_default();
                let author = parts.next().unwrap_or_default();
                let date = parts.next().unwrap_or_default();
                let subject = parts.next().unwrap_or_default();
                Some(LastCommit {
                    sha: sha.to_string(),
                    subject: subject.to_string(),
                    author: author.to_string(),
                    date: date.to_string(),
                })
            }
            Ok(_) => None,
            Err(error) if error.is_cancelled() => return Err(error),
            Err(_) => None,
        };
        Ok((branch, last_commit))
    }
}

/// Discover repositories under `root` with the reference's `listRepos`
/// semantics: no root precondition, discovery failures surface as the scan's
/// own `scandir` error.
///
/// No handle is produced here, so this cannot be used to reach a repository
/// outside a served root: operations still need a [`RepoHandle`] from a
/// registry.
pub async fn list_repos_at(root: impl Into<PathBuf>) -> Result<Vec<RepoInfo>, CoreError> {
    let registry = RepoRegistry::for_listing(root, Arc::new(SystemGit::new()))?;
    registry.scan().await
}

/// A repository is anything with a `.git` entry: a directory for a normal
/// checkout, a file for a worktree or submodule.
async fn is_git_repo(dir: &Path) -> bool {
    match tokio::fs::metadata(dir.join(".git")).await {
        Ok(metadata) => metadata.is_dir() || metadata.is_file(),
        Err(_) => false,
    }
}

/// Best-effort explanation for a failed metadata read (kept for diagnostics).
pub fn describe_metadata_failure(stderr: &str) -> String {
    describe_failure(stderr, "repository metadata unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_normalize_matches_path_posix_normalize() {
        assert_eq!(posix_normalize("a/b"), "a/b");
        assert_eq!(posix_normalize("a//b"), "a/b");
        assert_eq!(posix_normalize("a/./b"), "a/b");
        assert_eq!(posix_normalize("a/../b"), "b");
        assert_eq!(posix_normalize("../a"), "../a");
        assert_eq!(posix_normalize("/../a"), "/a");
        assert_eq!(posix_normalize("/a/../../b"), "/b");
        assert_eq!(posix_normalize(""), ".");
        assert_eq!(posix_normalize("./"), ".");
        assert_eq!(posix_normalize("a/"), "a");
    }

    fn handle() -> RepoHandle {
        RepoHandle::new("demo", "/tmp/demo")
    }

    #[test]
    fn validate_file_rejects_empty_absolute_nul_and_traversal() {
        let repo = handle();
        assert_eq!(
            repo.validate_file("").expect_err("empty").api_message(),
            "invalid file path"
        );
        assert_eq!(
            repo.validate_file("/etc/passwd")
                .expect_err("absolute")
                .status(),
            400
        );
        assert!(repo.validate_file("a\0b").is_err());
        assert!(repo.validate_file("../escape").is_err());
        assert!(repo.validate_file("a/../../escape").is_err());
    }

    #[test]
    fn validate_file_accepts_normal_repo_relative_paths() {
        let repo = handle();
        for path in [
            "src/index.ts",
            "dir with space/file.txt",
            "中文-文件名.txt",
            "quote\"inside.txt",
            "back\\slash.txt",
            "tab\tinside.txt",
            "line\nbreak.txt",
            "a/./b.txt",
            "deep/a/b/c.txt",
        ] {
            assert!(repo.validate_file(path).is_ok(), "should accept {path:?}");
        }
        // A Windows drive path is not absolute on POSIX, which the reference
        // also allows through to git.
        assert!(repo.validate_file("C:/tmp/x").is_ok());
    }

    #[test]
    fn validate_file_rejects_overlong_paths() {
        let repo = handle();
        let long = "a".repeat(MAX_FILE_PATH_LEN + 1);
        assert!(repo.validate_file(&long).is_err());
        let at_limit = "a".repeat(MAX_FILE_PATH_LEN);
        assert!(repo.validate_file(&at_limit).is_ok());
    }

    #[test]
    fn validate_revision_accepts_hex_of_four_to_sixty_four() {
        assert!(validate_revision("abcd").is_ok());
        assert!(validate_revision("0123456789abcdef0123456789abcdef01234567").is_ok());
        assert!(validate_revision("abc").is_err());
        assert!(validate_revision("ABCD1234").is_ok());
        assert!(validate_revision("zzzz").is_err());
        assert!(validate_revision("main").is_err());
        assert!(validate_revision("--help").is_err());
        assert!(validate_revision(&"a".repeat(65)).is_err());
    }

    #[test]
    fn revision_errors_are_bad_requests_with_the_reference_message() {
        let error = validate_revision("ab").expect_err("too short");
        assert_eq!(error.status(), 400);
        assert_eq!(error.api_message(), "invalid revision: ab");
    }

    /// `listRepos` reaches the scan directly: a missing root fails in
    /// `scandir`, with the errno and path the reference's `fs` error carries.
    #[tokio::test]
    async fn listing_a_missing_root_reports_scandir_enoent() {
        let sandbox = tempfile::tempdir().expect("tempdir");
        let missing = sandbox.path().join("missing");

        let error = list_repos_at(&missing).await.expect_err("missing root");
        assert_eq!(error.io_op(), Some("scandir"));
        assert_eq!(error.io_errno(), Some(2));
        assert_eq!(error.errno_name(), Some("ENOENT"));
        assert_eq!(error.io_path(), Some(missing.as_path()));
        assert_eq!(
            error.to_string(),
            format!(
                "ENOENT: no such file or directory, scandir '{}'",
                missing.display()
            )
        );
    }

    /// A regular file is not a directory: the scan says `ENOTDIR` like
    /// `fs.readdir`, not "not a directory" like the server root check.
    #[tokio::test]
    async fn listing_a_file_reports_scandir_enotdir() {
        let sandbox = tempfile::tempdir().expect("tempdir");
        let file = sandbox.path().join("not-a-dir");
        std::fs::write(&file, "this is a file\n").expect("write");

        let error = list_repos_at(&file).await.expect_err("file root");
        assert_eq!(error.io_op(), Some("scandir"));
        assert_eq!(error.io_errno(), Some(20));
        assert_eq!(error.errno_name(), Some("ENOTDIR"));
        assert_eq!(error.io_path(), Some(file.as_path()));
        assert_eq!(
            error.to_string(),
            format!("ENOTDIR: not a directory, scandir '{}'", file.display())
        );
    }

    /// An unreadable directory fails the scan with `EACCES`; `stat` on it would
    /// have succeeded, which is why the split between the two entries matters.
    #[cfg(unix)]
    #[tokio::test]
    async fn listing_an_unreadable_root_reports_scandir_eacces() {
        use std::os::unix::fs::PermissionsExt;

        let sandbox = tempfile::tempdir().expect("tempdir");
        let locked = sandbox.path().join("unreadable");
        std::fs::create_dir(&locked).expect("mkdir");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("chmod");

        let result = list_repos_at(&locked).await;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).expect("restore");

        let error = match result {
            // root ignores the mode bits; the golden fixture skips this case too.
            Ok(_) => return,
            Err(error) => error,
        };
        assert_eq!(error.io_op(), Some("scandir"));
        assert_eq!(error.errno_name(), Some("EACCES"));
        assert_eq!(
            error.to_string(),
            format!("EACCES: permission denied, scandir '{}'", locked.display())
        );
    }

    /// Starting a server stats the root first: a missing root is an `ENOENT`
    /// attributed to `stat`, not to a scan.
    #[tokio::test]
    async fn serving_a_missing_root_reports_stat_enoent() {
        let sandbox = tempfile::tempdir().expect("tempdir");
        let missing = sandbox.path().join("missing");

        let error = crate::Core::open(&missing).await.expect_err("missing root");
        assert_eq!(error.status(), 500);
        assert_eq!(error.io_op(), Some("stat"));
        assert_eq!(error.errno_name(), Some("ENOENT"));
        assert_eq!(error.io_path(), Some(missing.as_path()));
        assert_eq!(
            error.to_string(),
            format!(
                "ENOENT: no such file or directory, stat '{}'",
                missing.display()
            )
        );
    }

    /// A file root passes `stat` and is rejected by the directory check, which
    /// is the reference's plain `Error` — it has no errno at all.
    #[tokio::test]
    async fn serving_a_file_root_reports_not_a_directory() {
        let sandbox = tempfile::tempdir().expect("tempdir");
        let file = sandbox.path().join("not-a-dir");
        std::fs::write(&file, "this is a file\n").expect("write");

        let error = crate::Core::open(&file).await.expect_err("file root");
        assert_eq!(error.status(), 500);
        assert_eq!(error.io_errno(), None);
        assert_eq!(error.errno_name(), None);
        assert_eq!(
            error.api_message(),
            format!("not a directory: {}", file.display())
        );
    }

    /// Listing a real repository directory still works after the split.
    #[tokio::test]
    async fn listing_a_directory_finds_the_repositories_below_it() {
        let sandbox = tempfile::tempdir().expect("tempdir");
        let root = sandbox.path().canonicalize().expect("canonical");
        let repo = root.join("demo");
        std::fs::create_dir_all(repo.join(".git")).expect("mkdir");
        std::fs::create_dir_all(root.join("notes")).expect("mkdir");

        let repos = list_repos_at(&root).await.expect("listing");
        assert_eq!(repos.len(), 1);
        assert_eq!(repos[0].id, "demo");
        assert_eq!(repos[0].name, "demo");
        assert!(repo.to_string_lossy().ends_with("demo"));
    }
}
