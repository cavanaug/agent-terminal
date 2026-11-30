use std::future::Future;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use agent_terminal_core::diff::{
    compute_snapshot_diff, NoBaselineResult, SnapshotDiffResult, SnapshotRef,
};
use agent_terminal_core::error::ApiError;
use agent_terminal_core::format::RenderFeatures;
use agent_terminal_core::protocol::SnapshotFormat;
use agent_terminal_core::snapshot::{CursorState, ScreenState, TerminalSize};
use chrono::Utc;
use tokio::sync::watch;

use crate::daemon::history::{
    LoadedSnapshot, SavedSnapshotRecord, SavedSnapshotRef, SnapshotHistory,
};
use crate::daemon::paths;
use crate::daemon::session::{
    next_change, SessionId, SessionManager, SessionMetadata, SessionStatus, SnapshotData,
    SnapshotOptions,
};
use crate::daemon::workspace::{detect_git_root, resolve_workspace, ResolvedWorkspace};

const DEFAULT_HISTORY_RETENTION: usize = 100;

pub trait SnapshotSessionStore: Send + Sync {
    fn resolve_session(
        &self,
        requested: Option<&str>,
    ) -> impl Future<Output = Result<SessionId, ApiError>> + Send;

    fn session_metadata(
        &self,
        session_id: &SessionId,
    ) -> impl Future<Output = Result<SessionMetadata, ApiError>> + Send;

    fn get_snapshot_data_with_options(
        &self,
        session_id: &SessionId,
        options: SnapshotOptions,
        render_features: RenderFeatures,
    ) -> impl Future<Output = Result<SnapshotData, ApiError>> + Send;

    fn next_snapshot_id(&self) -> u64;

    /// Change-generation receiver for the session.
    fn subscribe(&self, session_id: &SessionId) -> Result<watch::Receiver<u64>, ApiError>;

    /// Current lifecycle status of the session.
    fn status(&self, session_id: &SessionId) -> Result<SessionStatus, ApiError>;
}

impl SnapshotSessionStore for SessionManager {
    async fn resolve_session(&self, requested: Option<&str>) -> Result<SessionId, ApiError> {
        self.resolve_id(requested)
    }

    async fn session_metadata(&self, session_id: &SessionId) -> Result<SessionMetadata, ApiError> {
        SessionManager::session_metadata(self, session_id)
    }

    async fn get_snapshot_data_with_options(
        &self,
        session_id: &SessionId,
        options: SnapshotOptions,
        render_features: RenderFeatures,
    ) -> Result<SnapshotData, ApiError> {
        SessionManager::get_snapshot_data_with_options(self, session_id, options, render_features)
    }

    fn next_snapshot_id(&self) -> u64 {
        SessionManager::next_snapshot_id(self)
    }

    fn subscribe(&self, session_id: &SessionId) -> Result<watch::Receiver<u64>, ApiError> {
        SessionManager::subscribe(self, session_id)
    }

    fn status(&self, session_id: &SessionId) -> Result<SessionStatus, ApiError> {
        SessionManager::status(self, session_id)
    }
}

pub struct SnapshotService<'a, S> {
    sessions: &'a S,
    history_retention: usize,
}

