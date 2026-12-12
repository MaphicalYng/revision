//! Tolerant parser for `git diff` output, plus the derived views the UI needs.
//!
//! The parser is deliberately forgiving: anything it does not recognise is
//! skipped instead of raising, so a partially understood patch still renders.
//! Path unquoting mirrors git's C-style quoting *without* octal decoding, which
//! is what the Node reference does and what the golden fixtures pin.

use std::sync::LazyLock;

use regex::Regex;

use crate::model::{
    ChangeCounts, DiffLine, FileDiff, FileStatus, Hunk, LineKind, SideBySideRow, WordSpans,
};

static HUNK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@").expect("hunk header regex")
});

static FILE_HEADER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^(?:"([^"]+)"|(\S+)) (?:"([^"]+)"|(\S+))$"#).expect("file header regex")
});

/// Strip the `a/` or `b/` prefix git adds to diff paths.
fn strip_prefix(path: &str) -> String {
    match path.strip_prefix("a/").or_else(|| path.strip_prefix("b/")) {
        Some(rest) => rest.to_string(),
        None => path.to_string(),
    }
}

/// Undo git's C-style path quoting (`"a/b c"` -> `b c`).
///
/// Octal escapes are intentionally *not* decoded: the reference leaves `\344`
/// alone, and the frontend has never depended on it.
fn unquote_path(raw: &str) -> String {
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        let inner = &raw[1..raw.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch != '\\' {
                out.push(ch);
                continue;
            }
            match chars.peek().copied() {
                Some('\\') => {
                    chars.next();
                    out.push('\\');
                }
                Some('"') => {
                    chars.next();
                    out.push('"');
                }
                Some('n') => {
                    chars.next();
                    out.push('\n');
                }
                Some('t') => {
                    chars.next();
                    out.push('\t');
                }
                Some('r') => {
                    chars.next();
                    out.push('\r');
                }
                Some('b') => {
                    chars.next();
                    out.push('\u{8}');
                }
                Some('f') => {
                    chars.next();
                    out.push('\u{c}');
                }
                Some('v') => {
                    chars.next();
                    out.push('\u{b}');
                }
                _ => out.push('\\'),
            }
        }
        return out;
    }
    raw.to_string()
}

/// Path of a `--- a/path` / `+++ b/path` header line; `/dev/null` -> `None`.
fn header_path(line: &str) -> Option<String> {
    let rest = line.get(4..).unwrap_or("").trim_start();
    if rest == "/dev/null" {
        return None;
    }
    Some(strip_prefix(&unquote_path(rest)))
}

/// Split the raw patch into per-file chunks, each starting right after a
/// line-initial `diff --git ` marker.
fn split_chunks(raw: &str) -> Vec<&str> {
    const MARKER: &str = "diff --git ";
    let mut chunks = Vec::new();
    let mut start: Option<usize> = None;
    let mut offset = 0usize;
    for line in raw.split_inclusive('\n') {
        if line.starts_with(MARKER) {
            if let Some(previous) = start {
                chunks.push(&raw[previous..offset]);
            }
            start = Some(offset + MARKER.len());
        }
        offset += line.len();
    }
    if let Some(previous) = start {
        chunks.push(&raw[previous..]);
    }
    chunks
}

