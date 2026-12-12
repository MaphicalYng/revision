//! `revision-core` — the git repository service core behind the revision app.
//!
//! The crate is a faithful, independently testable port of the Node reference:
//! discovery, log/branch/commit reads, working-tree status, diff parsing and the
//! four write operations, plus the macOS local-network probe. It owns no HTTP or
//! UI concerns, and it never shells out through a shell string.
//!
//! # Layering
//!
//! - [`git`] — process execution, timeouts, output caps, cancellation.
//! - [`repo`] — discovery and the membership-scoped [`RepoHandle`].
//! - [`diff`] — tolerant patch parser and derived views.
//! - [`service`] — one method per contract operation.
//! - [`model`] — camelCase DTOs shared with the API layer.
//! - [`localnet`] — local-network permission probe.

pub mod diff;
pub mod error;
pub mod git;
pub mod localnet;
pub mod model;
pub mod repo;
pub mod service;

/// Raw diff cap, counted in UTF-16 code units like `String#length`.
pub const DIFF_CHAR_CAP: usize = 1_500_000;
/// Blob/text cap for the context-expansion feature, counted in bytes.
pub const CONTENT_CHAR_CAP: usize = 1_000_000;
/// Commits per log page.
pub const LOG_PAGE: usize = 100;

/// Length of a string in UTF-16 code units.
///
/// The reference validates and reports string lengths with JavaScript's
/// `String#length`, which counts UTF-16 units. Reproducing that matters for the
/// `bytes` field of diff payloads and for the 300/4096/10000 validation limits.
pub fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

pub use diff::{count_changes, parse_git_diff, to_side_by_side, word_spans};
pub use error::CoreError;
pub use git::{
    Cancellation, CancellingGit, GitCli, GitSpec, StreamControl, StreamOutcome, SystemGit,
};
pub use localnet::{
    is_private_host, probe_local_network, remote_host, remote_port, ConnectVerdict, NetworkProbe,
    ProbeOptions, SystemProbe, LOCAL_NETWORK_SETTINGS_URL,
};
pub use model::{
    BlobText, BranchInfo, ChangeCounts, CheckoutResult, CommitDetail, CommitFile, CommitFileDiff,
    CommitFileText, CommitSummary, DiffLine, FileDiff, FileStatus, Hunk, HunkWithRows, LastCommit,
    LineKind, LocalNetworkProbe, LocalNetworkStatus, LogPage, RepoInfo, SideBySideRow, WordSpans,
    WorkFile, WorkFileDiff, WorkFileText, WorkStatus,
};
pub use repo::{list_repos_at, validate_revision, RepoHandle, RepoRegistry, REPO_CAP};
pub use service::{Core, LOG_FORMAT, SEARCH_LOG_FORMAT};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_len_matches_javascript_string_length() {
        assert_eq!(utf16_len(""), 0);
        assert_eq!(utf16_len("abc"), 3);
        assert_eq!(utf16_len("中文"), 2);
        // An astral character is two UTF-16 code units, like String#length.
        assert_eq!(utf16_len("𝄞"), 2);
        assert_eq!(utf16_len("a𝄞b"), 4);
    }

    #[test]
    fn caps_match_the_reference_constants() {
        assert_eq!(DIFF_CHAR_CAP, 1_500_000);
        assert_eq!(CONTENT_CHAR_CAP, 1_000_000);
        assert_eq!(LOG_PAGE, 100);
    }
}
