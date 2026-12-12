//! Error type shared by every layer.
//!
//! The Node reference distinguishes four failure classes at the HTTP boundary
//! (`DirtyWorktreeError` -> 409, `GitError` -> 502 with a `git: ` prefix,
//! `HttpError` -> its own status, anything else -> 500). Those semantics live
//! here so `revision-api` only has to ask for [`CoreError::status`] and
//! [`CoreError::api_message`] instead of re-deriving them.
//!
//! Filesystem failures keep the three facts the reference's `fs` errors carry —
//! the OS operation (`stat`, `scandir`, ...), the path it was applied to, and
//! the raw errno — so a message can always say *what* failed on *which* path.
//! Dropping them is what turns `ENOENT: no such file or directory, stat '/x'`
//! into an undiagnosable `No such file or directory (os error 2)`.

use std::path::{Path, PathBuf};

/// Message carried by [`CoreError::cancelled`], and the marker [`CoreError::is_cancelled`]
/// looks for. Kept as one constant so the constructor and the predicate cannot drift.
const CANCELLED_MESSAGE: &str = "request cancelled: the server is shutting down";

/// Everything a repository operation can fail with.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    /// A `git` invocation failed. `message` is already collapsed to one short
    /// diagnostic line by [`crate::git::describe_failure`]; the API layer adds
    /// the `git: ` prefix.
    #[error("{message}")]
    Git { message: String, code: i32 },

    /// Checkout was refused because the working tree is not clean.
    #[error("Checkout blocked: commit, stash, or remove all tracked and untracked changes first")]
    DirtyWorktree,

    /// A request-level failure with the status code it deserves.
    ///
    /// Cancellation ([`CoreError::cancelled`]) is also carried here, as a 503
    /// whose message is [`CANCELLED_MESSAGE`]: it is not a validation failure,
    /// but it must not be a [`CoreError::Git`] either, because best-effort call
    /// sites deliberately downgrade git failures to empty results, and a
    /// shutdown must never become a success. A dedicated variant would be
    /// nicer, but `CoreError` is matched exhaustively outside this crate
    /// (`revision-golden`), so a new variant would be a breaking change.
    #[error("{message}")]
    Http { status: u16, message: String },

    /// Local filesystem failure: which operation, on which path, and why.
    #[error("{message}")]
    Io {
        /// OS operation that failed (`stat`, `scandir`, `read`, ...).
        op: &'static str,
        /// Path the operation was applied to (empty when unknown).
        path: PathBuf,
        /// Raw `errno` when the failure came from the OS.
        errno: Option<i32>,
        /// Pre-rendered diagnostic, built by [`CoreError::io`].
        message: String,
        /// Original OS error, kept for `source()` chaining.
        #[source]
        source: std::io::Error,
    },
}

impl CoreError {
    /// Build a `git` failure with an explicit exit code.
    pub fn git(message: impl Into<String>, code: i32) -> Self {
        Self::Git {
            message: message.into(),
            code,
        }
    }

    /// The shared cancellation token fired while this call was running.
    pub fn cancelled() -> Self {
        Self::Http {
            status: 503,
            message: CANCELLED_MESSAGE.to_string(),
        }
    }

