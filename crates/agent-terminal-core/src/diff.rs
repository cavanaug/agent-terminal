use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::elements::{Element, ElementKind};
use crate::snapshot::ScreenState;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRef {
    pub path: String,
    pub session_id: Option<String>,
    pub session_name: Option<String>,
    pub content_hash: Option<u64>,
    pub captured_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffSummary {
    pub rows_added: usize,
    pub rows_removed: usize,
    pub rows_changed: usize,
    pub elements_added: usize,
    pub elements_removed: usize,
    pub elements_changed: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowChange {
    pub row: u16,
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ElementChange {
    pub kind: String,
    pub row: u16,
    pub col: u16,
    pub before: Option<Element>,
    pub after: Option<Element>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotDiffResult {
    pub changed: bool,
    pub content_hash_changed: bool,
    pub before_snapshot: SnapshotRef,
    pub after_snapshot: SnapshotRef,
    pub summary: DiffSummary,
    pub row_changes: Vec<RowChange>,
    pub element_changes: Vec<ElementChange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoBaselineResult {
    pub reason: String,
    pub saved_snapshot: SnapshotRef,
}

pub fn compute_snapshot_diff(before: &ScreenState, after: &ScreenState) -> SnapshotDiffResult {
    let row_changes = diff_rows(before, after);
    let element_changes = diff_elements(before, after);
    let summary = DiffSummary {
        rows_added: row_changes
            .iter()
            .filter(|change| change.before.is_none() && change.after.is_some())
            .count(),
        rows_removed: row_changes
            .iter()
            .filter(|change| change.before.is_some() && change.after.is_none())
            .count(),
        rows_changed: row_changes.len(),
        elements_added: element_changes
            .iter()
            .filter(|change| change.before.is_none() && change.after.is_some())
            .count(),
        elements_removed: element_changes
            .iter()
            .filter(|change| change.before.is_some() && change.after.is_none())
            .count(),
        elements_changed: element_changes
            .iter()
            .filter(|change| change.before.is_some() && change.after.is_some())
            .count(),
    };

    SnapshotDiffResult {
        changed: !row_changes.is_empty() || !element_changes.is_empty(),
        content_hash_changed: before.content_hash != after.content_hash,
        before_snapshot: empty_snapshot_ref(before.content_hash),
        after_snapshot: empty_snapshot_ref(after.content_hash),
        summary,
        row_changes,
        element_changes,
    }
}

fn empty_snapshot_ref(content_hash: Option<u64>) -> SnapshotRef {
    SnapshotRef {
        path: String::new(),
        session_id: None,
        session_name: None,
        content_hash,
        captured_at: String::new(),
    }
}

fn diff_rows(before: &ScreenState, after: &ScreenState) -> Vec<RowChange> {
    let before_rows: BTreeMap<u16, String> = before
        .rows
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(|row| (row.r, row.t))
        .collect();
    let after_rows: BTreeMap<u16, String> = after
        .rows
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(|row| (row.r, row.t))
        .collect();

    let all_rows: BTreeSet<u16> = before_rows
        .keys()
        .chain(after_rows.keys())
        .copied()
        .collect();

    all_rows
        .into_iter()
        .filter_map(|row| {
            let before = before_rows.get(&row).cloned();
            let after = after_rows.get(&row).cloned();
            if before == after {
                None
            } else {
                Some(RowChange { row, before, after })
            }
        })
        .collect()
}

fn diff_elements(before: &ScreenState, after: &ScreenState) -> Vec<ElementChange> {
    let before_elements = index_elements(before.elements.clone().unwrap_or_default());
    let after_elements = index_elements(after.elements.clone().unwrap_or_default());
    let all_keys: BTreeSet<(u16, u16, &'static str)> = before_elements
        .keys()
        .chain(after_elements.keys())
        .cloned()
        .collect();

    all_keys
        .into_iter()
        .filter_map(|(row, col, kind)| {
            let before = before_elements.get(&(row, col, kind));
            let after = after_elements.get(&(row, col, kind));
            if elements_equivalent(before, after) {
                None
            } else {
                Some(ElementChange {
                    kind: kind.to_string(),
                    row,
                    col,
                    before: before.cloned(),
                    after: after.cloned(),
                })
            }
        })
        .collect()
}

fn index_elements(elements: Vec<Element>) -> BTreeMap<(u16, u16, &'static str), Element> {
    elements
        .into_iter()
        .map(|element| {
            (
                (
                    element.row,
                    element.col,
                    element_kind_name(element.kind),
                ),
                element,
            )
        })
        .collect()
}

fn elements_equivalent(before: Option<&Element>, after: Option<&Element>) -> bool {
    match (before, after) {
        (Some(before), Some(after)) => {
            before.kind == after.kind
                && before.row == after.row
                && before.col == after.col
                && before.width == after.width
                && before.text == after.text
                && before.focused == after.focused
                && before.checked == after.checked
        }
        (None, None) => true,
        _ => false,
    }
}

fn element_kind_name(kind: ElementKind) -> &'static str {
    match kind {
        ElementKind::Button => "button",
        ElementKind::Input => "input",
        ElementKind::Toggle => "toggle",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::{Element, ElementKind};
    use crate::snapshot::{CursorState, RowEntry, TerminalSize};

    fn state(rows: &[&str], elements: Vec<Element>, content_hash: Option<u64>) -> ScreenState {
        ScreenState {
            snapshot_id: 1,
            size: TerminalSize { cols: 80, rows: 24 },
            term: "xterm-256color".to_string(),
            cursor: CursorState {
                row: 0,
                col: 0,
                visible: true,
            },
            rows: Some(
                rows.iter()
                    .enumerate()
                    .map(|(r, t)| RowEntry {
                        r: r as u16,
                        t: (*t).to_string(),
                        spans: vec![],
                    })
                    .collect(),
            ),
            text: None,
            elements: Some(elements),
            content_hash,
            style_map: None,
            color_map: None,
        }
    }

    #[test]
    fn compute_snapshot_diff_reports_row_and_element_changes() {
        let before = state(
            &["status: idle", "[ ] enabled"],
            vec![Element::new(ElementKind::Toggle, 1, 0, 3, "[ ]".to_string(), 1.0)
                .with_checked(false)],
            Some(1),
        );
        let after = state(
            &["status: done", "[x] enabled"],
            vec![Element::new(ElementKind::Toggle, 1, 0, 3, "[x]".to_string(), 1.0)
                .with_checked(true)],
            Some(2),
        );

        let diff = compute_snapshot_diff(&before, &after);
        assert!(diff.changed);
        assert!(diff.content_hash_changed);
        assert_eq!(diff.summary.rows_changed, 2);
        assert_eq!(diff.summary.elements_changed, 1);
        assert_eq!(diff.row_changes.len(), 2);
        assert_eq!(diff.element_changes.len(), 1);
    }
}
