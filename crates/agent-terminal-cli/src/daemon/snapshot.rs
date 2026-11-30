//! Snapshot service: turn one [`Frame`] of a session into the requested
//! output format, and remember what was returned (the session's last
//! snapshot and `--elements` table).

use agent_terminal_core::elements::Element;
use agent_terminal_core::format::{
    filter_rows, render_ansi, render_text, RenderFeatures, RenderOptions, RowRange, SnapshotHeader,
};
use agent_terminal_core::protocol::{SnapshotFormat, SnapshotReply};
use agent_terminal_core::snapshot::{RowEntry, ScreenSnapshot, TerminalSize, SNAPSHOT_SCHEMA};

use crate::daemon::session::{Frame, FrameOptions, Session, SessionStatus};

/// What the client asked `snapshot` for.
#[derive(Debug, Clone, Copy)]
pub struct SnapshotRequest {
    pub format: SnapshotFormat,
    pub features: RenderFeatures,
    pub elements: bool,
    pub rows: Option<RowRange>,
    pub line_numbers: bool,
    pub header: bool,
    /// Also return the full snapshot (for `--save`).
    pub full: bool,
}

impl Default for SnapshotRequest {
    fn default() -> Self {
        Self {
            format: SnapshotFormat::Text,
            features: RenderFeatures::full(),
            elements: false,
            rows: None,
            line_numbers: false,
            header: true,
            full: false,
        }
    }
}

/// Identity of the snapshot being built.
#[derive(Debug, Clone)]
pub struct SnapshotMeta {
    pub session: String,
    pub term: String,
    pub snapshot_id: u64,
}

/// Read `session`, render it as requested, and record the (full) result as
/// the session's last snapshot.
pub fn capture(session: &Session, request: SnapshotRequest, snapshot_id: u64) -> SnapshotReply {
    let frame = session.frame(FrameOptions {
        features: (request.format == SnapshotFormat::Json).then_some(request.features),
        clusters: request.format == SnapshotFormat::Ansi,
        elements: request.elements,
    });
    let meta = SnapshotMeta {
        session: session.display_name().to_string(),
        term: session.term.clone(),
        snapshot_id,
    };
    let (reply, full) = build_reply(&frame, &meta, request);
    session.record_snapshot(full);
    reply
}

/// Read `session` in full and record it as the last snapshot. Returns the
/// previous last snapshot (the diff baseline) and the new one.
pub fn capture_for_diff(
    session: &Session,
    snapshot_id: u64,
) -> (Option<ScreenSnapshot>, ScreenSnapshot) {
    let current = capture_current(session, snapshot_id);
    let before = session.record_snapshot(current.clone());
    (before, current)
}

/// Read `session` in full without touching its snapshot memory.
pub fn capture_current(session: &Session, snapshot_id: u64) -> ScreenSnapshot {
    let frame = session.frame(FrameOptions::default());
    let meta = SnapshotMeta {
        session: session.display_name().to_string(),
        term: session.term.clone(),
        snapshot_id,
    };
    to_snapshot(&frame, &meta, &frame.rows, None)
}

/// Render `frame` for `request`. Returns the reply and the full snapshot
/// (all rows, full render, elements if detected) to remember.
pub fn build_reply(
    frame: &Frame,
    meta: &SnapshotMeta,
    request: SnapshotRequest,
) -> (SnapshotReply, ScreenSnapshot) {
    let full = to_snapshot(frame, meta, &frame.rows, None);
    let total = frame.size.rows;
    let opts = RenderOptions {
        line_numbers: request.line_numbers,
        rows: request.rows,
    };
    let header = request.header.then(|| SnapshotHeader {
        session: meta.session.clone(),
        size: terminal_size(frame),
        cursor: frame.cursor,
        hash: frame.hash.clone(),
        status: frame.status.label(),
    });

    let mut reply = SnapshotReply {
        format: request.format,
        content: None,
        snapshot: None,
        full: request.full.then(|| full.clone()),
    };
    match request.format {
        SnapshotFormat::Text | SnapshotFormat::Ansi => {
            let mut content = if request.format == SnapshotFormat::Text {
                render_text(&frame.rows, total, header.as_ref(), opts)
            } else {
                render_ansi(
                    frame.clusters.as_deref().unwrap_or_default(),
                    total,
                    header.as_ref(),
                    opts,
                    request.features,
                )
            };
            if let Some(elements) = frame.elements.as_ref().filter(|_| request.elements) {
                content.push_str(&render_element_lines(&select_elements(
                    elements,
                    request.rows,
                    total,
                )));
            }
            reply.content = Some(content);
        }
        SnapshotFormat::Json => {
            let rows = frame.rows_masked.as_ref().unwrap_or(&frame.rows);
            reply.snapshot = Some(to_snapshot(frame, meta, rows, request.rows));
        }
    }
    (reply, full)
}

fn terminal_size(frame: &Frame) -> TerminalSize {
    TerminalSize {
        cols: frame.size.cols,
        rows: frame.size.rows,
    }
}

/// A schema-1 snapshot of `frame` with `rows` (blank rows dropped) limited
/// to `range`.
fn to_snapshot(
    frame: &Frame,
    meta: &SnapshotMeta,
    rows: &[RowEntry],
    range: Option<RowRange>,
) -> ScreenSnapshot {
    let total = frame.size.rows;
    let (status, exit_code, signal) = match &frame.status {
        SessionStatus::Running => ("running", None, None),
        SessionStatus::Exited { code, signal, .. } => ("exited", *code, signal.clone()),
    };
    ScreenSnapshot {
        schema: SNAPSHOT_SCHEMA,
        session: meta.session.clone(),
        snapshot_id: meta.snapshot_id,
        size: terminal_size(frame),
        term: meta.term.clone(),
        status: status.to_string(),
        exit_code,
        signal,
        cursor: frame.cursor,
        hash: frame.hash.clone(),
        rows: filter_rows(rows.to_vec(), range, total, true),
        elements: frame
            .elements
            .as_ref()
            .map(|elements| select_elements(elements, range, total)),
    }
}

