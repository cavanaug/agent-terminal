use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::time::{Duration, Instant};

use agent_terminal_core::diff::{
    compute_snapshot_diff, NoBaselineResult, SnapshotDiffResult, SnapshotRef,
};
use agent_terminal_core::error::ApiError;
use agent_terminal_core::format::RenderFeatures;
use agent_terminal_core::protocol::SnapshotFormat;
use agent_terminal_core::snapshot::{CursorState, ScreenState, TerminalSize};
use chrono::Utc;

use crate::daemon::history::{
    LoadedSnapshot, SavedSnapshotRecord, SavedSnapshotRef, SnapshotHistory,
};
use crate::daemon::paths;
use crate::daemon::session::{
    SessionId, SessionManager, SessionMetadata, SnapshotData, SnapshotOptions,
};
use crate::daemon::workspace::{detect_git_root, resolve_workspace, ResolvedWorkspace};

const SNAPSHOT_POLL_INTERVAL_MS: u64 = 50;
const DEFAULT_HISTORY_RETENTION: usize = 100;

pub trait SnapshotSessionStore: Send + Sync {
    fn resolve_session<'a>(
        &'a self,
        requested: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<SessionId, ApiError>> + Send + 'a>>;

    fn session_metadata<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<SessionMetadata, ApiError>> + Send + 'a>>;

    fn get_snapshot_data_with_options<'a>(
        &'a self,
        session_id: &'a SessionId,
        options: SnapshotOptions,
        render_features: RenderFeatures,
    ) -> Pin<Box<dyn Future<Output = Result<SnapshotData, ApiError>> + Send + 'a>>;

    fn next_snapshot_id(&self) -> u64;
}

impl SnapshotSessionStore for SessionManager {
    fn resolve_session<'a>(
        &'a self,
        requested: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<SessionId, ApiError>> + Send + 'a>> {
        Box::pin(async move { SessionManager::resolve_session(self, requested).await })
    }

    fn session_metadata<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<SessionMetadata, ApiError>> + Send + 'a>> {
        Box::pin(async move { SessionManager::session_metadata(self, session_id).await })
    }

    fn get_snapshot_data_with_options<'a>(
        &'a self,
        session_id: &'a SessionId,
        options: SnapshotOptions,
        render_features: RenderFeatures,
    ) -> Pin<Box<dyn Future<Output = Result<SnapshotData, ApiError>> + Send + 'a>> {
        Box::pin(async move {
            SessionManager::get_snapshot_data_with_options(
                self,
                session_id,
                options,
                render_features,
            )
            .await
        })
    }

    fn next_snapshot_id(&self) -> u64 {
        SessionManager::next_snapshot_id(self)
    }
}

impl<T> SnapshotSessionStore for std::sync::Arc<T>
where
    T: SnapshotSessionStore,
{
    fn resolve_session<'a>(
        &'a self,
        requested: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<SessionId, ApiError>> + Send + 'a>> {
        (**self).resolve_session(requested)
    }

    fn session_metadata<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<SessionMetadata, ApiError>> + Send + 'a>> {
        (**self).session_metadata(session_id)
    }

    fn get_snapshot_data_with_options<'a>(
        &'a self,
        session_id: &'a SessionId,
        options: SnapshotOptions,
        render_features: RenderFeatures,
    ) -> Pin<Box<dyn Future<Output = Result<SnapshotData, ApiError>> + Send + 'a>> {
        (**self).get_snapshot_data_with_options(session_id, options, render_features)
    }

    fn next_snapshot_id(&self) -> u64 {
        (**self).next_snapshot_id()
    }
}

impl<T> SnapshotSessionStore for &T
where
    T: SnapshotSessionStore + ?Sized,
{
    fn resolve_session<'a>(
        &'a self,
        requested: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<SessionId, ApiError>> + Send + 'a>> {
        (**self).resolve_session(requested)
    }

    fn session_metadata<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<SessionMetadata, ApiError>> + Send + 'a>> {
        (**self).session_metadata(session_id)
    }

    fn get_snapshot_data_with_options<'a>(
        &'a self,
        session_id: &'a SessionId,
        options: SnapshotOptions,
        render_features: RenderFeatures,
    ) -> Pin<Box<dyn Future<Output = Result<SnapshotData, ApiError>> + Send + 'a>> {
        (**self).get_snapshot_data_with_options(session_id, options, render_features)
    }

    fn next_snapshot_id(&self) -> u64 {
        (**self).next_snapshot_id()
    }
}

pub struct SnapshotService<S> {
    pub(crate) sessions: S,
    history_retention: usize,
}