impl<'a, S> SnapshotService<'a, S>
where
    S: SnapshotSessionStore,
{
    pub fn new(sessions: &'a S) -> Self {
        Self {
            sessions,
            history_retention: DEFAULT_HISTORY_RETENTION,
        }
    }

    pub async fn capture(
        &self,
        request: CaptureSnapshotRequest,
    ) -> Result<CapturedSnapshot, ApiError> {
        let session_id = self
            .sessions
            .resolve_session(request.session.as_deref())
            .await?;

        self.wait_for_snapshot(&session_id, &request).await?;

        let render_features = request.render_features;
        let format = request.format;
        let final_options = final_snapshot_options(format);
        // Status before the frame: an `exited` status guarantees the frame is final.
        let status = self.sessions.status(&session_id)?;
        let render_data = self
            .sessions
            .get_snapshot_data_with_options(&session_id, final_options, render_features)
            .await?;
        let screen_state = self.build_screen_state(&render_data);
        let metadata = self.sessions.session_metadata(&session_id).await?;
        let workspace = effective_workspace(request.workspace, &metadata.workspace)?;
        let saved = self.save_snapshot(&metadata, &workspace, &screen_state)?;

        Ok(CapturedSnapshot {
            screen_state,
            render_data,
            saved,
            workspace,
            metadata,
            status,
        })
    }

    pub async fn diff_live(
        &self,
        request: LiveSnapshotDiffRequest,
    ) -> Result<SnapshotDiffOutcome, ApiError> {
        let session_id = self
            .sessions
            .resolve_session(request.session.as_deref())
            .await?;
        let metadata = self.sessions.session_metadata(&session_id).await?;
        let workspace = effective_workspace(request.workspace, &metadata.workspace)?;
        let history = self.history_for(&workspace);

        let baseline_loaded = if let Some(path) = request.baseline.as_ref() {
            history.load_file(path)?
        } else {
            let session_key = metadata.name.as_deref().unwrap_or(metadata.id.0.as_str());
            match history.latest_for_session(session_key)? {
                Some(loaded) => loaded,
                None => {
                    let screen_state = self.capture_diff_screen_state(&session_id).await?;
                    let saved = self.save_snapshot_with_history(
                        &history,
                        &metadata,
                        &workspace,
                        &screen_state,
                    )?;
                    return Ok(SnapshotDiffOutcome::NoBaseline(NoBaselineResult {
                        reason: "No prior saved snapshot exists for this session in the resolved workspace"
                            .to_string(),
                        saved_snapshot: SnapshotRef {
                            path: saved.path.display().to_string(),
                            session_id: Some(metadata.id.to_string()),
                            session_name: metadata.name.clone(),
                            content_hash: screen_state.content_hash,
                            captured_at: saved.captured_at.to_rfc3339(),
                        },
                    }));
                }
            }
        };

        let screen_state = self.capture_diff_screen_state(&session_id).await?;
        let saved_after =
            self.save_snapshot_with_history(&history, &metadata, &workspace, &screen_state)?;
        let after_ref = SnapshotRef {
            path: saved_after.path.display().to_string(),
            session_id: Some(metadata.id.to_string()),
            session_name: metadata.name.clone(),
            content_hash: screen_state.content_hash,
            captured_at: saved_after.captured_at.to_rfc3339(),
        };

        let mut diff = compute_snapshot_diff(&baseline_loaded.record.snapshot, &screen_state);
        diff.before_snapshot = snapshot_ref_from_loaded(&baseline_loaded);
        diff.after_snapshot = after_ref;
        Ok(SnapshotDiffOutcome::Diff(diff))
    }

    pub fn diff_saved_files(
        &self,
        request: SavedSnapshotDiffRequest,
    ) -> Result<SnapshotDiffResult, ApiError> {
        let history = SnapshotHistory::new(PathBuf::new(), self.history_retention);
        let before_loaded = history.load_file(&request.before)?;
        let after_loaded = history.load_file(&request.after)?;
        let mut diff = compute_snapshot_diff(
            &before_loaded.record.snapshot,
            &after_loaded.record.snapshot,
        );
        diff.before_snapshot = snapshot_ref_from_loaded(&before_loaded);
        diff.after_snapshot = snapshot_ref_from_loaded(&after_loaded);
        Ok(diff)
    }

    /// Optionally block until the screen hash differs from `await_change`,
    /// then until it has been stable for `settle_ms`. Event-driven on the
    /// session's change notifications (plus a safety tick).
    async fn wait_for_snapshot(
        &self,
        session_id: &SessionId,
        request: &CaptureSnapshotRequest,
    ) -> Result<(), ApiError> {
        if request.await_change.is_none() && request.settle_ms == 0 {
            return Ok(());
        }
        let deadline = Instant::now() + Duration::from_millis(request.timeout_ms);
        let settle = Duration::from_millis(request.settle_ms);
        let mut changes = self.sessions.subscribe(session_id)?;

        if let Some(baseline_hash) = request.await_change {
            loop {
                changes.borrow_and_update();
                let status = self.sessions.status(session_id)?;
                if self.content_hash(session_id).await? != Some(baseline_hash) {
                    break;
                }
                if !status.is_running() {
                    return Err(ApiError::session_exited(
                        request.session.as_deref().unwrap_or("default"),
                        format!("{}; the screen can no longer change", status.describe()),
                    ));
                }
                if !next_change(&mut changes, deadline).await {
                    return Err(ApiError::timeout(
                        format!(
                            "Timeout after {}ms waiting for screen to change from hash {}",
                            request.timeout_ms, baseline_hash
                        ),
                        "Screen content did not change. The application may be idle or waiting for input.",
                    ));
                }
            }
        }

        if request.settle_ms > 0 {
            let mut seen = *changes.borrow_and_update();
            let mut last_hash = self.content_hash(session_id).await?;
            let mut stable_since = Instant::now();
            loop {
                let stable_at = stable_since + settle;
                if Instant::now() >= stable_at {
                    break;
                }
                if Instant::now() >= deadline {
                    return Err(ApiError::timeout(
                        format!(
                            "Timeout after {}ms waiting for screen to stabilize for {}ms (last hash: {:?})",
                            request.timeout_ms, request.settle_ms, last_hash
                        ),
                        "Screen kept changing. Try increasing --timeout or --settle.",
                    ));
                }
                // Sleep until the screen would count as settled, a change
                // arrives, or the overall deadline - whichever is first.
                next_change(&mut changes, stable_at.min(deadline)).await;
                let generation = *changes.borrow_and_update();
                if generation != seen {
                    seen = generation;
                    let hash = self.content_hash(session_id).await?;
                    if hash != last_hash {
                        last_hash = hash;
                        stable_since = Instant::now();
                    }
                }
            }
        }

        Ok(())
    }

    async fn content_hash(&self, session_id: &SessionId) -> Result<Option<u64>, ApiError> {
        let options = SnapshotOptions {
            with_content_hash: true,
            ..SnapshotOptions::default()
        };
        Ok(self
            .sessions
            .get_snapshot_data_with_options(session_id, options, RenderFeatures::text_only())
            .await?
            .content_hash)
    }

    async fn capture_diff_screen_state(
        &self,
        session_id: &SessionId,
    ) -> Result<ScreenState, ApiError> {
        let data = self
            .sessions
            .get_snapshot_data_with_options(
                session_id,
                SnapshotOptions {
                    with_elements: true,
                    with_content_hash: true,
                    with_rows: true,
                    with_clusters: false,
                },
                RenderFeatures::full(),
            )
            .await?;
        Ok(self.build_screen_state(&data))
    }

    fn build_screen_state(&self, snapshot: &SnapshotData) -> ScreenState {
        let (cursor_row, cursor_col) = snapshot.cursor_pos;
        ScreenState {
            snapshot_id: self.sessions.next_snapshot_id(),
            size: TerminalSize {
                cols: snapshot.size.cols,
                rows: snapshot.size.rows,
            },
            term: snapshot.term.clone(),
            cursor: CursorState {
                row: cursor_row,
                col: cursor_col,
                visible: snapshot.cursor_visible,
            },
            rows: snapshot.rows.clone(),
            elements: snapshot.elements.clone(),
            content_hash: snapshot.content_hash,
        }
    }

    fn history_for(&self, workspace: &ResolvedWorkspace) -> SnapshotHistory {
        SnapshotHistory::new(paths::history_root(&workspace.root), self.history_retention)
    }

    fn save_snapshot(
        &self,
        metadata: &SessionMetadata,
        workspace: &ResolvedWorkspace,
        screen_state: &ScreenState,
    ) -> Result<SavedSnapshotRef, ApiError> {
        let history = self.history_for(workspace);
        self.save_snapshot_with_history(&history, metadata, workspace, screen_state)
    }

    fn save_snapshot_with_history(
        &self,
        history: &SnapshotHistory,
        metadata: &SessionMetadata,
        workspace: &ResolvedWorkspace,
        screen_state: &ScreenState,
    ) -> Result<SavedSnapshotRef, ApiError> {
        history.save(SavedSnapshotRecord {
            session_id: metadata.id.to_string(),
            session_name: metadata.name.clone(),
            workspace_root: workspace.root.display().to_string(),
            anchor_cwd: workspace.anchor.display().to_string(),
            captured_at: Utc::now(),
            content_hash: screen_state.content_hash,
            snapshot: screen_state.clone(),
        })
    }
}

