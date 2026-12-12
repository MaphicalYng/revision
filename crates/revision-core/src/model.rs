//! Serializable DTOs shared with the HTTP/desktop boundary.
//!
//! Every struct mirrors the camelCase JSON shapes the Node reference already
//! returns, so `revision-api` can serialise these values unchanged. Fields the
//! reference leaves `undefined` are marked `skip_serializing_if`, fields it sets
//! to `null` stay `Option` without the attribute — that difference is visible in
//! the golden fixtures and must not drift.

use serde::{Deserialize, Serialize};

/// Branch + last-commit metadata of one discovered repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoInfo {
    pub id: String,
    pub name: String,
    pub path: String,
    pub branch: Option<String>,
    pub last_commit: Option<LastCommit>,
}

/// Last commit summary shown in the repository list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastCommit {
    pub sha: String,
    pub subject: String,
    pub author: String,
    pub date: String,
}

/// Local or remote-tracking branch entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchInfo {
    pub name: String,
    pub current: bool,
    pub remote: bool,
}

/// File status inside a commit or working-tree change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
}

/// One commit in the log list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitSummary {
    pub sha: String,
    pub short_sha: String,
    pub author: String,
    pub email: String,
    pub date: String,
    /// Parent count, not the parent shas (that is [`CommitDetail::parents`]).
    pub parents: usize,
    pub subject: String,
    /// Only set by log search, and only when it differs from the requested branch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_branch: Option<String>,
}

/// One page of the log list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogPage {
    pub commits: Vec<CommitSummary>,
    pub has_more: bool,
}

/// One file entry of a commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitFile {
    pub path: String,
    pub old_path: Option<String>,
    pub status: FileStatus,
    pub binary: bool,
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
}

/// Full commit metadata plus its file list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitDetail {
    pub sha: String,
    pub short_sha: String,
    pub subject: String,
    pub body: String,
    pub author: String,
    pub email: String,
    pub date: String,
    pub parents: Vec<String>,
    pub files: Vec<CommitFile>,
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
    pub files_changed: Option<u64>,
    pub is_merge: bool,
    /// First parent, or `null` for a root commit.
    pub diff_base: Option<String>,
}

/// One working-tree change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkFile {
    pub path: String,
    pub old_path: Option<String>,
    /// Two-letter porcelain code, e.g. `"M "`, `" M"`, `"??"`.
    pub code: String,
    pub staged: bool,
    pub unstaged: bool,
    pub untracked: bool,
    pub binary: bool,
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
}

/// Working-tree status payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkStatus {
    pub has_head: bool,
    pub files: Vec<WorkFile>,
}

/// Full text of a blob at one revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobText {
    pub text: Option<String>,
    pub too_large: bool,
}

impl BlobText {
    /// The "nothing there" value shared by every absent/oversized side.
    pub fn none() -> Self {
        Self {
            text: None,
            too_large: false,
        }
    }
}

/// Diff line kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LineKind {
    Ctx,
    Del,
    Add,
}

/// One line inside a hunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    #[serde(rename = "type")]
    pub kind: LineKind,
    pub text: String,
}

/// One unified-diff hunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hunk {
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    pub lines: Vec<DiffLine>,
}

/// One parsed file diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDiff {
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub status: FileStatus,
    pub binary: bool,
    pub hunks: Vec<Hunk>,
}

/// One side-by-side row after pairing deletions with additions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SideBySideRow {
    pub old_no: Option<u32>,
    pub new_no: Option<u32>,
    pub old_text: Option<String>,
    pub new_text: Option<String>,
    /// True when this row pairs a deletion with an addition.
    pub paired: bool,
}

/// Common-prefix / changed-middle / common-suffix token spans.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WordSpans {
    pub a_pre: String,
    pub a_mid: String,
    pub a_suf: String,
    pub b_pre: String,
    pub b_mid: String,
    pub b_suf: String,
}

/// Add/delete totals for a set of hunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeCounts {
    pub additions: u64,
    pub deletions: u64,
}

/// A hunk plus the side-by-side rows the UI renders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HunkWithRows {
    #[serde(flatten)]
    pub hunk: Hunk,
    pub rows: Vec<SideBySideRow>,
}

