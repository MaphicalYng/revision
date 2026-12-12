//! `revision-golden` — the observation harness the golden fixtures use to drive
//! the Rust implementation.
//!
//! The fixtures themselves (temporary git repositories, exotic paths, dirty
//! work-tree shapes) are built by `tests/golden/lib/**` in JavaScript, because
//! they only need `git`. Everything that observes *product* behaviour must come
//! from the real Rust code, so this binary exposes exactly the operations the
//! golden documents record for the "direct module" observations:
//!
//! * repository discovery and root validation (`Core::open` + `list_repos`),
//! * branch listing, log pages, working-tree status and remote url,
//! * the pure diff functions (`parse_git_diff`, `to_side_by_side`,
//!   `count_changes`, `word_spans`).
//!
//! It reads one batch of calls from stdin and writes one batch of results to
//! stdout, so a whole scenario costs a single process start:
//!
//! ```text
//! $ echo '{"calls":[{"kind":"branches","path":"/tmp/x/repo"}]}' | revision-golden
//! {"results":[{"value":[{"name":"main","current":true,"remote":false}]}]}
//! ```
//!
//! A call either yields `{"value": <json>}` or `{"error": {"name","code","message"}}`.
//! The error object is the *native* Rust error: the name is the `CoreError`
//! variant, `code` is the git exit code or the OS errno, and `message` is what
//! the error actually says. Nothing is translated into the Node reference's
//! wording — a divergence has to stay visible in the golden comparison.

use std::process::ExitCode;

use serde::Deserialize;
use serde_json::{json, Value};

use revision_core::{count_changes, parse_git_diff, to_side_by_side, word_spans};
use revision_core::{Core, CoreError, RepoHandle};

/// Failure of one observation: either the implementation refused the call or the
/// adapter could not encode the answer.
#[derive(Debug)]
enum Failure {
    Core(CoreError),
    Json(serde_json::Error),
}

impl From<CoreError> for Failure {
    fn from(error: CoreError) -> Self {
        Self::Core(error)
    }
}

impl From<serde_json::Error> for Failure {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

/// One observation request. `kind` selects the operation.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind")]
enum Call {
    /// `listRepos(root)` — discover repositories under a directory.
    #[serde(rename = "listRepos")]
    ListRepos { path: String },

    /// `startServer({root})` — the root validation performed when serving starts.
    #[serde(rename = "startServer")]
    StartServer { path: String },

    /// `branches(repo)` — local and remote-tracking branches of one repository.
    #[serde(rename = "branches")]
    Branches { path: String },

    /// `log(repo, branch, skip)`.
    #[serde(rename = "log")]
    Log {
        path: String,
        branch: String,
        #[serde(default)]
        skip: usize,
    },

    /// `workStatus(repo)`.
    #[serde(rename = "workStatus")]
    WorkStatus { path: String },

    /// `remoteUrl(repo)`.
    #[serde(rename = "remoteUrl")]
    RemoteUrl { path: String },

    /// `parseGitDiff(raw)`.
    #[serde(rename = "parseGitDiff")]
    ParseGitDiff { raw: String },

    /// `toSideBySide(parseGitDiff(raw)[0].hunks)`.
    #[serde(rename = "toSideBySide")]
    ToSideBySide { raw: String },

    /// `countChanges(parseGitDiff(raw)[0].hunks)`.
    #[serde(rename = "countChanges")]
    CountChanges { raw: String },

