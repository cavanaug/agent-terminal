//! Screen diffs (`agent-terminal diff`).
//!
//! A line diff (Myers, via the `similar` crate) over the row texts of two
//! [`ScreenSnapshot`]s, plus cursor movement and rows whose text is equal but
//! whose style spans changed. Row numbers are 0-based screen rows.

use serde::{Deserialize, Serialize};
use similar::{capture_diff_slices, group_diff_ops, Algorithm, DiffTag};

use crate::snapshot::{CursorState, ScreenSnapshot};

/// Unchanged rows shown around each change.
pub const CONTEXT_ROWS: usize = 3;

/// Message for a live diff that had no baseline to compare against.
pub const NO_BASELINE_MESSAGE: &str = "no previous snapshot; baseline recorded";

/// What happened to a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LineOp {
    #[serde(rename = "-")]
    Removed,
    #[serde(rename = "+")]
    Added,
    #[serde(rename = " ")]
    Context,
}

impl LineOp {
    fn symbol(self) -> char {
        match self {
            LineOp::Removed => '-',
            LineOp::Added => '+',
            LineOp::Context => ' ',
        }
    }
}

/// One row in a hunk. `r` is the before-row for removals and the after-row
/// otherwise.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    pub op: LineOp,
    pub r: u16,
    pub t: String,
}

/// A group of changed rows with surrounding context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hunk {
    pub before_start: usize,
    pub before_len: usize,
    pub after_start: usize,
    pub after_len: usize,
    pub lines: Vec<DiffLine>,
}

/// Result of comparing two screens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenDiff {
    /// `null` when there was no baseline to compare against.
    pub changed: Option<bool>,
    pub before_hash: Option<String>,
    pub after_hash: String,
    pub hunks: Vec<Hunk>,
    pub cursor_moved: bool,
    /// After-rows whose text is unchanged but whose style spans changed.
    pub style_changed_rows: Vec<u16>,
    /// What the screen was compared against: `last` (the session's last
    /// returned snapshot), a file path, or `null` if there was none.
    pub baseline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Cursor before/after, for the text rendering.
    #[serde(skip)]
    pub cursor: Option<(CursorState, CursorState)>,
}

impl ScreenDiff {
    /// A live diff with nothing to compare against; `after` is now the baseline.
    #[must_use]
    pub fn no_baseline(after: &ScreenSnapshot) -> Self {
        Self {
            changed: None,
            before_hash: None,
            after_hash: after.hash.clone(),
            hunks: Vec::new(),
            cursor_moved: false,
            style_changed_rows: Vec::new(),
            baseline: None,
            message: Some(NO_BASELINE_MESSAGE.to_string()),
            cursor: None,
        }
    }

    /// Unified-diff-like text: `@@ -a,b +c,d @@` hunks over row text, then
    /// `# cursor R,C -> R,C` if it moved and `# style changed rows: …`.
    /// Empty when nothing changed.
    #[must_use]
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        if let Some(message) = &self.message {
            out.push_str(&format!("# {message}\n"));
        }
        for hunk in &self.hunks {
            out.push_str(&format!(
                "@@ -{},{} +{},{} @@\n",
                hunk.before_start, hunk.before_len, hunk.after_start, hunk.after_len
            ));
            for line in &hunk.lines {
                out.push(line.op.symbol());
                out.push_str(&line.t);
                out.push('\n');
            }
        }
        if self.cursor_moved {
            if let Some((from, to)) = self.cursor {
                out.push_str(&format!(
                    "# cursor {},{} -> {},{}\n",
                    from.row, from.col, to.row, to.col
                ));
            }
        }
        if !self.style_changed_rows.is_empty() {
            let rows: Vec<String> = self
                .style_changed_rows
                .iter()
                .map(ToString::to_string)
                .collect();
            out.push_str(&format!("# style changed rows: {}\n", rows.join(",")));
        }
        out
    }
}

/// One past the last non-blank row (text or spans) of `snapshot`.
fn used_rows(snapshot: &ScreenSnapshot) -> usize {
    snapshot
        .rows
        .iter()
        .filter(|r| !r.t.is_empty() || !r.spans.is_empty())
        .map(|r| r.r as usize + 1)
        .max()
        .unwrap_or(0)
}