pub struct CaptureSnapshotRequest {
    pub session: Option<String>,
    pub workspace: Option<PathBuf>,
    pub format: SnapshotFormat,
    pub render_features: RenderFeatures,
    pub await_change: Option<u64>,
    pub settle_ms: u64,
    pub timeout_ms: u64,
}

#[allow(dead_code)]
pub struct CapturedSnapshot {
    pub screen_state: ScreenState,
    pub render_data: SnapshotData,
    pub saved: SavedSnapshotRef,
    pub workspace: ResolvedWorkspace,
    pub metadata: SessionMetadata,
    pub status: SessionStatus,
}

pub struct LiveSnapshotDiffRequest {
    pub session: Option<String>,
    pub workspace: Option<PathBuf>,
    pub baseline: Option<PathBuf>,
}

pub struct SavedSnapshotDiffRequest {
    pub before: PathBuf,
    pub after: PathBuf,
}

pub enum SnapshotDiffOutcome {
    Diff(SnapshotDiffResult),
    NoBaseline(NoBaselineResult),
}

fn final_snapshot_options(format: SnapshotFormat) -> SnapshotOptions {
    SnapshotOptions {
        with_elements: matches!(format, SnapshotFormat::Json),
        with_content_hash: true,
        with_rows: matches!(format, SnapshotFormat::Json),
        with_clusters: matches!(format, SnapshotFormat::Ansi),
    }
}