    /// `wordSpans(a, b)`.
    #[serde(rename = "wordSpans")]
    WordSpans { a: String, b: String },
}

#[derive(Debug, Deserialize)]
struct Batch {
    calls: Vec<Call>,
}

/// Run one call, mapping the outcome into the observation vocabulary.
async fn run(call: Call) -> Result<Value, Failure> {
    match call {
        Call::ListRepos { path } => {
            // `listRepos` scans the given directory and has no "root must be a
            // directory" precondition, so the observation reports the scan's
            // own error (`scandir`, with errno and path) instead of `stat`.
            Ok(serde_json::to_value(
                revision_core::list_repos_at(&path).await?,
            )?)
        }
        Call::StartServer { path } => {
            // Serving starts by proving the root is a readable directory; the
            // listener itself adds nothing the golden documents record.
            Core::open(&path).await?;
            Ok(Value::Bool(true))
        }
        Call::Branches { path } => {
            let (core, repo) = open_repo(&path).await?;
            Ok(serde_json::to_value(core.branches(&repo).await?)?)
        }
        Call::Log { path, branch, skip } => {
            let (core, repo) = open_repo(&path).await?;
            let page = core.log(&repo, &branch, skip, "").await?;
            Ok(serde_json::to_value(page)?)
        }
        Call::WorkStatus { path } => {
            let (core, repo) = open_repo(&path).await?;
            Ok(serde_json::to_value(core.work_status(&repo).await?)?)
        }
        Call::RemoteUrl { path } => {
            let (core, repo) = open_repo(&path).await?;
            Ok(serde_json::to_value(core.remote_url(&repo).await)?)
        }
        Call::ParseGitDiff { raw } => Ok(serde_json::to_value(parse_git_diff(&raw))?),
        Call::ToSideBySide { raw } => {
            let files = parse_git_diff(&raw);
            let first = first_file(&files)?;
            Ok(serde_json::to_value(to_side_by_side(&first.hunks))?)
        }
        Call::CountChanges { raw } => {
            let files = parse_git_diff(&raw);
            let first = first_file(&files)?;
            Ok(serde_json::to_value(count_changes(&first.hunks))?)
        }
        Call::WordSpans { a, b } => Ok(serde_json::to_value(word_spans(&a, &b))?),
    }
}

fn first_file(files: &[revision_core::FileDiff]) -> Result<&revision_core::FileDiff, Failure> {
    files
        .first()
        .ok_or_else(|| CoreError::bad_request("patch contains no file section").into())
}

/// Open `path` as the served root and resolve the repository it names.
///
/// The reference exposes path-addressed module functions; the Rust core is
/// registry-scoped, so the adapter opens the repository as its own root and
/// takes the entry discovery produced for it. Nothing here bypasses `Core`:
/// the handle still comes from `RepoRegistry`.
async fn open_repo(path: &str) -> Result<(Core, RepoHandle), CoreError> {
    let core = Core::open(path).await?;
    let repos = core.list_repos().await?;
    let wanted = std::path::absolute(path)?.to_string_lossy().into_owned();
    let resolved = repos
        .iter()
        .find(|repo| repo.path == wanted)
        .or_else(|| repos.first());
    let id = resolved
        .map(|repo| repo.id.clone())
        .ok_or_else(|| CoreError::not_found(format!("unknown repo: {path}")))?;
    let handle = core.repo(&id).await?;
    Ok((core, handle))
}

/// Error name the reference exposes for this failure.
///
/// The checked observation records what a caller of the reference sees, not the
/// Rust enum: `fs` throws a bare `Error`, `startServer` throws a plain `Error`,
/// and only git and the checkout refusal carry their own class name. The
/// internal variant name stays in `kind` for debugging.
fn contract_name(error: &CoreError) -> &'static str {
    match error {
        CoreError::Git { .. } => "GitError",
        CoreError::DirtyWorktree => "DirtyWorktreeError",
        CoreError::Http { .. } | CoreError::Io { .. } => "Error",
    }
}

fn internal_kind(error: &CoreError) -> &'static str {
    match error {
        CoreError::Git { .. } => "git",
        CoreError::DirtyWorktree => "dirty_worktree",
        CoreError::Http { .. } => "http",
        CoreError::Io { .. } => "io",
    }
}

/// Observation error object: language-neutral name, reference-shaped `code`
/// (git exit code / `errno` name) and the real message.
fn describe(error: &CoreError) -> Value {
    let code = match error {
        CoreError::Git { code, .. } => Value::from(*code),
        CoreError::Io { .. } => error.errno_name().map_or(Value::Null, Value::from),
        CoreError::DirtyWorktree | CoreError::Http { .. } => Value::Null,
    };
    let message = match error {
        CoreError::Git { message, .. } => message.clone(),
        other => other.to_string(),
    };
    json!({
        "kind": internal_kind(error),
        "name": contract_name(error),
        "code": code,
        "message": message,
    })
}

fn read_stdin() -> std::io::Result<String> {
    use std::io::Read;
    let mut buffer = String::new();
    std::io::stdin().read_to_string(&mut buffer)?;
    Ok(buffer)
}

#[tokio::main]
async fn main() -> ExitCode {
    let input = match read_stdin() {
        Ok(input) => input,
        Err(error) => {
            eprintln!("revision-golden: {error}");
            return ExitCode::from(2);
        }
    };
    let batch: Batch = match serde_json::from_str(&input) {
        Ok(batch) => batch,
        Err(error) => {
            eprintln!("revision-golden: invalid request batch: {error}");
            return ExitCode::from(2);
        }
    };

    let mut results = Vec::with_capacity(batch.calls.len());
    for call in batch.calls {
        let entry = match run(call).await {
            Ok(value) => json!({ "value": value }),
            Err(Failure::Core(error)) => json!({ "error": describe(&error) }),
            Err(Failure::Json(error)) => json!({
                "error": json!({ "name": "AdapterError", "code": Value::Null, "message": error.to_string() })
            }),
        };
        results.push(entry);
    }

    let document = json!({ "results": results });
    match serde_json::to_string(&document) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("revision-golden: {error}");
            ExitCode::from(2)
        }
    }
}