/// Compare two screens. `baseline` names what `before` is (see
/// [`ScreenDiff::baseline`]).
#[must_use]
pub fn diff_screens(
    before: &ScreenSnapshot,
    after: &ScreenSnapshot,
    baseline: impl Into<String>,
) -> ScreenDiff {
    // Rows below the last non-blank row of either screen are noise.
    let used = used_rows(before).max(used_rows(after));
    let mut old = before.row_texts();
    let mut new = after.row_texts();
    let mut old_spans = before.row_spans();
    let mut new_spans = after.row_spans();
    old.truncate(used);
    new.truncate(used);
    old_spans.truncate(used);
    new_spans.truncate(used);

    let ops = capture_diff_slices(Algorithm::Myers, &old, &new);

    let mut style_changed_rows = Vec::new();
    for op in &ops {
        if op.tag() == DiffTag::Equal {
            for (o, n) in op.old_range().zip(op.new_range()) {
                if old_spans[o] != new_spans[n] {
                    style_changed_rows.push(n as u16);
                }
            }
        }
    }

    let hunks: Vec<Hunk> = group_diff_ops(ops, CONTEXT_ROWS)
        .into_iter()
        .map(|group| {
            let first = &group[0];
            let last = &group[group.len() - 1];
            let before_start = first.old_range().start;
            let after_start = first.new_range().start;
            let mut lines = Vec::new();
            for op in &group {
                let (tag, old_range, new_range) = op.as_tag_tuple();
                match tag {
                    DiffTag::Equal => lines.extend(new_range.map(|n| DiffLine {
                        op: LineOp::Context,
                        r: n as u16,
                        t: new[n].to_string(),
                    })),
                    DiffTag::Delete | DiffTag::Insert | DiffTag::Replace => {
                        lines.extend(old_range.map(|o| DiffLine {
                            op: LineOp::Removed,
                            r: o as u16,
                            t: old[o].to_string(),
                        }));
                        lines.extend(new_range.map(|n| DiffLine {
                            op: LineOp::Added,
                            r: n as u16,
                            t: new[n].to_string(),
                        }));
                    }
                }
            }
            Hunk {
                before_start,
                before_len: last.old_range().end - before_start,
                after_start,
                after_len: last.new_range().end - after_start,
                lines,
            }
        })
        .collect();

    let cursor_moved =
        (before.cursor.row, before.cursor.col) != (after.cursor.row, after.cursor.col);
    let changed = before.hash != after.hash
        || !hunks.is_empty()
        || cursor_moved
        || !style_changed_rows.is_empty();

    ScreenDiff {
        changed: Some(changed),
        before_hash: Some(before.hash.clone()),
        after_hash: after.hash.clone(),
        hunks,
        cursor_moved,
        style_changed_rows,
        baseline: Some(baseline.into()),
        message: None,
        cursor: Some((before.cursor, after.cursor)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::{RowEntry, SpanEntry, SpanStyle, TerminalSize, SNAPSHOT_SCHEMA};

    fn snap(rows: &[&str], cursor: (u16, u16), hash: &str) -> ScreenSnapshot {
        ScreenSnapshot {
            schema: SNAPSHOT_SCHEMA,
            session: "s".into(),
            snapshot_id: 1,
            size: TerminalSize { cols: 20, rows: 12 },
            term: "xterm-256color".into(),
            status: "running".into(),
            exit_code: None,
            signal: None,
            cursor: CursorState {
                row: cursor.0,
                col: cursor.1,
                visible: true,
            },
            hash: hash.into(),
            rows: rows
                .iter()
                .enumerate()
                .filter(|(_, t)| !t.is_empty())
                .map(|(r, t)| RowEntry {
                    r: r as u16,
                    t: (*t).into(),
                    spans: vec![],
                })
                .collect(),
            elements: None,
        }
    }

    #[test]
    fn identical_screens_have_no_hunks() {
        let a = snap(&["a", "b"], (0, 0), "1");
        let d = diff_screens(&a, &a.clone(), "last");
        assert_eq!(d.changed, Some(false));
        assert!(d.hunks.is_empty());
        assert_eq!(d.render_text(), "");
    }

    #[test]
    fn changed_row_yields_one_hunk_with_context() {
        let before = snap(&["r0", "r1", "r2", "r3", "old", "r5"], (0, 0), "1");
        let after = snap(&["r0", "r1", "r2", "r3", "new", "r5"], (0, 0), "2");
        let d = diff_screens(&before, &after, "last");
        assert_eq!(d.changed, Some(true));
        assert_eq!(d.hunks.len(), 1);
        let h = &d.hunks[0];
        assert_eq!((h.before_start, h.after_start), (1, 1));
        let ops: Vec<(LineOp, u16, &str)> =
            h.lines.iter().map(|l| (l.op, l.r, l.t.as_str())).collect();
        assert!(ops.contains(&(LineOp::Removed, 4, "old")));
        assert!(ops.contains(&(LineOp::Added, 4, "new")));
        assert!(ops.contains(&(LineOp::Context, 3, "r3")));
        let text = d.render_text();
        assert!(text.starts_with("@@ -1,"), "{text}");
        assert!(text.contains("\n-old\n+new\n"), "{text}");
    }

    #[test]
    fn blank_tail_rows_are_not_context() {
        let before = snap(&["$"], (0, 1), "1");
        let after = snap(&["$ ls", "a.txt"], (1, 5), "2");
        let d = diff_screens(&before, &after, "last");
        assert_eq!(d.hunks.len(), 1);
        let h = &d.hunks[0];
        assert_eq!((h.before_len, h.after_len), (2, 2));
        let text = d.render_text();
        assert_eq!(
            text,
            "@@ -0,2 +0,2 @@\n-$\n-\n+$ ls\n+a.txt\n# cursor 0,1 -> 1,5\n"
        );
    }

    #[test]
    fn distant_changes_make_separate_hunks() {
        let mut b: Vec<&str> = vec!["x"; 12];
        let mut a = b.clone();
        b[0] = "top";
        a[0] = "TOP";
        b[11] = "bottom";
        a[11] = "BOTTOM";
        let d = diff_screens(&snap(&b, (0, 0), "1"), &snap(&a, (0, 0), "2"), "last");
        assert_eq!(d.hunks.len(), 2);
    }

    #[test]
    fn cursor_move_and_style_only_change_are_reported() {
        let before = snap(&["hello"], (0, 0), "1");
        let mut after = snap(&["hello"], (2, 3), "2");
        after.rows[0].spans.push(SpanEntry {
            c: 0,
            l: 5,
            s: SpanStyle {
                b: Some(true),
                ..Default::default()
            },
        });
        let d = diff_screens(&before, &after, "last");
        assert_eq!(d.changed, Some(true));
        assert!(d.hunks.is_empty());
        assert!(d.cursor_moved);
        assert_eq!(d.style_changed_rows, vec![0]);
        assert_eq!(
            d.render_text(),
            "# cursor 0,0 -> 2,3\n# style changed rows: 0\n"
        );
    }

    #[test]
    fn json_shape_matches_spec() {
        let d = diff_screens(
            &snap(&["a"], (0, 0), "1"),
            &snap(&["b"], (0, 0), "2"),
            "last",
        );
        let v = serde_json::to_value(&d).unwrap();
        assert_eq!(v["changed"], true);
        assert_eq!(v["before_hash"], "1");
        assert_eq!(v["after_hash"], "2");
        assert_eq!(v["cursor_moved"], false);
        assert_eq!(v["style_changed_rows"], serde_json::json!([]));
        let line = &v["hunks"][0]["lines"][0];
        assert_eq!(line["op"], "-");
        assert_eq!(line["r"], 0);
        assert_eq!(line["t"], "a");
        assert!(v.get("cursor").is_none());
        assert!(v.get("message").is_none());
    }

    #[test]
    fn no_baseline_has_null_changed_and_baseline() {
        let d = ScreenDiff::no_baseline(&snap(&["a"], (0, 0), "1"));
        let v = serde_json::to_value(&d).unwrap();
        assert_eq!(v["changed"], serde_json::Value::Null);
        assert_eq!(v["baseline"], serde_json::Value::Null);
        assert_eq!(v["message"], NO_BASELINE_MESSAGE);
        assert_eq!(d.render_text(), format!("# {NO_BASELINE_MESSAGE}\n"));
    }
}