fn effective_workspace(
    workspace: Option<PathBuf>,
    session_workspace: &ResolvedWorkspace,
) -> Result<ResolvedWorkspace, ApiError> {
    if let Some(dir) = workspace {
        resolve_workspace(Some(dir), session_workspace.anchor.clone(), detect_git_root)
    } else {
        Ok(session_workspace.clone())
    }
}

fn snapshot_ref_from_loaded(loaded: &LoadedSnapshot) -> SnapshotRef {
    SnapshotRef {
        path: loaded.path.display().to_string(),
        session_id: Some(loaded.record.session_id.clone()),
        session_name: loaded.record.session_name.clone(),
        content_hash: loaded.record.content_hash,
        captured_at: loaded.record.captured_at.to_rfc3339(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex;

    use agent_terminal_core::format::RenderFeatures;
    use agent_terminal_core::protocol::SnapshotFormat;
    use agent_terminal_core::snapshot::RowEntry;
    use tempfile::tempdir;

    use super::*;
    use crate::daemon::pty::TermSize;
    use crate::daemon::session::{SessionId, SessionMetadata, SnapshotData, SnapshotOptions};
    use crate::daemon::workspace::ResolvedWorkspace;

    struct FakeSessions {
        metadata: SessionMetadata,
        snapshots: Mutex<VecDeque<SnapshotData>>,
        next_snapshot_id: AtomicU64,
        requested_options: Mutex<Vec<SnapshotOptions>>,
        changes: watch::Sender<u64>,
    }

    impl FakeSessions {
        fn new(root: PathBuf, snapshots: Vec<SnapshotData>) -> Self {
            let session_id = SessionId::from("session-1");
            Self {
                metadata: SessionMetadata {
                    id: session_id,
                    name: Some("shell".to_string()),
                    workspace: ResolvedWorkspace {
                        root: root.clone(),
                        anchor: root,
                    },
                },
                snapshots: Mutex::new(snapshots.into()),
                next_snapshot_id: AtomicU64::new(1),
                requested_options: Mutex::new(Vec::new()),
                changes: watch::channel(0).0,
            }
        }

        fn requested_options(&self) -> Vec<SnapshotOptions> {
            self.requested_options.lock().expect("options lock").clone()
        }
    }

    impl SnapshotSessionStore for FakeSessions {
        async fn resolve_session(&self, _requested: Option<&str>) -> Result<SessionId, ApiError> {
            Ok(self.metadata.id.clone())
        }

        async fn session_metadata(
            &self,
            _session_id: &SessionId,
        ) -> Result<SessionMetadata, ApiError> {
            Ok(self.metadata.clone())
        }

        async fn get_snapshot_data_with_options(
            &self,
            _session_id: &SessionId,
            options: SnapshotOptions,
            _render_features: RenderFeatures,
        ) -> Result<SnapshotData, ApiError> {
            self.requested_options
                .lock()
                .expect("options lock")
                .push(options);
            let mut queue = self.snapshots.lock().expect("snapshots lock");
            let next = queue
                .pop_front()
                .ok_or_else(|| ApiError::internal("no fake snapshot available"));
            if !queue.is_empty() {
                self.changes.send_modify(|g| *g += 1);
            }
            next
        }

        fn next_snapshot_id(&self) -> u64 {
            self.next_snapshot_id.fetch_add(1, Ordering::SeqCst)
        }

        fn subscribe(&self, _session_id: &SessionId) -> Result<watch::Receiver<u64>, ApiError> {
            Ok(self.changes.subscribe())
        }

        fn status(&self, _session_id: &SessionId) -> Result<SessionStatus, ApiError> {
            Ok(SessionStatus::Running)
        }
    }

    fn snapshot(text: &str, hash: u64) -> SnapshotData {
        SnapshotData {
            text: text.to_string(),
            cursor_pos: (0, 0),
            cursor_visible: true,
            size: TermSize { cols: 80, rows: 24 },
            term: "xterm-256color".to_string(),
            elements: Some(vec![]),
            content_hash: Some(hash),
            rows: Some(vec![RowEntry {
                r: 0,
                t: text.to_string(),
                spans: vec![],
            }]),
            clusters: None,
        }
    }

    #[tokio::test]
    async fn capture_waits_for_change_and_saves_in_workspace_override() {
        let session_root = tempdir().expect("session root");
        let override_root = tempdir().expect("override root");
        let sessions = FakeSessions::new(
            session_root.path().to_path_buf(),
            vec![
                snapshot("before", 1),
                snapshot("after", 2),
                snapshot("after", 2),
            ],
        );
        let service = SnapshotService::new(&sessions);

        let captured = service
            .capture(CaptureSnapshotRequest {
                session: Some("shell".to_string()),
                workspace: Some(override_root.path().to_path_buf()),
                format: SnapshotFormat::Json,
                render_features: RenderFeatures::text_only(),
                await_change: Some(1),
                settle_ms: 0,
                timeout_ms: 500,
            })
            .await
            .expect("capture succeeds");

        assert_eq!(captured.screen_state.content_hash, Some(2));
        assert_eq!(
            captured.workspace.root,
            override_root.path().canonicalize().unwrap()
        );
        assert!(captured
            .saved
            .path
            .starts_with(override_root.path().join(".agent-terminal/snapshots")));

        let options = sessions.requested_options();
        assert!(options[0].with_content_hash);
        assert!(!options[0].with_rows);
        assert!(options[2].with_rows);
        assert!(options[2].with_elements);
    }

    #[tokio::test]
    async fn diff_live_returns_no_baseline_after_saving_current_snapshot() {
        let root = tempdir().expect("root");
        let sessions = FakeSessions::new(root.path().to_path_buf(), vec![snapshot("current", 10)]);
        let service = SnapshotService::new(&sessions);

        let outcome = service
            .diff_live(LiveSnapshotDiffRequest {
                session: Some("shell".to_string()),
                workspace: None,
                baseline: None,
            })
            .await
            .expect("diff succeeds");

        match outcome {
            SnapshotDiffOutcome::NoBaseline(result) => {
                assert_eq!(
                    result.reason,
                    "No prior saved snapshot exists for this session in the resolved workspace"
                );
                assert_eq!(result.saved_snapshot.content_hash, Some(10));
            }
            SnapshotDiffOutcome::Diff(_) => panic!("expected no baseline"),
        }
    }

    #[tokio::test]
    async fn diff_live_uses_explicit_baseline_file() {
        let root = tempdir().expect("root");
        let service_for_baseline_store =
            FakeSessions::new(root.path().to_path_buf(), vec![snapshot("before", 1)]);
        let service_for_baseline = SnapshotService::new(&service_for_baseline_store);
        let baseline = service_for_baseline
            .capture(CaptureSnapshotRequest {
                session: Some("shell".to_string()),
                workspace: None,
                format: SnapshotFormat::Json,
                render_features: RenderFeatures::full(),
                await_change: None,
                settle_ms: 0,
                timeout_ms: 500,
            })
            .await
            .expect("baseline capture");

        let service_store =
            FakeSessions::new(root.path().to_path_buf(), vec![snapshot("after", 2)]);
        let service = SnapshotService::new(&service_store);
        let outcome = service
            .diff_live(LiveSnapshotDiffRequest {
                session: Some("shell".to_string()),
                workspace: None,
                baseline: Some(baseline.saved.path),
            })
            .await
            .expect("diff succeeds");

        match outcome {
            SnapshotDiffOutcome::Diff(diff) => {
                assert!(diff.changed);
                assert_eq!(diff.summary.rows_changed, 1);
                assert_eq!(diff.row_changes[0].before.as_deref(), Some("before"));
                assert_eq!(diff.row_changes[0].after.as_deref(), Some("after"));
            }
            SnapshotDiffOutcome::NoBaseline(_) => panic!("expected diff"),
        }
    }

    #[tokio::test]
    async fn diff_saved_files_compares_two_saved_snapshots() {
        let root = tempdir().expect("root");
        let before_service_store =
            FakeSessions::new(root.path().to_path_buf(), vec![snapshot("before", 1)]);
        let before_service = SnapshotService::new(&before_service_store);
        let before = before_service
            .capture(CaptureSnapshotRequest {
                session: Some("shell".to_string()),
                workspace: None,
                format: SnapshotFormat::Json,
                render_features: RenderFeatures::full(),
                await_change: None,
                settle_ms: 0,
                timeout_ms: 500,
            })
            .await
            .expect("before capture");

        let after_service_store =
            FakeSessions::new(root.path().to_path_buf(), vec![snapshot("after", 2)]);
        let after_service = SnapshotService::new(&after_service_store);
        let after = after_service
            .capture(CaptureSnapshotRequest {
                session: Some("shell".to_string()),
                workspace: None,
                format: SnapshotFormat::Json,
                render_features: RenderFeatures::full(),
                await_change: None,
                settle_ms: 0,
                timeout_ms: 500,
            })
            .await
            .expect("after capture");

        let diff = after_service
            .diff_saved_files(SavedSnapshotDiffRequest {
                before: before.saved.path,
                after: after.saved.path,
            })
            .expect("file diff succeeds");

        assert!(diff.changed);
        assert_eq!(diff.row_changes[0].before.as_deref(), Some("before"));
        assert_eq!(diff.row_changes[0].after.as_deref(), Some("after"));
    }
}