/// Parse a unified diff into one [`FileDiff`] per file section.
pub fn parse_git_diff(raw: &str) -> Vec<FileDiff> {
    let mut files = Vec::new();

    for chunk in split_chunks(raw) {
        let lines: Vec<&str> = chunk.split('\n').collect();
        let mut file = FileDiff {
            old_path: None,
            new_path: None,
            status: FileStatus::Modified,
            binary: false,
            hunks: Vec::new(),
        };

        if let Some(captures) = FILE_HEADER_RE.captures(lines.first().copied().unwrap_or("")) {
            let old = captures
                .get(1)
                .or_else(|| captures.get(2))
                .map(|m| m.as_str())
                .unwrap_or("");
            let new = captures
                .get(3)
                .or_else(|| captures.get(4))
                .map(|m| m.as_str())
                .unwrap_or("");
            file.old_path = Some(strip_prefix(&unquote_path(old)));
            file.new_path = Some(strip_prefix(&unquote_path(new)));
        }

        let mut pending_old: Option<String> = None;
        let mut pending_new: Option<String> = None;
        let mut cursor = 1usize;

        while cursor < lines.len() {
            let line = lines[cursor];
            if let Some(rest) = line.strip_prefix("--- ") {
                pending_old = header_path(&format!("--- {rest}"));
            } else if let Some(rest) = line.strip_prefix("+++ ") {
                pending_new = header_path(&format!("+++ {rest}"));
            } else if line.starts_with("new file mode") {
                file.status = FileStatus::Added;
            } else if line.starts_with("deleted file mode") {
                file.status = FileStatus::Deleted;
            } else if let Some(rest) = line.strip_prefix("rename from ") {
                file.status = FileStatus::Renamed;
                pending_old = Some(unquote_path(rest));
            } else if let Some(rest) = line.strip_prefix("rename to ") {
                pending_new = Some(unquote_path(rest));
            } else if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
                file.binary = true;
            } else if line.starts_with("@@") {
                break;
            }
            cursor += 1;
        }

        if let Some(path) = pending_old {
            file.old_path = Some(path);
        }
        if let Some(path) = pending_new {
            file.new_path = Some(path);
        }
        if file.status == FileStatus::Modified
            && file.old_path.is_some()
            && file.new_path.is_some()
            && file.old_path != file.new_path
        {
            file.status = FileStatus::Renamed;
        }

        let mut current: Option<usize> = None;
        while cursor < lines.len() {
            let line = lines[cursor];
            if let Some(captures) = HUNK_RE.captures(line) {
                let number = |index: usize, fallback: u32| {
                    captures
                        .get(index)
                        .and_then(|m| m.as_str().parse().ok())
                        .unwrap_or(fallback)
                };
                file.hunks.push(Hunk {
                    old_start: number(1, 0),
                    old_count: number(2, 1),
                    new_start: number(3, 0),
                    new_count: number(4, 1),
                    lines: Vec::new(),
                });
                current = Some(file.hunks.len() - 1);
                cursor += 1;
                continue;
            }
            let Some(index) = current else {
                cursor += 1;
                continue;
            };
            if line.starts_with('\\') {
                if let Some(previous) = file.hunks[index].lines.last_mut() {
                    previous.text.push_str("\n\\ No newline at end of file");
                }
                cursor += 1;
                continue;
            }
            let mut chars = line.chars();
            let prefix = chars.next();
            let text: String = chars.collect();
            let kind = match prefix {
                Some(' ') => Some(LineKind::Ctx),
                Some('-') => Some(LineKind::Del),
                Some('+') => Some(LineKind::Add),
                _ => None,
            };
            if let Some(kind) = kind {
                file.hunks[index].lines.push(DiffLine { kind, text });
            }
            cursor += 1;
        }

        files.push(file);
    }

    files
}