    /// 400 — malformed or unsafe input.
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::Http {
            status: 400,
            message: message.into(),
        }
    }

    /// 404 — the thing addressed by a valid request does not exist.
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::Http {
            status: 404,
            message: message.into(),
        }
    }

    /// 413 — request body over the accepted limit.
    pub fn payload_too_large(message: impl Into<String>) -> Self {
        Self::Http {
            status: 413,
            message: message.into(),
        }
    }

    /// 500 — the served root is not a directory (the reference's `startServer`
    /// throws a plain `Error` with this message, so it carries no errno code).
    pub fn not_a_directory(path: &Path) -> Self {
        Self::Http {
            status: 500,
            message: format!("not a directory: {}", path.display()),
        }
    }

    /// Wrap an OS failure, capturing the operation and path that produced it.
    pub fn io(op: &'static str, path: impl AsRef<Path>, source: std::io::Error) -> Self {
        let path = path.as_ref().to_path_buf();
        let message = io_message(op, &path, &source);
        Self::Io {
            op,
            path,
            errno: source.raw_os_error(),
            message,
            source,
        }
    }

    /// HTTP status this error maps to.
    pub fn status(&self) -> u16 {
        match self {
            Self::DirtyWorktree => 409,
            Self::Git { .. } => 502,
            Self::Http { status, .. } => *status,
            Self::Io { .. } => 500,
        }
    }

    /// Body message this error maps to, including the `git: ` prefix that the
    /// HTTP layer applies to git failures.
    pub fn api_message(&self) -> String {
        match self {
            Self::Git { message, .. } => format!("git: {message}"),
            other => other.to_string(),
        }
    }

    /// True when this is a failed git invocation (callers downgrade some of
    /// these to empty diffs on purpose).
    pub fn is_git(&self) -> bool {
        matches!(self, Self::Git { .. })
    }

    /// True when the shared cancellation token stopped this call.
    ///
    /// Best-effort call sites that degrade any *git* failure (missing metadata,
    /// empty diffs) must still propagate this: a shutdown is not a result.
    pub fn is_cancelled(&self) -> bool {
        matches!(
            self,
            Self::Http { status: 503, message } if message == CANCELLED_MESSAGE
        )
    }

    /// OS operation behind a filesystem failure (`stat`, `scandir`, ...).
    pub fn io_op(&self) -> Option<&'static str> {
        match self {
            Self::Io { op, .. } => Some(op),
            _ => None,
        }
    }

    /// Path behind a filesystem failure, when one is known.
    pub fn io_path(&self) -> Option<&Path> {
        match self {
            Self::Io { path, .. } if !path.as_os_str().is_empty() => Some(path),
            _ => None,
        }
    }

    /// Raw `errno` behind a filesystem failure.
    pub fn io_errno(&self) -> Option<i32> {
        match self {
            Self::Io { errno, .. } => *errno,
            _ => None,
        }
    }

    /// Symbolic errno name (`ENOENT`, `EACCES`, `ENOTDIR`, ...) when known.
    ///
    /// The adapter and the tests compare against this instead of a bare number,
    /// matching the `code` a Node `fs` error carries.
    pub fn errno_name(&self) -> Option<&'static str> {
        self.io_errno().and_then(errno_name)
    }
}

/// Bare `std::io::Error` conversion, kept for incidental call sites that know
/// neither the operation nor the path. Anything user-facing should prefer
/// [`CoreError::io`], which keeps both.
impl From<std::io::Error> for CoreError {
    fn from(source: std::io::Error) -> Self {
        Self::io("io", "", source)
    }
}

/// Symbolic name of a raw `errno`, matching the `code` on a Node `fs` error.
pub fn errno_name(errno: i32) -> Option<&'static str> {
    Some(match errno {
        1 => "EPERM",
        2 => "ENOENT",
        3 => "ESRCH",
        5 => "EIO",
        6 => "ENXIO",
        9 => "EBADF",
        12 => "ENOMEM",
        13 => "EACCES",
        17 => "EEXIST",
        18 => "EXDEV",
        19 => "ENODEV",
        20 => "ENOTDIR",
        21 => "EISDIR",
        22 => "EINVAL",
        23 => "ENFILE",
        24 => "EMFILE",
        27 => "EFBIG",
        28 => "ENOSPC",
        30 => "EROFS",
        32 => "EPIPE",
        36 => "ENAMETOOLONG",
        40 => "ELOOP",
        _ => return None,
    })
}