impl<S> SnapshotService<S>
where
    S: SnapshotSessionStore,
{
    pub fn new(sessions: S) -> Self {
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
        let final_options = final_snapshot_options(format, render_features);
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

    async fn wait_for_snapshot(
        &self,
        session_id: &SessionId,
        request: &CaptureSnapshotRequest,
    ) -> Result<(), ApiError> {
        let timeout = Duration::from_millis(request.timeout_ms);
        let settle = Duration::from_millis(if request.settle_ms > 0 {
            request.settle_ms.max(SNAPSHOT_POLL_INTERVAL_MS)
        } else {
            0
        });
        let poll_interval = Duration::from_millis(SNAPSHOT_POLL_INTERVAL_MS);
        let poll_options = SnapshotOptions {
            with_content_hash: true,
            ..SnapshotOptions::default()
        };
        let start = Instant::now();

        if let Some(baseline_hash) = request.await_change {
            loop {
                if start.elapsed() >= timeout {
                    return Err(ApiError::command_failed_with_suggestion(
                        format!(
                            "Timeout after {}ms waiting for screen to change from hash {}",
                            request.timeout_ms, baseline_hash
                        ),
                        "Screen content did not change. The application may be idle or waiting for input.",
                    ));
                }

                let snapshot = self
                    .sessions
                    .get_snapshot_data_with_options(
                        session_id,
                        poll_options,
                        RenderFeatures::text_only(),
                    )
                    .await?;
                if snapshot.content_hash != Some(baseline_hash) {
                    break;
                }
                tokio::time::sleep(poll_interval).await;
            }
        }

        if request.settle_ms > 0 {
            let snapshot = self
                .sessions
                .get_snapshot_data_with_options(
                    session_id,
                    poll_options,
                    RenderFeatures::text_only(),
                )
                .await?;
            let mut last_hash = snapshot.content_hash;
            let mut stable_since = Instant::now();

            loop {
                if start.elapsed() >= timeout {
                    return Err(ApiError::command_failed_with_suggestion(
                        format!(
                            "Timeout after {}ms waiting for screen to stabilize for {}ms (last hash: {:?})",
                            request.timeout_ms, request.settle_ms, last_hash
                        ),
                        "Screen kept changing. Try increasing --timeout or --settle.",
                    ));
                }

                let snapshot = self
                    .sessions
                    .get_snapshot_data_with_options(
                        session_id,
                        poll_options,
                        RenderFeatures::text_only(),
                    )
                    .await?;
                if snapshot.content_hash != last_hash {
                    last_hash = snapshot.content_hash;
                    stable_since = Instant::now();
                } else if stable_since.elapsed() >= settle {
                    break;
                }
                tokio::time::sleep(poll_interval).await;
            }
        }

        Ok(())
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
            text: None,
            style_map: None,
            color_map: None,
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

fn final_snapshot_options(
    format: SnapshotFormat,
    render_features: RenderFeatures,
) -> SnapshotOptions {
    SnapshotOptions {
        with_elements: matches!(format, SnapshotFormat::Json),
        with_content_hash: true,
        with_rows: matches!(format, SnapshotFormat::Json),
        with_clusters: matches!(format, SnapshotFormat::Ansi)
            && (render_features.style || render_features.color),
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
            }
        }

        fn requested_options(&self) -> Vec<SnapshotOptions> {
            self.requested_options.lock().expect("options lock").clone()
        }
    }

    impl SnapshotSessionStore for FakeSessions {
        fn resolve_session<'a>(
            &'a self,
            _requested: Option<&'a str>,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<SessionId, agent_terminal_core::error::ApiError>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async move { Ok(self.metadata.id.clone()) })
        }

        fn session_metadata<'a>(
            &'a self,
            _session_id: &'a SessionId,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<SessionMetadata, agent_terminal_core::error::ApiError>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async move { Ok(self.metadata.clone()) })
        }

        fn get_snapshot_data_with_options<'a>(
            &'a self,
            _session_id: &'a SessionId,
            options: SnapshotOptions,
            _render_features: RenderFeatures,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<SnapshotData, agent_terminal_core::error::ApiError>,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                self.requested_options
                    .lock()
                    .expect("options lock")
                    .push(options);
                self.snapshots
                    .lock()
                    .expect("snapshots lock")
                    .pop_front()
                    .ok_or_else(|| {
                        agent_terminal_core::error::ApiError::internal("no fake snapshot available")
                    })
            })
        }

        fn next_snapshot_id(&self) -> u64 {
            self.next_snapshot_id.fetch_add(1, Ordering::SeqCst)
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
        let service = SnapshotService::new(sessions);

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

        let options = service.sessions.requested_options();
        assert!(options[0].with_content_hash);
        assert!(!options[0].with_rows);
        assert!(options[2].with_rows);
        assert!(options[2].with_elements);
    }

    #[tokio::test]
    async fn diff_live_returns_no_baseline_after_saving_current_snapshot() {
        let root = tempdir().expect("root");
        let sessions = FakeSessions::new(root.path().to_path_buf(), vec![snapshot("current", 10)]);
        let service = SnapshotService::new(sessions);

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
        let service_for_baseline = SnapshotService::new(FakeSessions::new(
            root.path().to_path_buf(),
            vec![snapshot("before", 1)],
        ));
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

        let service = SnapshotService::new(FakeSessions::new(
            root.path().to_path_buf(),
            vec![snapshot("after", 2)],
        ));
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
        let before_service = SnapshotService::new(FakeSessions::new(
            root.path().to_path_buf(),
            vec![snapshot("before", 1)],
        ));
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

        let after_service = SnapshotService::new(FakeSessions::new(
            root.path().to_path_buf(),
            vec![snapshot("after", 2)],
        ));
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