fn select_elements(elements: &[Element], range: Option<RowRange>, total: u16) -> Vec<Element> {
    let range = range.map_or(0..total, |r| r.resolve(total));
    elements
        .iter()
        .filter(|e| range.contains(&e.row))
        .cloned()
        .collect()
}

/// `--elements` in text/ansi output: one `# @eN kind row,col …` line each.
fn render_element_lines(elements: &[Element]) -> String {
    if elements.is_empty() {
        return "# elements: none\n".to_string();
    }
    let mut out = String::new();
    for e in elements {
        let kind = serde_json::to_value(e.kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        out.push_str(&format!(
            "# @{} {} {},{} w={} {:?}",
            e.ref_id, kind, e.row, e.col, e.width, e.text
        ));
        if e.focused {
            out.push_str(" focused");
        }
        match e.checked {
            Some(true) => out.push_str(" checked"),
            Some(false) => out.push_str(" unchecked"),
            None => {}
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_terminal_core::elements::ElementKind;
    use agent_terminal_core::snapshot::{CursorState, SpanEntry, SpanStyle};
    use chrono::Utc;

    use crate::daemon::pty::TermSize;

    fn row(r: u16, t: &str, bold: bool) -> RowEntry {
        RowEntry {
            r,
            t: t.into(),
            spans: if bold {
                vec![SpanEntry {
                    c: 0,
                    l: t.len() as u16,
                    s: SpanStyle {
                        b: Some(true),
                        ..Default::default()
                    },
                }]
            } else {
                vec![]
            },
        }
    }

    fn frame(status: SessionStatus) -> Frame {
        let texts = ["$ ls", "", "file [OK]", "", "", ""];
        let mut button = Element::new(ElementKind::Button, 2, 5, 4, "[OK]".into(), 0.8);
        button.ref_id = "e1".into();
        Frame {
            status,
            size: TermSize { cols: 20, rows: 6 },
            cursor: CursorState {
                row: 0,
                col: 4,
                visible: true,
            },
            hash: "00000000000000ab".into(),
            rows: texts
                .iter()
                .enumerate()
                .map(|(r, t)| row(r as u16, t, r == 2))
                .collect(),
            rows_masked: Some(
                texts
                    .iter()
                    .enumerate()
                    .map(|(r, t)| row(r as u16, t, false))
                    .collect(),
            ),
            clusters: None,
            elements: Some(vec![button]),
        }
    }

    fn meta() -> SnapshotMeta {
        SnapshotMeta {
            session: "sh".into(),
            term: "xterm-256color".into(),
            snapshot_id: 7,
        }
    }

    #[test]
    fn text_has_header_rows_and_element_lines() {
        let (reply, full) = build_reply(
            &frame(SessionStatus::Running),
            &meta(),
            SnapshotRequest {
                elements: true,
                ..Default::default()
            },
        );
        assert_eq!(
            reply.content.unwrap(),
            "# session=sh size=20x6 cursor=0,4 visible hash=00000000000000ab status=running\n\
             $ ls\n\nfile [OK]\n# @e1 button 2,5 w=4 \"[OK]\"\n"
        );
        assert!(reply.snapshot.is_none() && reply.full.is_none());
        assert_eq!(full.rows.len(), 2, "blank rows omitted");
        assert_eq!(full.elements.unwrap().len(), 1);
    }

    #[test]
    fn text_rows_line_numbers_and_no_header() {
        let (reply, _) = build_reply(
            &frame(SessionStatus::Running),
            &meta(),
            SnapshotRequest {
                rows: Some(RowRange::parse("2:").unwrap()),
                line_numbers: true,
                header: false,
                ..Default::default()
            },
        );
        assert_eq!(reply.content.unwrap(), " 2│file [OK]\n");
    }

    #[test]
    fn json_omits_blank_rows_masks_render_and_filters_range() {
        let (reply, full) = build_reply(
            &frame(SessionStatus::Running),
            &meta(),
            SnapshotRequest {
                format: SnapshotFormat::Json,
                features: RenderFeatures::text_only(),
                rows: Some(RowRange::parse("1:").unwrap()),
                full: true,
                ..Default::default()
            },
        );
        let snap = reply.snapshot.unwrap();
        assert_eq!(snap.schema, 1);
        assert_eq!(snap.session, "sh");
        assert_eq!(snap.snapshot_id, 7);
        assert_eq!(snap.hash, "00000000000000ab");
        assert_eq!(snap.rows.len(), 1);
        assert_eq!(snap.rows[0].r, 2);
        assert!(snap.rows[0].spans.is_empty(), "--render text drops spans");
        assert!(snap.elements.is_some());
        let saved = reply.full.unwrap();
        assert_eq!(saved, full);
        assert_eq!(saved.rows.len(), 2);
        assert!(!saved.rows[1].spans.is_empty(), "full render keeps spans");
        let json = serde_json::to_value(&snap).unwrap();
        assert!(json.get("exit_code").is_none());
    }

    #[test]
    fn exited_status_in_header_and_json() {
        let exited = SessionStatus::Exited {
            code: Some(0),
            signal: None,
            at: Utc::now(),
        };
        let (reply, full) = build_reply(&frame(exited), &meta(), SnapshotRequest::default());
        assert!(reply
            .content
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .ends_with("status=exited(0)"));
        assert_eq!(full.status, "exited");
        assert_eq!(full.exit_code, Some(0));
    }
}