/// Response of `GET .../work/diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkFileDiff {
    pub file: String,
    pub binary: bool,
    pub too_large: bool,
    /// Length of the raw patch in UTF-16 code units (the reference counts
    /// `String#length`, not bytes).
    pub bytes: usize,
    pub counts: Option<ChangeCounts>,
    pub hunks: Vec<HunkWithRows>,
}

/// Response of `GET .../commit/:sha/diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitFileDiff {
    pub file: String,
    pub sha: String,
    pub base: Option<String>,
    pub status: FileStatus,
    pub binary: bool,
    pub too_large: bool,
    pub bytes: usize,
    pub counts: Option<ChangeCounts>,
    pub hunks: Vec<HunkWithRows>,
}

/// Response of `GET .../work/file`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkFileText {
    pub file: String,
    pub old: Option<String>,
    pub new: Option<String>,
    pub too_large: bool,
}

/// Response of `GET .../commit/:sha/file`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitFileText {
    pub file: String,
    pub old: Option<String>,
    pub new: Option<String>,
    pub too_large: bool,
}

/// Result of a successful branch checkout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckoutResult {
    pub branch: String,
    pub created: bool,
}

/// Local-network permission verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LocalNetworkStatus {
    Granted,
    Blocked,
    Unknown,
}

/// Result of the macOS local-network probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalNetworkProbe {
    pub status: LocalNetworkStatus,
    pub target: Option<String>,
    pub detail: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_branch_is_omitted_when_absent_and_present_when_set() {
        let base = CommitSummary {
            sha: "a".into(),
            short_sha: "a".into(),
            author: "A".into(),
            email: "a@example.com".into(),
            date: "2023-11-14T22:13:20+00:00".into(),
            parents: 0,
            subject: "s".into(),
            source_branch: None,
        };
        let without = serde_json::to_value(&base).expect("serialise");
        assert!(without.get("sourceBranch").is_none());

        let with = CommitSummary {
            source_branch: Some("refs/heads/main".into()),
            ..base
        };
        let value = serde_json::to_value(&with).expect("serialise");
        assert_eq!(value["sourceBranch"], "refs/heads/main");
    }

    #[test]
    fn nullable_fields_serialise_as_null_not_omitted() {
        let status = WorkStatus {
            has_head: false,
            files: vec![WorkFile {
                path: "a.txt".into(),
                old_path: None,
                code: "??".into(),
                staged: false,
                unstaged: false,
                untracked: true,
                binary: false,
                additions: None,
                deletions: None,
            }],
        };
        let value = serde_json::to_value(&status).expect("serialise");
        assert!(value["files"][0].get("oldPath").is_some());
        assert!(value["files"][0]["oldPath"].is_null());
        assert!(value["files"][0]["additions"].is_null());
    }

    #[test]
    fn hunk_rows_flatten_into_the_hunk_object() {
        let value = serde_json::to_value(HunkWithRows {
            hunk: Hunk {
                old_start: 1,
                old_count: 1,
                new_start: 1,
                new_count: 1,
                lines: vec![DiffLine {
                    kind: LineKind::Add,
                    text: "x".into(),
                }],
            },
            rows: vec![SideBySideRow {
                old_no: None,
                new_no: Some(1),
                old_text: None,
                new_text: Some("x".into()),
                paired: false,
            }],
        })
        .expect("serialise");
        assert_eq!(value["oldStart"], 1);
        assert_eq!(value["lines"][0]["type"], "add");
        assert_eq!(value["rows"][0]["newNo"], 1);
        assert!(value["rows"][0]["oldNo"].is_null());
    }

    #[test]
    fn statuses_use_lowercase_names() {
        assert_eq!(
            serde_json::to_value(FileStatus::Renamed).expect("json"),
            "renamed"
        );
        assert_eq!(serde_json::to_value(LineKind::Ctx).expect("json"), "ctx");
        assert_eq!(
            serde_json::to_value(LocalNetworkStatus::Unknown).expect("json"),
            "unknown"
        );
    }
}