/// Pair deletions with additions inside each hunk into aligned rows.
pub fn to_side_by_side(hunks: &[Hunk]) -> Vec<SideBySideRow> {
    let mut rows = Vec::new();
    for hunk in hunks {
        let mut old_no = hunk.old_start;
        let mut new_no = hunk.new_start;
        let mut buffer: Vec<(String, u32)> = Vec::new();

        for line in &hunk.lines {
            match line.kind {
                LineKind::Ctx => {
                    for (text, no) in buffer.drain(..) {
                        rows.push(SideBySideRow {
                            old_no: Some(no),
                            new_no: None,
                            old_text: Some(text),
                            new_text: None,
                            paired: false,
                        });
                    }
                    rows.push(SideBySideRow {
                        old_no: Some(old_no),
                        new_no: Some(new_no),
                        old_text: Some(line.text.clone()),
                        new_text: Some(line.text.clone()),
                        paired: false,
                    });
                    old_no += 1;
                    new_no += 1;
                }
                LineKind::Del => {
                    buffer.push((line.text.clone(), old_no));
                    old_no += 1;
                }
                LineKind::Add => {
                    if buffer.is_empty() {
                        rows.push(SideBySideRow {
                            old_no: None,
                            new_no: Some(new_no),
                            old_text: None,
                            new_text: Some(line.text.clone()),
                            paired: false,
                        });
                    } else {
                        let (text, no) = buffer.remove(0);
                        rows.push(SideBySideRow {
                            old_no: Some(no),
                            new_no: Some(new_no),
                            old_text: Some(text),
                            new_text: Some(line.text.clone()),
                            paired: true,
                        });
                    }
                    new_no += 1;
                }
            }
        }

        for (text, no) in buffer.drain(..) {
            rows.push(SideBySideRow {
                old_no: Some(no),
                new_no: None,
                old_text: Some(text),
                new_text: None,
                paired: false,
            });
        }
    }
    rows
}

/// Add/delete totals across every hunk.
pub fn count_changes(hunks: &[Hunk]) -> ChangeCounts {
    let mut counts = ChangeCounts {
        additions: 0,
        deletions: 0,
    };
    for hunk in hunks {
        for line in &hunk.lines {
            match line.kind {
                LineKind::Add => counts.additions += 1,
                LineKind::Del => counts.deletions += 1,
                LineKind::Ctx => {}
            }
        }
    }
    counts
}