/// `strerror` text with the errno suffix and the capital letter removed, so it
/// reads like the reference's lowercase libuv wording.
fn strerror(source: &std::io::Error) -> String {
    let text = source.to_string();
    let trimmed = text
        .split_once(" (os error ")
        .map(|(head, _)| head)
        .unwrap_or(&text);
    let mut chars = trimmed.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => trimmed.to_string(),
    }
}

/// `ENOENT: no such file or directory, stat '/x'` — the Node `fs` shape.
fn io_message(op: &str, path: &Path, source: &std::io::Error) -> String {
    let reason = strerror(source);
    let described = match source.raw_os_error().and_then(errno_name) {
        Some(name) => format!("{name}: {reason}"),
        None => reason,
    };
    if path.as_os_str().is_empty() {
        described
    } else {
        format!("{described}, {op} '{}'", path.display())
    }
}

#[cfg(test)]
mod tests {
    use super::CoreError;

    #[test]
    fn git_errors_map_to_502_with_prefix() {
        let error = CoreError::git("fatal: not a git repository", 128);
        assert_eq!(error.status(), 502);
        assert_eq!(error.api_message(), "git: fatal: not a git repository");
        assert!(error.is_git());
    }

    #[test]
    fn dirty_worktree_maps_to_409() {
        let error = CoreError::DirtyWorktree;
        assert_eq!(error.status(), 409);
        assert_eq!(
            error.api_message(),
            "Checkout blocked: commit, stash, or remove all tracked and untracked changes first"
        );
        assert!(!error.is_git());
    }

    #[test]
    fn http_errors_keep_their_status() {
        assert_eq!(CoreError::bad_request("invalid file path").status(), 400);
        assert_eq!(CoreError::not_found("unknown repo: x").status(), 404);
        assert_eq!(
            CoreError::payload_too_large("JSON body too large").status(),
            413
        );
        assert_eq!(CoreError::bad_request("x").api_message(), "x");
    }

    #[test]
    fn io_errors_map_to_500_and_name_the_os_failure() {
        let error = CoreError::io(
            "stat",
            "/tmp/revision-missing",
            std::io::Error::from_raw_os_error(2),
        );
        assert_eq!(error.status(), 500);
        assert_eq!(error.io_op(), Some("stat"));
        assert_eq!(error.io_errno(), Some(2));
        assert_eq!(error.errno_name(), Some("ENOENT"));
        assert_eq!(
            error.api_message(),
            "ENOENT: no such file or directory, stat '/tmp/revision-missing'"
        );
        assert!(error
            .io_path()
            .is_some_and(|path| path.ends_with("revision-missing")));
    }

    #[test]
    fn io_messages_use_the_reference_operation_words() {
        let missing = CoreError::io("scandir", "/tmp/a", std::io::Error::from_raw_os_error(2));
        assert_eq!(
            missing.to_string(),
            "ENOENT: no such file or directory, scandir '/tmp/a'"
        );
        let denied = CoreError::io("scandir", "/tmp/b", std::io::Error::from_raw_os_error(13));
        assert_eq!(
            denied.to_string(),
            "EACCES: permission denied, scandir '/tmp/b'"
        );
        let not_a_dir = CoreError::io("scandir", "/tmp/c", std::io::Error::from_raw_os_error(20));
        assert_eq!(
            not_a_dir.to_string(),
            "ENOTDIR: not a directory, scandir '/tmp/c'"
        );
    }

    #[test]
    fn io_errors_without_a_path_stay_short() {
        let error = CoreError::from(std::io::Error::from_raw_os_error(2));
        assert_eq!(error.to_string(), "ENOENT: no such file or directory");
        assert_eq!(error.io_path(), None);
    }

    #[test]
    fn not_a_directory_is_a_plain_error_without_an_errno() {
        let error = CoreError::not_a_directory(std::path::Path::new("/tmp/file"));
        assert_eq!(error.status(), 500);
        assert_eq!(error.api_message(), "not a directory: /tmp/file");
        assert_eq!(error.io_errno(), None);
        assert_eq!(error.errno_name(), None);
    }
}