/// Split two paired lines into prefix / changed-middle / suffix token spans.
///
/// Conservative by design: only the middle spans are highlighted, so an
/// imperfect alignment can never highlight the wrong text.
pub fn word_spans(a: &str, b: &str) -> Option<WordSpans> {
    let tokens_a = tokenize(a);
    let tokens_b = tokenize(b);
    if tokens_a.is_empty() || tokens_b.is_empty() {
        return None;
    }

    let mut prefix = 0usize;
    while prefix < tokens_a.len() && prefix < tokens_b.len() && tokens_a[prefix] == tokens_b[prefix]
    {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix < tokens_a.len() - prefix
        && suffix < tokens_b.len() - prefix
        && tokens_a[tokens_a.len() - 1 - suffix] == tokens_b[tokens_b.len() - 1 - suffix]
    {
        suffix += 1;
    }

    if prefix == tokens_a.len() && prefix == tokens_b.len() {
        return None;
    }

    let a_pre = tokens_a[..prefix].concat();
    let b_pre = tokens_b[..prefix].concat();
    let a_suf = tokens_a[tokens_a.len() - suffix..].concat();
    let b_suf = tokens_b[tokens_b.len() - suffix..].concat();
    let a_mid = tokens_a[prefix..tokens_a.len() - suffix].concat();
    let b_mid = tokens_b[prefix..tokens_b.len() - suffix].concat();
    if a_mid == b_mid {
        return None;
    }

    Some(WordSpans {
        a_pre,
        a_mid,
        a_suf,
        b_pre,
        b_mid,
        b_suf,
    })
}

/// Tokenise using the reference's three classes: word, whitespace, punctuation.
fn tokenize(text: &str) -> Vec<String> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Class {
        Word,
        Space,
        Punct,
    }

    let class_of = |ch: char| {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            Class::Word
        } else if ch.is_whitespace() {
            Class::Space
        } else {
            Class::Punct
        }
    };

    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut current_class: Option<Class> = None;

    for ch in text.chars() {
        let class = class_of(ch);
        if class == Class::Punct {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            tokens.push(ch.to_string());
            current_class = None;
            continue;
        }
        if current_class == Some(class) {
            current.push(ch);
        } else {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            current.push(ch);
            current_class = Some(class);
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(lines: &[&str]) -> Vec<FileDiff> {
        parse_git_diff(&format!("{}\n", lines.join("\n")))
    }

    #[test]
    fn parses_a_simple_modification() {
        let files = parse(&[
            "diff --git a/a.txt b/a.txt",
            "index 1111111..2222222 100644",
            "--- a/a.txt",
            "+++ b/a.txt",
            "@@ -1,3 +1,3 @@",
            " line one",
            "-old line",
            "+new line",
            " line three",
        ]);
        assert_eq!(files.len(), 1);
        let file = &files[0];
        assert_eq!(file.old_path.as_deref(), Some("a.txt"));
        assert_eq!(file.new_path.as_deref(), Some("a.txt"));
        assert_eq!(file.status, FileStatus::Modified);
        assert!(!file.binary);
        assert_eq!(file.hunks.len(), 1);
        let hunk = &file.hunks[0];
        assert_eq!(
            (
                hunk.old_start,
                hunk.old_count,
                hunk.new_start,
                hunk.new_count
            ),
            (1, 3, 1, 3)
        );
        assert_eq!(hunk.lines.len(), 4);
        assert_eq!(hunk.lines[1].kind, LineKind::Del);
        assert_eq!(hunk.lines[1].text, "old line");
        assert_eq!(count_changes(&file.hunks).additions, 1);
        assert_eq!(count_changes(&file.hunks).deletions, 1);
    }

    #[test]
    fn omits_count_in_hunk_header_means_one() {
        let files = parse(&[
            "diff --git a/one.txt b/one.txt",
            "--- a/one.txt",
            "+++ b/one.txt",
            "@@ -7 +9 @@",
            "-a",
            "+b",
        ]);
        let hunk = &files[0].hunks[0];
        assert_eq!((hunk.old_start, hunk.old_count), (7, 1));
        assert_eq!((hunk.new_start, hunk.new_count), (9, 1));
    }

    #[test]
    fn detects_added_and_deleted_files() {
        let added = parse(&[
            "diff --git a/added.txt b/added.txt",
            "new file mode 100644",
            "index 0000000..3333333",
            "--- /dev/null",
            "+++ b/added.txt",
            "@@ -0,0 +1,2 @@",
            "+first",
            "+second",
        ]);
        assert_eq!(added[0].status, FileStatus::Added);
        // `/dev/null` yields a null header path, which the reference treats as
        // "no override": the path from `diff --git` survives on both sides.
        assert_eq!(added[0].old_path.as_deref(), Some("added.txt"));
        assert_eq!(added[0].new_path.as_deref(), Some("added.txt"));

        let deleted = parse(&[
            "diff --git a/gone.txt b/gone.txt",
            "deleted file mode 100644",
            "--- a/gone.txt",
            "+++ /dev/null",
            "@@ -1 +0,0 @@",
            "-only line",
        ]);
        assert_eq!(deleted[0].status, FileStatus::Deleted);
        assert_eq!(deleted[0].old_path.as_deref(), Some("gone.txt"));
        assert_eq!(deleted[0].new_path.as_deref(), Some("gone.txt"));
    }

    #[test]
    fn unquotes_c_style_paths_but_leaves_octal_escapes_alone() {
        let files = parse(&[
            r#"diff --git "a/tab\tinside.txt" "b/tab\tinside.txt""#,
            "new file mode 100644",
            "--- /dev/null",
            r#"+++ "b/tab\tinside.txt""#,
            "@@ -0,0 +1 @@",
            "+tabbed",
        ]);
        assert_eq!(files[0].new_path.as_deref(), Some("tab\tinside.txt"));

        let octal = parse(&[
            r#"diff --git "a/\344\270\255.txt" "b/\344\270\255.txt""#,
            "--- /dev/null",
            r#"+++ "b/\344\270\255.txt""#,
            "@@ -0,0 +1 @@",
            "+cjk",
        ]);
        assert_eq!(octal[0].new_path.as_deref(), Some(r"\344\270\255.txt"));
    }

    #[test]
    fn detects_renames_and_rename_status_from_paths() {
        let pure = parse(&[
            "diff --git a/old name.txt b/new name.txt",
            "similarity index 100%",
            "rename from old name.txt",
            "rename to new name.txt",
        ]);
        assert_eq!(pure[0].status, FileStatus::Renamed);
        assert_eq!(pure[0].old_path.as_deref(), Some("old name.txt"));
        assert_eq!(pure[0].new_path.as_deref(), Some("new name.txt"));
        assert!(pure[0].hunks.is_empty());

        let implicit = parse(&[
            "diff --git a/old.txt b/new.txt",
            "index 1..2 100644",
            "--- a/old.txt",
            "+++ b/new.txt",
            "@@ -1 +1 @@",
            "-x",
            "+y",
        ]);
        assert_eq!(implicit[0].status, FileStatus::Renamed);
    }

    #[test]
    fn detects_binary_files_two_ways() {
        let text_form = parse(&[
            "diff --git a/blob.bin b/blob.bin",
            "index 7777777..8888888 100644",
            "Binary files a/blob.bin and b/blob.bin differ",
        ]);
        assert!(text_form[0].binary);
        assert!(text_form[0].hunks.is_empty());

        let patch_form = parse(&[
            "diff --git a/patch.bin b/patch.bin",
            "GIT binary patch",
            "literal 4",
            "LcmZQzU|?Vb00RI3",
        ]);
        assert!(patch_form[0].binary);
    }

    #[test]
    fn mode_only_change_has_no_hunks() {
        let files = parse(&[
            "diff --git a/script.sh b/script.sh",
            "old mode 100644",
            "new mode 100755",
        ]);
        assert_eq!(files[0].status, FileStatus::Modified);
        assert!(files[0].hunks.is_empty());
        let counts = count_changes(&files[0].hunks);
        assert_eq!((counts.additions, counts.deletions), (0, 0));
    }

    #[test]
    fn no_newline_marker_is_attached_to_the_previous_line() {
        let files = parse(&[
            "diff --git a/nonl.txt b/nonl.txt",
            "--- a/nonl.txt",
            "+++ b/nonl.txt",
            "@@ -1 +1 @@",
            "-old tail",
            "\\ No newline at end of file",
            "+new tail",
            "\\ No newline at end of file",
        ]);
        let lines = &files[0].hunks[0].lines;
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "old tail\n\\ No newline at end of file");
        assert_eq!(lines[1].text, "new tail\n\\ No newline at end of file");
        assert!(lines[0].text.contains("\n\\"));
    }

    #[test]
    fn parses_multiple_files_in_one_patch() {
        let files = parse(&[
            "diff --git a/one.txt b/one.txt",
            "--- a/one.txt",
            "+++ b/one.txt",
            "@@ -1 +1 @@",
            "-a",
            "+b",
            "diff --git a/two.txt b/two.txt",
            "new file mode 100644",
            "--- /dev/null",
            "+++ b/two.txt",
            "@@ -0,0 +1 @@",
            "+c",
        ]);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].new_path.as_deref(), Some("one.txt"));
        assert_eq!(files[1].status, FileStatus::Added);
        assert_eq!(files[1].new_path.as_deref(), Some("two.txt"));
    }

    #[test]
    fn tolerates_empty_and_unknown_input() {
        assert!(parse_git_diff("").is_empty());
        assert!(parse(&["this is not a patch", "", "and has no diff header"]).is_empty());
        let unknown_metadata = parse(&[
            "diff --git a/x b/x",
            "index 1..2 100644",
            "some future header",
            "--- a/x",
            "+++ b/x",
            "@@ -1 +1 @@",
            "?stray",
            "-a",
            "+b",
        ]);
        assert_eq!(unknown_metadata[0].hunks[0].lines.len(), 2);
    }

    #[test]
    fn combined_merge_patches_are_ignored() {
        let files = parse(&[
            "diff --cc merge.txt",
            "@@@ -1,1 -1,1 +1,1 @@@",
            "- old",
            " +new",
        ]);
        assert!(files.is_empty());
    }

    #[test]
    fn side_by_side_pairs_deletions_with_additions() {
        let files = parse(&[
            "diff --git a/pair.txt b/pair.txt",
            "--- a/pair.txt",
            "+++ b/pair.txt",
            "@@ -1,4 +1,3 @@",
            "-old one",
            "-old two",
            "+new one",
            "+new two",
            " context",
            "+extra",
        ]);
        let rows = to_side_by_side(&files[0].hunks);
        assert_eq!(rows.len(), 4);
        assert!(rows[0].paired);
        assert_eq!(rows[0].old_no, Some(1));
        assert_eq!(rows[0].old_text.as_deref(), Some("old one"));
        assert_eq!(rows[0].new_text.as_deref(), Some("new one"));
        assert!(rows[1].paired);
        assert_eq!(rows[1].old_no, Some(2));
        assert_eq!(rows[1].new_no, Some(2));
        assert!(!rows[2].paired);
        assert_eq!(rows[2].old_no, Some(3));
        assert_eq!(rows[2].new_no, Some(3));
        assert_eq!(
            rows[2].old_text.as_deref(),
            Some(" context".to_string().trim_start())
        );
        assert_eq!(rows[3].old_no, None);
        assert_eq!(rows[3].new_no, Some(4));
    }

    #[test]
    fn side_by_side_flushes_unpaired_deletions_at_hunk_end() {
        let files = parse(&[
            "diff --git a/x b/x",
            "--- a/x",
            "+++ b/x",
            "@@ -1,2 +1,1 @@",
            "-gone one",
            "-gone two",
            " keep",
        ]);
        let rows = to_side_by_side(&files[0].hunks);
        assert_eq!(rows.len(), 3);
        assert!(!rows[0].paired);
        assert_eq!(rows[0].old_no, Some(1));
        assert_eq!(rows[0].new_no, None);
        assert_eq!(rows[1].old_no, Some(2));
        assert_eq!(rows[2].old_no, Some(3));
        assert_eq!(rows[2].new_no, Some(1));
    }

    #[test]
    fn word_spans_only_highlight_the_changed_middle() {
        let spans = word_spans("const value = 1;", "const value = 2;").expect("spans");
        assert_eq!(spans.a_pre, "const value = ");
        assert_eq!(spans.a_mid, "1");
        assert_eq!(spans.a_suf, ";");
        assert_eq!(spans.b_mid, "2");

        let suffix_only = word_spans("start middle", "extra middle").expect("spans");
        assert_eq!(suffix_only.a_mid, "start");
        assert_eq!(suffix_only.a_suf, " middle");
        assert_eq!(suffix_only.b_mid, "extra");
    }

    #[test]
    fn word_spans_returns_none_when_nothing_useful_differs() {
        assert!(word_spans("same text", "same text").is_none());
        assert!(word_spans("", "text").is_none());
        assert!(word_spans("", "").is_none());

        // Whitespace runs are their own tokens, so a different run length is a
        // real change and stays highlightable.
        let spaces = word_spans("a  b", "a b").expect("spans");
        assert_eq!(spaces.a_mid, "  ");
        assert_eq!(spaces.b_mid, " ");
    }

    #[test]
    fn word_spans_treats_cjk_runs_as_single_tokens() {
        let spans = word_spans("中文内容甲", "中文内容乙").expect("spans");
        assert_eq!(spans.a_pre, "中文内容");
        assert_eq!(spans.a_mid, "甲");
        assert_eq!(spans.b_mid, "乙");
    }

    #[test]
    fn file_header_with_spaces_is_parsed_when_quoted() {
        let files = parse(&[
            r#"diff --git "a/with space.txt" "b/with space.txt""#,
            "--- /dev/null",
            r#"+++ "b/with space.txt""#,
            "@@ -0,0 +1 @@",
            "+x",
        ]);
        assert_eq!(files[0].new_path.as_deref(), Some("with space.txt"));
    }
}
