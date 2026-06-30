use super::*;
use crate::daemon::history::{history_session_dir_name, SavedSnapshotRecord};
use agent_terminal_core::protocol::Command;
use agent_terminal_core::snapshot::{CursorState, RowEntry, ScreenState, TerminalSize};
use chrono::Utc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::time::timeout;
use uuid::Uuid;

#[tokio::test]
async fn test_daemon_accepts_and_responds() {
    // Use a temp socket path
    let temp_dir = std::env::temp_dir();
    let socket_path = temp_dir.join(format!("agent-terminal-test-{}.sock", std::process::id()));

    // Start server
    let pid_path = socket_path.with_extension("pid");
    let server = DaemonServer::bind_to(socket_path.clone(), pid_path.clone())
        .await
        .expect("Failed to bind server");

    let server_handle = tokio::spawn(async move {
        // Run server for a short time
        let _ = timeout(Duration::from_secs(2), server.run()).await;
    });

    // Give server time to start
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Connect client
    let stream = UnixStream::connect(&socket_path)
        .await
        .expect("Failed to connect");
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);

    // Send a request
    let request = Request {
        id: "test-1".to_string(),
        command: Command::ListSessions,
    };
    let request_json = serde_json::to_string(&request).unwrap();
    writer
        .write_all(request_json.as_bytes())
        .await
        .expect("Failed to write");
    writer.write_all(b"\n").await.expect("Failed to write");
    writer.flush().await.expect("Failed to flush");

    // Read response
    let mut response_line = String::new();
    let read_result = timeout(Duration::from_secs(1), reader.read_line(&mut response_line))
        .await
        .expect("Timeout reading response")
        .expect("Failed to read");

    assert!(read_result > 0, "Should have received a response");

    let response: Response =
        serde_json::from_str(&response_line).expect("Failed to parse response");
    assert!(response.success);
    assert_eq!(response.id, "test-1");

    // Clean up
    server_handle.abort();
    let _ = std::fs::remove_file(&socket_path);
}

#[tokio::test]
async fn test_read_line_bounded_handles_utf8_chunks() {
    let data = "hello 你好\n".as_bytes().to_vec();
    let cursor = std::io::Cursor::new(data);
    let mut reader = BufReader::with_capacity(1, cursor);
    let mut buf = String::new();

    let bytes = read_line_bounded(&mut reader, &mut buf, 1024)
        .await
        .expect("read line");

    assert!(bytes > 0);
    assert_eq!(buf, "hello 你好\n");
}

#[tokio::test]
async fn test_bind_to_creates_socket_parent_dir() {
    let short_id = Uuid::new_v4().simple().to_string();
    let base_dir =
        std::path::PathBuf::from("/tmp").join(format!("agent-terminal-custom-{}", &short_id[..8]));
    let socket_dir = base_dir.join("nested");
    let socket_path = socket_dir.join("agent-terminal.sock");
    let pid_path = socket_path.with_extension("pid");

    let _ = std::fs::remove_dir_all(&base_dir);

    let server = DaemonServer::bind_to(socket_path.clone(), pid_path.clone())
        .await
        .expect("Failed to bind server");

    assert!(socket_dir.exists());

    drop(server);
    let _ = std::fs::remove_file(&socket_path);
    let _ = std::fs::remove_file(&pid_path);
    let _ = std::fs::remove_dir_all(&base_dir);
}

#[tokio::test]
async fn snapshot_json_auto_saves_into_workspace_history() {
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    let socket_path = workspace.path().join("history-test.sock");
    let pid_path = socket_path.with_extension("pid");

    let server = DaemonServer::bind_to(socket_path.clone(), pid_path.clone())
        .await
        .expect("bind server");
    let server_handle = tokio::spawn(async move {
        let _ = timeout(Duration::from_secs(5), server.run()).await;
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    let stream = UnixStream::connect(&socket_path).await.expect("connect");
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);

    let spawn_request = Request {
        id: "spawn-history".to_string(),
        command: Command::Spawn {
            command: vec!["echo".to_string(), "persist me".to_string()],
            session_name: Some("persist-test".to_string()),
            cwd: Some(workspace.path().display().to_string()),
            workspace: None,
            term: "xterm-256color".into(),
            colorterm: None,
            cols: None,
            rows: None,
        },
    };
    writer
        .write_all(serde_json::to_string(&spawn_request).unwrap().as_bytes())
        .await
        .expect("write spawn");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush spawn");

    let mut response_line = String::new();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("spawn timeout")
        .expect("spawn read");
    tokio::time::sleep(Duration::from_millis(200)).await;

    let snapshot_request = Request {
        id: "snap-history".to_string(),
        command: Command::Snapshot {
            session: Some("persist-test".to_string()),
            workspace: None,
            format: Some(SnapshotFormat::Json),
            await_change: None,
            settle_ms: 0,
            timeout_ms: 30000,
            render_features: RenderFeatures::full(),
        },
    };
    writer
        .write_all(serde_json::to_string(&snapshot_request).unwrap().as_bytes())
        .await
        .expect("write snapshot");
    writer.write_all(b"\n").await.expect("snapshot newline");
    writer.flush().await.expect("snapshot flush");

    response_line.clear();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("snapshot timeout")
        .expect("snapshot read");

    let saved_root = workspace
        .path()
        .join(".agent-terminal")
        .join("snapshots")
        .join(history_session_dir_name("persist-test"));
    assert!(saved_root.exists(), "snapshot history dir should exist");
    let entries = std::fs::read_dir(&saved_root)
        .expect("read saved history")
        .count();
    assert!(
        entries >= 1,
        "snapshot history should contain at least one file"
    );

    server_handle.abort();
    let _ = std::fs::remove_file(&socket_path);
}

#[tokio::test]
async fn spawn_workspace_override_binds_history_to_explicit_workspace() {
    let cwd_workspace = tempfile::tempdir().expect("cwd tempdir");
    let explicit_workspace = tempfile::tempdir().expect("explicit tempdir");
    let socket_path = cwd_workspace.path().join("workspace-override.sock");
    let pid_path = socket_path.with_extension("pid");

    let server = DaemonServer::bind_to(socket_path.clone(), pid_path.clone())
        .await
        .expect("bind server");
    let server_handle = tokio::spawn(async move {
        let _ = timeout(Duration::from_secs(5), server.run()).await;
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    let stream = UnixStream::connect(&socket_path).await.expect("connect");
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);

    let spawn_request = Request {
        id: "spawn-explicit-workspace".to_string(),
        command: Command::Spawn {
            command: vec!["echo".to_string(), "persist override".to_string()],
            session_name: Some("override-test".to_string()),
            cwd: Some(cwd_workspace.path().display().to_string()),
            workspace: Some(explicit_workspace.path().display().to_string()),
            term: "xterm-256color".into(),
            colorterm: None,
            cols: None,
            rows: None,
        },
    };
    writer
        .write_all(serde_json::to_string(&spawn_request).unwrap().as_bytes())
        .await
        .expect("write spawn");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush spawn");

    let mut response_line = String::new();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("spawn timeout")
        .expect("spawn read");

    let spawn_response: Response =
        serde_json::from_str(&response_line).expect("parse spawn response");
    assert!(
        spawn_response.success,
        "spawn should succeed with explicit workspace"
    );

    tokio::time::sleep(Duration::from_millis(200)).await;

    let snapshot_request = Request {
        id: "snap-explicit-workspace".to_string(),
        command: Command::Snapshot {
            session: Some("override-test".to_string()),
            workspace: None,
            format: Some(SnapshotFormat::Json),
            await_change: None,
            settle_ms: 0,
            timeout_ms: 30000,
            render_features: RenderFeatures::full(),
        },
    };
    writer
        .write_all(serde_json::to_string(&snapshot_request).unwrap().as_bytes())
        .await
        .expect("write snapshot");
    writer.write_all(b"\n").await.expect("snapshot newline");
    writer.flush().await.expect("snapshot flush");

    response_line.clear();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("snapshot timeout")
        .expect("snapshot read");

    let explicit_saved_root = explicit_workspace
        .path()
        .join(".agent-terminal")
        .join("snapshots")
        .join(history_session_dir_name("override-test"));
    let cwd_saved_root = cwd_workspace
        .path()
        .join(".agent-terminal")
        .join("snapshots")
        .join(history_session_dir_name("override-test"));

    assert!(
        explicit_saved_root.exists(),
        "history should be saved under explicit workspace"
    );
    assert!(
            !cwd_saved_root.exists(),
            "history should not be saved under cwd-derived workspace when explicit override is provided"
        );

    server_handle.abort();
    let _ = std::fs::remove_file(&socket_path);
}

#[tokio::test]
async fn snapshot_ansi_auto_saves_into_workspace_history() {
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    let socket_path = workspace.path().join("ansi-history-test.sock");
    let pid_path = socket_path.with_extension("pid");

    let server = DaemonServer::bind_to(socket_path.clone(), pid_path.clone())
        .await
        .expect("bind server");
    let server_handle = tokio::spawn(async move {
        let _ = timeout(Duration::from_secs(5), server.run()).await;
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    let stream = UnixStream::connect(&socket_path).await.expect("connect");
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);

    let spawn_request = Request {
        id: "spawn-ansi-history".to_string(),
        command: Command::Spawn {
            command: vec!["echo".to_string(), "ansi persist me".to_string()],
            session_name: Some("ansi-persist-test".to_string()),
            cwd: Some(workspace.path().display().to_string()),
            workspace: None,
            term: "xterm-256color".into(),
            colorterm: None,
            cols: None,
            rows: None,
        },
    };
    writer
        .write_all(serde_json::to_string(&spawn_request).unwrap().as_bytes())
        .await
        .expect("write spawn");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush spawn");

    let mut response_line = String::new();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("spawn timeout")
        .expect("spawn read");
    tokio::time::sleep(Duration::from_millis(200)).await;

    let snapshot_request = Request {
        id: "snap-ansi-history".to_string(),
        command: Command::Snapshot {
            session: Some("ansi-persist-test".to_string()),
            workspace: None,
            format: Some(SnapshotFormat::Ansi),
            await_change: None,
            settle_ms: 0,
            timeout_ms: 30000,
            render_features: RenderFeatures::full(),
        },
    };
    writer
        .write_all(serde_json::to_string(&snapshot_request).unwrap().as_bytes())
        .await
        .expect("write snapshot");
    writer.write_all(b"\n").await.expect("snapshot newline");
    writer.flush().await.expect("snapshot flush");

    response_line.clear();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("snapshot timeout")
        .expect("snapshot read");

    let snap_response: Response =
        serde_json::from_str(&response_line).expect("parse snapshot response");
    assert!(snap_response.success, "ansi snapshot should succeed");

    let saved_root = workspace
        .path()
        .join(".agent-terminal")
        .join("snapshots")
        .join(history_session_dir_name("ansi-persist-test"));
    assert!(
        saved_root.exists(),
        "snapshot history dir should exist for ansi snapshot"
    );
    let entries = std::fs::read_dir(&saved_root)
        .expect("read saved history")
        .count();
    assert!(
        entries >= 1,
        "ansi snapshot history should contain at least one file"
    );

    server_handle.abort();
    let _ = std::fs::remove_file(&socket_path);
}

#[tokio::test]
async fn snapshot_ansi_dedupes_identical_and_persists_changed_snapshots() {
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    let socket_path = workspace.path().join("ansi-dedupe-test.sock");
    let pid_path = socket_path.with_extension("pid");

    let server = DaemonServer::bind_to(socket_path.clone(), pid_path.clone())
        .await
        .expect("bind server");
    let server_handle = tokio::spawn(async move {
        let _ = timeout(Duration::from_secs(5), server.run()).await;
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    let stream = UnixStream::connect(&socket_path).await.expect("connect");
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);

    let spawn_request = Request {
        id: "spawn-ansi-dedupe".to_string(),
        command: Command::Spawn {
            command: vec!["cat".to_string()],
            session_name: Some("ansi-dedupe-test".to_string()),
            cwd: Some(workspace.path().display().to_string()),
            workspace: None,
            term: "xterm-256color".into(),
            colorterm: None,
            cols: None,
            rows: None,
        },
    };
    writer
        .write_all(serde_json::to_string(&spawn_request).unwrap().as_bytes())
        .await
        .expect("write spawn");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush spawn");

    let mut response_line = String::new();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("spawn timeout")
        .expect("spawn read");

    let snapshot_request = Request {
        id: "snap-ansi-dedupe-1".to_string(),
        command: Command::Snapshot {
            session: Some("ansi-dedupe-test".to_string()),
            workspace: None,
            format: Some(SnapshotFormat::Ansi),
            await_change: None,
            settle_ms: 0,
            timeout_ms: 30000,
            render_features: RenderFeatures::full(),
        },
    };

    for snapshot_id in ["snap-ansi-dedupe-1", "snap-ansi-dedupe-2"] {
        let request = Request {
            id: snapshot_id.to_string(),
            command: snapshot_request.command.clone(),
        };
        writer
            .write_all(serde_json::to_string(&request).unwrap().as_bytes())
            .await
            .expect("write snapshot");
        writer.write_all(b"\n").await.expect("snapshot newline");
        writer.flush().await.expect("snapshot flush");

        response_line.clear();
        timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
            .await
            .expect("snapshot timeout")
            .expect("snapshot read");
    }

    let saved_root = workspace
        .path()
        .join(".agent-terminal")
        .join("snapshots")
        .join(history_session_dir_name("ansi-dedupe-test"));
    assert_eq!(
        std::fs::read_dir(&saved_root)
            .expect("read saved history")
            .count(),
        1,
        "identical ANSI snapshots should dedupe"
    );

    let type_request = Request {
        id: "type-ansi-dedupe".to_string(),
        command: Command::Type {
            text: "changed\n".to_string(),
            session: Some("ansi-dedupe-test".to_string()),
        },
    };
    writer
        .write_all(serde_json::to_string(&type_request).unwrap().as_bytes())
        .await
        .expect("write type");
    writer.write_all(b"\n").await.expect("type newline");
    writer.flush().await.expect("type flush");

    response_line.clear();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("type timeout")
        .expect("type read");
    tokio::time::sleep(Duration::from_millis(200)).await;

    let changed_snapshot_request = Request {
        id: "snap-ansi-dedupe-3".to_string(),
        command: snapshot_request.command,
    };
    writer
        .write_all(
            serde_json::to_string(&changed_snapshot_request)
                .unwrap()
                .as_bytes(),
        )
        .await
        .expect("write changed snapshot");
    writer.write_all(b"\n").await.expect("changed newline");
    writer.flush().await.expect("changed flush");

    response_line.clear();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("changed timeout")
        .expect("changed read");

    assert_eq!(
        std::fs::read_dir(&saved_root)
            .expect("read saved history")
            .count(),
        2,
        "changed ANSI snapshot should create a second history file"
    );

    server_handle.abort();
    let _ = std::fs::remove_file(&socket_path);
}

#[tokio::test]
async fn diff_snapshot_returns_no_baseline_for_first_saved_snapshot() {
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    let socket_path = workspace.path().join("diff-no-baseline.sock");
    let pid_path = socket_path.with_extension("pid");

    let server = DaemonServer::bind_to(socket_path.clone(), pid_path.clone())
        .await
        .expect("bind server");
    let server_handle = tokio::spawn(async move {
        let _ = timeout(Duration::from_secs(5), server.run()).await;
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    let stream = UnixStream::connect(&socket_path).await.expect("connect");
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let mut response_line = String::new();

    let spawn_request = Request {
        id: "spawn-diff-no-baseline".to_string(),
        command: Command::Spawn {
            command: vec!["echo".to_string(), "baseline me".to_string()],
            session_name: Some("diff-shell".to_string()),
            cwd: Some(workspace.path().display().to_string()),
            workspace: None,
            term: "xterm-256color".into(),
            colorterm: None,
            cols: None,
            rows: None,
        },
    };
    writer
        .write_all(serde_json::to_string(&spawn_request).unwrap().as_bytes())
        .await
        .expect("write spawn");
    writer.write_all(b"\n").await.expect("spawn newline");
    writer.flush().await.expect("spawn flush");
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("spawn timeout")
        .expect("spawn read");

    tokio::time::sleep(Duration::from_millis(200)).await;
    response_line.clear();

    let diff_request = Request {
        id: "diff-no-baseline".to_string(),
        command: Command::DiffSnapshot {
            session: Some("diff-shell".to_string()),
            workspace: None,
            baseline: None,
            before: None,
            after: None,
        },
    };
    writer
        .write_all(serde_json::to_string(&diff_request).unwrap().as_bytes())
        .await
        .expect("write diff");
    writer.write_all(b"\n").await.expect("diff newline");
    writer.flush().await.expect("diff flush");

    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("diff timeout")
        .expect("diff read");
    let response: Response = serde_json::from_str(&response_line).expect("parse diff response");
    assert!(response.success);

    match response.data {
        Some(ResponseData::NoBaseline(result)) => {
            assert!(!result.saved_snapshot.path.is_empty());
            assert!(result.reason.contains("No prior saved snapshot exists"));
        }
        other => panic!("expected no baseline response, got {other:?}"),
    }

    server_handle.abort();
    let _ = std::fs::remove_file(&socket_path);
    let _ = std::fs::remove_file(&pid_path);
}

#[tokio::test]
async fn diff_snapshot_compares_against_previous_saved_snapshot() {
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    let socket_path = workspace.path().join("diff-changed.sock");
    let pid_path = socket_path.with_extension("pid");

    let server = DaemonServer::bind_to(socket_path.clone(), pid_path.clone())
        .await
        .expect("bind server");
    let server_handle = tokio::spawn(async move {
        let _ = timeout(Duration::from_secs(5), server.run()).await;
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    let stream = UnixStream::connect(&socket_path).await.expect("connect");
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let mut response_line = String::new();

    let spawn_request = Request {
        id: "spawn-diff-changed".to_string(),
        command: Command::Spawn {
            command: vec![
                "env".to_string(),
                "PS1=agent-terminal> ".to_string(),
                "bash".to_string(),
                "--noprofile".to_string(),
                "--norc".to_string(),
                "-i".to_string(),
            ],
            session_name: Some("diff-shell".to_string()),
            cwd: Some(workspace.path().display().to_string()),
            workspace: None,
            term: "xterm-256color".into(),
            colorterm: None,
            cols: None,
            rows: None,
        },
    };
    writer
        .write_all(serde_json::to_string(&spawn_request).unwrap().as_bytes())
        .await
        .expect("write spawn");
    writer.write_all(b"\n").await.expect("spawn newline");
    writer.flush().await.expect("spawn flush");
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("spawn timeout")
        .expect("spawn read");

    tokio::time::sleep(Duration::from_millis(250)).await;
    response_line.clear();

    let snapshot_request = Request {
        id: "baseline-snapshot".to_string(),
        command: Command::Snapshot {
            session: Some("diff-shell".to_string()),
            workspace: None,
            format: Some(SnapshotFormat::Json),
            await_change: None,
            settle_ms: 0,
            timeout_ms: 30000,
            render_features: RenderFeatures::full(),
        },
    };
    writer
        .write_all(serde_json::to_string(&snapshot_request).unwrap().as_bytes())
        .await
        .expect("write baseline snapshot");
    writer.write_all(b"\n").await.expect("baseline newline");
    writer.flush().await.expect("baseline flush");
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("baseline timeout")
        .expect("baseline read");

    response_line.clear();
    let type_request = Request {
        id: "type-change".to_string(),
        command: Command::Type {
            text: "printf 'after diff\\n'".to_string(),
            session: Some("diff-shell".to_string()),
        },
    };
    writer
        .write_all(serde_json::to_string(&type_request).unwrap().as_bytes())
        .await
        .expect("write type");
    writer.write_all(b"\n").await.expect("type newline");
    writer.flush().await.expect("type flush");
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("type timeout")
        .expect("type read");

    response_line.clear();
    let key_request = Request {
        id: "press-enter".to_string(),
        command: Command::Key {
            key: "Enter".to_string(),
            delay_ms: 0,
            session: Some("diff-shell".to_string()),
        },
    };
    writer
        .write_all(serde_json::to_string(&key_request).unwrap().as_bytes())
        .await
        .expect("write key");
    writer.write_all(b"\n").await.expect("key newline");
    writer.flush().await.expect("key flush");
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("key timeout")
        .expect("key read");

    tokio::time::sleep(Duration::from_millis(250)).await;
    response_line.clear();

    let diff_request = Request {
        id: "diff-changed".to_string(),
        command: Command::DiffSnapshot {
            session: Some("diff-shell".to_string()),
            workspace: None,
            baseline: None,
            before: None,
            after: None,
        },
    };
    writer
        .write_all(serde_json::to_string(&diff_request).unwrap().as_bytes())
        .await
        .expect("write diff");
    writer.write_all(b"\n").await.expect("diff newline");
    writer.flush().await.expect("diff flush");
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("diff timeout")
        .expect("diff read");

    let response: Response = serde_json::from_str(&response_line).expect("parse diff response");
    assert!(response.success);
    match response.data {
        Some(ResponseData::SnapshotDiff(diff)) => {
            assert!(diff.changed);
            assert!(!diff.row_changes.is_empty());
            assert!(diff.content_hash_changed);
        }
        other => panic!("expected snapshot diff response, got {other:?}"),
    }

    server_handle.abort();
    let _ = std::fs::remove_file(&socket_path);
    let _ = std::fs::remove_file(&pid_path);
}

#[tokio::test]
async fn diff_snapshot_file_to_file_mode_does_not_require_live_session() {
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    let socket_path = workspace.path().join("diff-file.sock");
    let pid_path = socket_path.with_extension("pid");

    let before_record = SavedSnapshotRecord {
        session_id: "fixture".to_string(),
        session_name: Some("fixture".to_string()),
        workspace_root: workspace.path().display().to_string(),
        anchor_cwd: workspace.path().display().to_string(),
        captured_at: Utc::now(),
        content_hash: Some(1),
        snapshot: ScreenState {
            snapshot_id: 1,
            size: TerminalSize { cols: 80, rows: 24 },
            term: "xterm-256color".to_string(),
            cursor: CursorState {
                row: 0,
                col: 0,
                visible: true,
            },
            rows: Some(vec![RowEntry {
                r: 0,
                t: "before".to_string(),
                spans: vec![],
            }]),
            text: None,
            elements: Some(vec![]),
            content_hash: Some(1),
            style_map: None,
            color_map: None,
        },
    };
    let after_record = SavedSnapshotRecord {
        session_id: "fixture".to_string(),
        session_name: Some("fixture".to_string()),
        workspace_root: workspace.path().display().to_string(),
        anchor_cwd: workspace.path().display().to_string(),
        captured_at: Utc::now(),
        content_hash: Some(2),
        snapshot: ScreenState {
            snapshot_id: 2,
            size: TerminalSize { cols: 80, rows: 24 },
            term: "xterm-256color".to_string(),
            cursor: CursorState {
                row: 0,
                col: 0,
                visible: true,
            },
            rows: Some(vec![RowEntry {
                r: 0,
                t: "after".to_string(),
                spans: vec![],
            }]),
            text: None,
            elements: Some(vec![]),
            content_hash: Some(2),
            style_map: None,
            color_map: None,
        },
    };

    let before_path = workspace.path().join("before.json");
    let after_path = workspace.path().join("after.json");
    std::fs::write(
        &before_path,
        serde_json::to_vec_pretty(&before_record).unwrap(),
    )
    .expect("write before fixture");
    std::fs::write(
        &after_path,
        serde_json::to_vec_pretty(&after_record).unwrap(),
    )
    .expect("write after fixture");

    let server = DaemonServer::bind_to(socket_path.clone(), pid_path.clone())
        .await
        .expect("bind server");
    let server_handle = tokio::spawn(async move {
        let _ = timeout(Duration::from_secs(5), server.run()).await;
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    let stream = UnixStream::connect(&socket_path).await.expect("connect");
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let mut response_line = String::new();

    let diff_request = Request {
        id: "diff-files".to_string(),
        command: Command::DiffSnapshot {
            session: None,
            workspace: None,
            baseline: None,
            before: Some(before_path.display().to_string()),
            after: Some(after_path.display().to_string()),
        },
    };
    writer
        .write_all(serde_json::to_string(&diff_request).unwrap().as_bytes())
        .await
        .expect("write diff request");
    writer.write_all(b"\n").await.expect("diff newline");
    writer.flush().await.expect("diff flush");
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("diff timeout")
        .expect("diff read");

    let response: Response = serde_json::from_str(&response_line).expect("parse diff response");
    assert!(response.success);
    match response.data {
        Some(ResponseData::SnapshotDiff(diff)) => {
            assert!(diff.changed);
            assert!(diff.content_hash_changed);
            assert_eq!(diff.row_changes.len(), 1);
        }
        other => panic!("expected snapshot diff response, got {other:?}"),
    }

    server_handle.abort();
    let _ = std::fs::remove_file(&socket_path);
    let _ = std::fs::remove_file(&pid_path);
}

#[tokio::test]
async fn test_spawn_and_snapshot() {
    // Use a temp socket path
    let temp_dir = std::env::temp_dir();
    let socket_path = temp_dir.join(format!("agent-terminal-snap-{}.sock", std::process::id()));

    // Start server
    let pid_path = socket_path.with_extension("pid");
    let server = DaemonServer::bind_to(socket_path.clone(), pid_path.clone())
        .await
        .expect("Failed to bind server");

    let server_handle = tokio::spawn(async move {
        let _ = timeout(Duration::from_secs(5), server.run()).await;
    });

    tokio::time::sleep(Duration::from_millis(50)).await;

    // Connect client
    let stream = UnixStream::connect(&socket_path)
        .await
        .expect("Failed to connect");
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);

    // Spawn a session running echo
    let spawn_request = Request {
        id: "spawn-1".to_string(),
        command: Command::Spawn {
            command: vec!["echo".to_string(), "hello from test".to_string()],
            session_name: Some("test-snap".to_string()),
            cwd: None,
            workspace: None,
            term: "xterm-256color".into(),
            colorterm: None,
            cols: None,
            rows: None,
        },
    };
    let request_json = serde_json::to_string(&spawn_request).unwrap();
    writer
        .write_all(request_json.as_bytes())
        .await
        .expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    // Read spawn response
    let mut response_line = String::new();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");

    let spawn_response: Response =
        serde_json::from_str(&response_line).expect("parse spawn response");
    assert!(spawn_response.success, "Spawn should succeed");

    // Give the echo command time to produce output
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Take a snapshot
    let snap_request = Request {
        id: "snap-1".to_string(),
        command: Command::Snapshot {
            session: Some("test-snap".to_string()),
            workspace: None,
            format: Some(SnapshotFormat::Ansi),
            await_change: None,
            settle_ms: 0,
            timeout_ms: 30000,
            render_features: RenderFeatures::full(),
        },
    };
    let snap_json = serde_json::to_string(&snap_request).unwrap();
    writer.write_all(snap_json.as_bytes()).await.expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    // Read snapshot response
    response_line.clear();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");

    let snap_response: Response =
        serde_json::from_str(&response_line).expect("parse snap response");
    assert!(snap_response.success, "Snapshot should succeed");

    // Verify the snapshot contains our text
    if let Some(ResponseData::Snapshot { format, content }) = snap_response.data {
        assert_eq!(format, SnapshotFormat::Ansi);
        assert!(
            content.contains("hello from test"),
            "Snapshot should contain 'hello from test', got:\n{}",
            content
        );
        // Verify header format
        assert!(
            content.contains("Terminal 80x24"),
            "Snapshot should have terminal size header"
        );
        assert!(
            content.contains("Cursor:"),
            "Snapshot should show cursor position"
        );
    } else {
        panic!("Expected Snapshot response data");
    }

    // Clean up
    server_handle.abort();
    let _ = std::fs::remove_file(&socket_path);
}

#[tokio::test]
async fn test_snapshot_full_format() {
    let temp_dir = std::env::temp_dir();
    let socket_path = temp_dir.join(format!("agent-terminal-full-{}.sock", std::process::id()));
    let pid_path = socket_path.with_extension("pid");

    let server = DaemonServer::bind_to(socket_path.clone(), pid_path.clone())
        .await
        .expect("Failed to bind server");

    let server_handle = tokio::spawn(async move {
        let _ = timeout(Duration::from_secs(5), server.run()).await;
    });

    tokio::time::sleep(Duration::from_millis(50)).await;

    let stream = UnixStream::connect(&socket_path)
        .await
        .expect("Failed to connect");
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);

    // Spawn a session
    let spawn_request = Request {
        id: "spawn-1".to_string(),
        command: Command::Spawn {
            command: vec!["echo".to_string(), "full format test".to_string()],
            session_name: Some("full-test".to_string()),
            cwd: None,
            workspace: None,
            term: "xterm-256color".into(),
            colorterm: None,
            cols: None,
            rows: None,
        },
    };
    let request_json = serde_json::to_string(&spawn_request).unwrap();
    writer
        .write_all(request_json.as_bytes())
        .await
        .expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    let mut response_line = String::new();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");

    tokio::time::sleep(Duration::from_millis(200)).await;

    // Request snapshot with Full format
    let snap_request = Request {
        id: "snap-full".to_string(),
        command: Command::Snapshot {
            session: Some("full-test".to_string()),
            workspace: None,
            format: Some(SnapshotFormat::Json),
            await_change: None,
            settle_ms: 0,
            timeout_ms: 30000,
            render_features: RenderFeatures::full(),
        },
    };
    let snap_json = serde_json::to_string(&snap_request).unwrap();
    writer.write_all(snap_json.as_bytes()).await.expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    response_line.clear();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");

    let snap_response: Response =
        serde_json::from_str(&response_line).expect("parse snap response");
    assert!(snap_response.success, "Snapshot should succeed");

    // Verify ScreenState structure
    if let Some(ResponseData::ScreenState(screen_state)) = snap_response.data {
        // Check snapshot_id is non-zero
        assert!(
            screen_state.snapshot_id > 0,
            "snapshot_id should be positive"
        );

        // Check size
        assert_eq!(screen_state.size.cols, 80, "Default cols should be 80");
        assert_eq!(screen_state.size.rows, 24, "Default rows should be 24");

        // Check cursor position is valid
        assert!(
            screen_state.cursor.row < screen_state.size.rows,
            "Cursor row should be within bounds"
        );
        assert!(
            screen_state.cursor.col < screen_state.size.cols,
            "Cursor col should be within bounds"
        );

        // Check rows is included in json format
        assert!(
            screen_state.rows.is_some(),
            "Full format should include text"
        );
        let rows = screen_state.rows.unwrap();
        assert!(
            rows.iter().any(|row| row.t.contains("full format test")),
            "Text should contain output: {:?}",
            rows.iter().map(|r| &r.t).collect::<Vec<_>>()
        );
    } else {
        panic!(
            "Expected ScreenState response data, got: {:?}",
            snap_response.data
        );
    }

    server_handle.abort();
    let _ = std::fs::remove_file(&socket_path);
}

#[tokio::test]
async fn test_wait_for_plain_text() {
    let temp_dir = std::env::temp_dir();
    let socket_path = temp_dir.join(format!(
        "agent-terminal-waitfor-{}.sock",
        std::process::id()
    ));
    let pid_path = socket_path.with_extension("pid");

    let server = DaemonServer::bind_to(socket_path.clone(), pid_path.clone())
        .await
        .expect("Failed to bind server");

    let server_handle = tokio::spawn(async move {
        let _ = timeout(Duration::from_secs(10), server.run()).await;
    });

    tokio::time::sleep(Duration::from_millis(50)).await;

    let stream = UnixStream::connect(&socket_path)
        .await
        .expect("Failed to connect");
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);

    // Spawn a session that outputs text
    let spawn_request = Request {
        id: "spawn-1".to_string(),
        command: Command::Spawn {
            command: vec!["echo".to_string(), "hello world marker".to_string()],
            session_name: Some("waitfor-test".to_string()),
            cwd: None,
            workspace: None,
            term: "xterm-256color".into(),
            colorterm: None,
            cols: None,
            rows: None,
        },
    };
    let request_json = serde_json::to_string(&spawn_request).unwrap();
    writer
        .write_all(request_json.as_bytes())
        .await
        .expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    let mut response_line = String::new();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");

    // Give echo time to run
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Wait for the text
    let wait_request = Request {
        id: "wait-1".to_string(),
        command: Command::WaitFor {
            pattern: "marker".to_string(),
            timeout_ms: Some(5000),
            regex: Some(false),
            session: Some("waitfor-test".to_string()),
        },
    };
    let wait_json = serde_json::to_string(&wait_request).unwrap();
    writer.write_all(wait_json.as_bytes()).await.expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    response_line.clear();
    timeout(Duration::from_secs(6), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");

    let wait_response: Response =
        serde_json::from_str(&response_line).expect("parse wait response");
    assert!(wait_response.success, "Wait-for should succeed");

    // Verify response structure
    if let Some(ResponseData::WaitForResult {
        found,
        matched_text,
        elapsed_ms,
    }) = wait_response.data
    {
        assert!(found, "Should have found the pattern");
        assert_eq!(matched_text, Some("marker".to_string()));
        assert!(elapsed_ms < 5000, "Should find quickly, not near timeout");
    } else {
        panic!("Expected WaitForResult, got: {:?}", wait_response.data);
    }

    server_handle.abort();
    let _ = std::fs::remove_file(&socket_path);
}

#[tokio::test]
async fn test_wait_for_regex() {
    let temp_dir = std::env::temp_dir();
    let socket_path = temp_dir.join(format!(
        "agent-terminal-waitfor-re-{}.sock",
        std::process::id()
    ));
    let pid_path = socket_path.with_extension("pid");

    let server = DaemonServer::bind_to(socket_path.clone(), pid_path.clone())
        .await
        .expect("Failed to bind server");

    let server_handle = tokio::spawn(async move {
        let _ = timeout(Duration::from_secs(10), server.run()).await;
    });

    tokio::time::sleep(Duration::from_millis(50)).await;

    let stream = UnixStream::connect(&socket_path)
        .await
        .expect("Failed to connect");
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);

    // Spawn a session
    let spawn_request = Request {
        id: "spawn-1".to_string(),
        command: Command::Spawn {
            command: vec!["echo".to_string(), "version 1.2.3 ready".to_string()],
            session_name: Some("waitfor-re-test".to_string()),
            cwd: None,
            workspace: None,
            term: "xterm-256color".into(),
            colorterm: None,
            cols: None,
            rows: None,
        },
    };
    let request_json = serde_json::to_string(&spawn_request).unwrap();
    writer
        .write_all(request_json.as_bytes())
        .await
        .expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    let mut response_line = String::new();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");

    tokio::time::sleep(Duration::from_millis(200)).await;

    // Wait for regex pattern (version number)
    let wait_request = Request {
        id: "wait-re".to_string(),
        command: Command::WaitFor {
            pattern: r"version \d+\.\d+\.\d+".to_string(),
            timeout_ms: Some(5000),
            regex: Some(true),
            session: Some("waitfor-re-test".to_string()),
        },
    };
    let wait_json = serde_json::to_string(&wait_request).unwrap();
    writer.write_all(wait_json.as_bytes()).await.expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    response_line.clear();
    timeout(Duration::from_secs(6), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");

    let wait_response: Response =
        serde_json::from_str(&response_line).expect("parse wait response");
    assert!(wait_response.success, "Wait-for regex should succeed");

    if let Some(ResponseData::WaitForResult {
        found,
        matched_text,
        ..
    }) = wait_response.data
    {
        assert!(found, "Should have found the pattern");
        assert_eq!(matched_text, Some("version 1.2.3".to_string()));
    } else {
        panic!("Expected WaitForResult, got: {:?}", wait_response.data);
    }

    server_handle.abort();
    let _ = std::fs::remove_file(&socket_path);
}

#[tokio::test]
async fn test_wait_for_timeout() {
    let temp_dir = std::env::temp_dir();
    let socket_path = temp_dir.join(format!(
        "agent-terminal-waitfor-to-{}.sock",
        std::process::id()
    ));
    let pid_path = socket_path.with_extension("pid");

    let server = DaemonServer::bind_to(socket_path.clone(), pid_path.clone())
        .await
        .expect("Failed to bind server");

    let server_handle = tokio::spawn(async move {
        let _ = timeout(Duration::from_secs(10), server.run()).await;
    });

    tokio::time::sleep(Duration::from_millis(50)).await;

    let stream = UnixStream::connect(&socket_path)
        .await
        .expect("Failed to connect");
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);

    // Spawn a long-running session (cat waits for input)
    // We need a process that stays alive so the session isn't cleaned up
    // before the wait-for timeout occurs.
    let spawn_request = Request {
        id: "spawn-1".to_string(),
        command: Command::Spawn {
            command: vec!["cat".to_string()],
            session_name: Some("waitfor-to-test".to_string()),
            cwd: None,
            workspace: None,
            term: "xterm-256color".into(),
            colorterm: None,
            cols: None,
            rows: None,
        },
    };
    let request_json = serde_json::to_string(&spawn_request).unwrap();
    writer
        .write_all(request_json.as_bytes())
        .await
        .expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    let mut response_line = String::new();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Wait for text that won't appear (short timeout)
    let wait_request = Request {
        id: "wait-to".to_string(),
        command: Command::WaitFor {
            pattern: "nonexistent pattern xyz".to_string(),
            timeout_ms: Some(500), // Short timeout
            regex: Some(false),
            session: Some("waitfor-to-test".to_string()),
        },
    };
    let wait_json = serde_json::to_string(&wait_request).unwrap();
    writer.write_all(wait_json.as_bytes()).await.expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    response_line.clear();
    timeout(Duration::from_secs(3), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");

    let wait_response: Response =
        serde_json::from_str(&response_line).expect("parse wait response");
    assert!(!wait_response.success, "Wait-for should fail on timeout");

    // Verify error has suggestion
    if let Some(err) = &wait_response.error {
        assert!(
            err.suggestion.is_some(),
            "Timeout error should have suggestion"
        );
        assert!(
            err.message.contains("Timeout"),
            "Error should mention timeout"
        );
    }

    server_handle.abort();
    let _ = std::fs::remove_file(&socket_path);
}

#[tokio::test]
async fn test_wait_for_invalid_regex() {
    let temp_dir = std::env::temp_dir();
    let socket_path = temp_dir.join(format!(
        "agent-terminal-waitfor-bad-{}.sock",
        std::process::id()
    ));
    let pid_path = socket_path.with_extension("pid");

    let server = DaemonServer::bind_to(socket_path.clone(), pid_path.clone())
        .await
        .expect("Failed to bind server");

    let server_handle = tokio::spawn(async move {
        let _ = timeout(Duration::from_secs(5), server.run()).await;
    });

    tokio::time::sleep(Duration::from_millis(50)).await;

    let stream = UnixStream::connect(&socket_path)
        .await
        .expect("Failed to connect");
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);

    // Spawn a session
    let spawn_request = Request {
        id: "spawn-1".to_string(),
        command: Command::Spawn {
            command: vec!["echo".to_string(), "test".to_string()],
            session_name: Some("waitfor-bad-test".to_string()),
            cwd: None,
            workspace: None,
            term: "xterm-256color".into(),
            colorterm: None,
            cols: None,
            rows: None,
        },
    };
    let request_json = serde_json::to_string(&spawn_request).unwrap();
    writer
        .write_all(request_json.as_bytes())
        .await
        .expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    let mut response_line = String::new();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");

    // Try invalid regex
    let wait_request = Request {
        id: "wait-bad".to_string(),
        command: Command::WaitFor {
            pattern: "[invalid(regex".to_string(), // Unbalanced brackets
            timeout_ms: Some(1000),
            regex: Some(true),
            session: Some("waitfor-bad-test".to_string()),
        },
    };
    let wait_json = serde_json::to_string(&wait_request).unwrap();
    writer.write_all(wait_json.as_bytes()).await.expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    response_line.clear();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");

    let wait_response: Response =
        serde_json::from_str(&response_line).expect("parse wait response");
    assert!(
        !wait_response.success,
        "Wait-for with invalid regex should fail"
    );

    if let Some(err) = &wait_response.error {
        assert!(
            err.message.contains("Invalid regex"),
            "Error should mention invalid regex"
        );
        assert!(
            err.suggestion.is_some(),
            "Should have suggestion for regex fix"
        );
    }

    server_handle.abort();
    let _ = std::fs::remove_file(&socket_path);
}

#[tokio::test]
async fn test_snapshot_await_change_detects_update() {
    let temp_dir = std::env::temp_dir();
    let socket_path = temp_dir.join(format!(
        "agent-terminal-await-change-{}.sock",
        std::process::id()
    ));
    let pid_path = socket_path.with_extension("pid");

    let server = DaemonServer::bind_to(socket_path.clone(), pid_path.clone())
        .await
        .expect("Failed to bind server");

    let server_handle = tokio::spawn(async move {
        let _ = timeout(Duration::from_secs(10), server.run()).await;
    });

    tokio::time::sleep(Duration::from_millis(50)).await;

    let stream = UnixStream::connect(&socket_path)
        .await
        .expect("Failed to connect");
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);

    // Spawn cat (echoes input)
    let spawn_request = Request {
        id: "spawn-1".to_string(),
        command: Command::Spawn {
            command: vec!["cat".to_string()],
            session_name: Some("await-test".to_string()),
            cwd: None,
            workspace: None,
            term: "xterm-256color".into(),
            colorterm: None,
            cols: None,
            rows: None,
        },
    };
    let request_json = serde_json::to_string(&spawn_request).unwrap();
    writer
        .write_all(request_json.as_bytes())
        .await
        .expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    let mut response_line = String::new();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Take baseline snapshot to get initial hash
    let snap_request = Request {
        id: "snap-baseline".to_string(),
        command: Command::Snapshot {
            session: Some("await-test".to_string()),
            workspace: None,
            format: Some(SnapshotFormat::Json),
            await_change: None,
            settle_ms: 0,
            timeout_ms: 30000,
            render_features: RenderFeatures::full(),
        },
    };
    let snap_json = serde_json::to_string(&snap_request).unwrap();
    writer.write_all(snap_json.as_bytes()).await.expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    response_line.clear();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");

    let baseline_response: Response =
        serde_json::from_str(&response_line).expect("parse baseline response");
    assert!(
        baseline_response.success,
        "Baseline snapshot should succeed"
    );

    let baseline_hash = match baseline_response.data {
        Some(ResponseData::ScreenState(state)) => state.content_hash.expect("should have hash"),
        _ => panic!("Expected ScreenState"),
    };

    // Type something to change the screen
    let type_request = Request {
        id: "type-1".to_string(),
        command: Command::Type {
            text: "hello".to_string(),
            session: Some("await-test".to_string()),
        },
    };
    let type_json = serde_json::to_string(&type_request).unwrap();
    writer.write_all(type_json.as_bytes()).await.expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    response_line.clear();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");

    // Request snapshot with await_change - should detect the change
    let start = std::time::Instant::now();
    let await_request = Request {
        id: "snap-await".to_string(),
        command: Command::Snapshot {
            session: Some("await-test".to_string()),
            workspace: None,
            format: Some(SnapshotFormat::Json),
            await_change: Some(baseline_hash),
            settle_ms: 50,
            timeout_ms: 5000,
            render_features: RenderFeatures::full(),
        },
    };
    let await_json = serde_json::to_string(&await_request).unwrap();
    writer
        .write_all(await_json.as_bytes())
        .await
        .expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    response_line.clear();
    timeout(Duration::from_secs(5), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");
    let elapsed = start.elapsed();

    let await_response: Response =
        serde_json::from_str(&response_line).expect("parse await response");
    assert!(await_response.success, "Await snapshot should succeed");

    // Verify it detected change quickly (not timing out)
    assert!(
        elapsed < Duration::from_secs(3),
        "Should detect change quickly, took {:?}",
        elapsed
    );

    // Verify hash actually changed
    if let Some(ResponseData::ScreenState(state)) = await_response.data {
        assert_ne!(
            state.content_hash,
            Some(baseline_hash),
            "Hash should have changed"
        );
        // Verify content contains what we typed
        assert!(
            state
                .rows
                .as_ref()
                .is_some_and(|rows| rows.iter().any(|row| row.t.contains("hello"))),
            "Text should contain 'hello'"
        );
    } else {
        panic!("Expected ScreenState response");
    }

    server_handle.abort();
    let _ = std::fs::remove_file(&socket_path);
}

#[tokio::test]
async fn test_snapshot_await_change_times_out_without_change() {
    let temp_dir = std::env::temp_dir();
    let socket_path = temp_dir.join(format!(
        "agent-terminal-await-timeout-{}.sock",
        std::process::id()
    ));
    let pid_path = socket_path.with_extension("pid");

    let server = DaemonServer::bind_to(socket_path.clone(), pid_path.clone())
        .await
        .expect("Failed to bind server");

    let server_handle = tokio::spawn(async move {
        let _ = timeout(Duration::from_secs(10), server.run()).await;
    });

    tokio::time::sleep(Duration::from_millis(50)).await;

    let stream = UnixStream::connect(&socket_path)
        .await
        .expect("Failed to connect");
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);

    let spawn_request = Request {
        id: "spawn-await-timeout".to_string(),
        command: Command::Spawn {
            command: vec!["cat".to_string()],
            session_name: Some("await-timeout-test".to_string()),
            cwd: None,
            workspace: None,
            term: "xterm-256color".into(),
            colorterm: None,
            cols: None,
            rows: None,
        },
    };
    let request_json = serde_json::to_string(&spawn_request).unwrap();
    writer
        .write_all(request_json.as_bytes())
        .await
        .expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    let mut response_line = String::new();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");

    tokio::time::sleep(Duration::from_millis(100)).await;

    let baseline_request = Request {
        id: "snap-await-timeout-baseline".to_string(),
        command: Command::Snapshot {
            session: Some("await-timeout-test".to_string()),
            workspace: None,
            format: Some(SnapshotFormat::Json),
            await_change: None,
            settle_ms: 0,
            timeout_ms: 30000,
            render_features: RenderFeatures::full(),
        },
    };
    let baseline_json = serde_json::to_string(&baseline_request).unwrap();
    writer
        .write_all(baseline_json.as_bytes())
        .await
        .expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    response_line.clear();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");

    let baseline_response: Response =
        serde_json::from_str(&response_line).expect("parse baseline response");
    let baseline_hash = match baseline_response.data {
        Some(ResponseData::ScreenState(state)) => state.content_hash.expect("should have hash"),
        _ => panic!("Expected ScreenState"),
    };

    let await_request = Request {
        id: "snap-await-timeout".to_string(),
        command: Command::Snapshot {
            session: Some("await-timeout-test".to_string()),
            workspace: None,
            format: Some(SnapshotFormat::Json),
            await_change: Some(baseline_hash),
            settle_ms: 0,
            timeout_ms: 200,
            render_features: RenderFeatures::full(),
        },
    };
    let await_json = serde_json::to_string(&await_request).unwrap();
    writer
        .write_all(await_json.as_bytes())
        .await
        .expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    response_line.clear();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");

    let await_response: Response =
        serde_json::from_str(&response_line).expect("parse await response");
    assert!(
        !await_response.success,
        "Await snapshot should time out when the screen does not change"
    );

    if let Some(err) = &await_response.error {
        assert!(
            err.message.contains("waiting for screen to change"),
            "error should explain the wait timeout, got: {}",
            err.message
        );
    } else {
        panic!("Expected timeout error response");
    }

    server_handle.abort();
    let _ = std::fs::remove_file(&socket_path);
}

#[tokio::test]
async fn test_spawn_with_invalid_cwd_fails() {
    let temp_dir = std::env::temp_dir();
    let socket_path = temp_dir.join(format!("agent-terminal-cwd-{}.sock", std::process::id()));
    let pid_path = socket_path.with_extension("pid");

    let server = DaemonServer::bind_to(socket_path.clone(), pid_path.clone())
        .await
        .expect("Failed to bind server");

    let server_handle = tokio::spawn(async move {
        let _ = timeout(Duration::from_secs(5), server.run()).await;
    });

    tokio::time::sleep(Duration::from_millis(50)).await;

    let stream = UnixStream::connect(&socket_path)
        .await
        .expect("Failed to connect");
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);

    // Try to spawn with nonexistent cwd
    let spawn_request = Request {
        id: "spawn-bad-cwd".to_string(),
        command: Command::Spawn {
            command: vec!["pwd".to_string()],
            session_name: Some("bad-cwd-test".to_string()),
            cwd: Some("/nonexistent/path/that/does/not/exist".to_string()),
            workspace: None,
            term: "xterm-256color".into(),
            colorterm: None,
            cols: None,
            rows: None,
        },
    };
    let request_json = serde_json::to_string(&spawn_request).unwrap();
    writer
        .write_all(request_json.as_bytes())
        .await
        .expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    let mut response_line = String::new();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");

    let spawn_response: Response =
        serde_json::from_str(&response_line).expect("parse spawn response");
    assert!(
        !spawn_response.success,
        "Spawn with nonexistent cwd should fail"
    );

    if let Some(err) = &spawn_response.error {
        assert!(
            err.message.contains("does not exist"),
            "Error should mention directory does not exist, got: {}",
            err.message
        );
        assert!(
            err.suggestion.is_some(),
            "Should have suggestion for invalid cwd"
        );
    }

    server_handle.abort();
    let _ = std::fs::remove_file(&socket_path);
    let _ = std::fs::remove_file(&pid_path);
}

#[tokio::test]
async fn test_snapshot_with_elements() {
    use agent_terminal_core::elements::ElementKind;

    let temp_dir = std::env::temp_dir();
    let socket_path = temp_dir.join(format!("agent-terminal-elem-{}.sock", std::process::id()));
    let pid_path = socket_path.with_extension("pid");

    let server = DaemonServer::bind_to(socket_path.clone(), pid_path.clone())
        .await
        .expect("Failed to bind server");

    let server_handle = tokio::spawn(async move {
        let _ = timeout(Duration::from_secs(5), server.run()).await;
    });

    tokio::time::sleep(Duration::from_millis(50)).await;

    let stream = UnixStream::connect(&socket_path)
        .await
        .expect("Failed to connect");
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);

    // Spawn a session with output containing detectable elements:
    // - [OK] and [Cancel] → Buttons (bracket pattern, confidence 0.8)
    // - [x] and [ ] → Toggles (checkbox pattern, confidence 1.0)
    let spawn_request = Request {
        id: "spawn-elem".to_string(),
        command: Command::Spawn {
            command: vec![
                "printf".to_string(),
                "Options: [x] Enable  [ ] Debug\nActions: [OK] [Cancel]\n".to_string(),
            ],
            session_name: Some("elem-test".to_string()),
            cwd: None,
            workspace: None,
            term: "xterm-256color".into(),
            colorterm: None,
            cols: None,
            rows: None,
        },
    };
    let request_json = serde_json::to_string(&spawn_request).unwrap();
    writer
        .write_all(request_json.as_bytes())
        .await
        .expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    let mut response_line = String::new();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");

    // Give printf time to complete
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Request snapshot with Full format (includes elements)
    let snap_request = Request {
        id: "snap-elem".to_string(),
        command: Command::Snapshot {
            session: Some("elem-test".to_string()),
            workspace: None,
            format: Some(SnapshotFormat::Json),
            await_change: None,
            settle_ms: 0,
            timeout_ms: 30000,
            render_features: RenderFeatures::full(),
        },
    };
    let snap_json = serde_json::to_string(&snap_request).unwrap();
    writer.write_all(snap_json.as_bytes()).await.expect("write");
    writer.write_all(b"\n").await.expect("newline");
    writer.flush().await.expect("flush");

    response_line.clear();
    timeout(Duration::from_secs(2), reader.read_line(&mut response_line))
        .await
        .expect("timeout")
        .expect("read");

    let snap_response: Response =
        serde_json::from_str(&response_line).expect("parse snap response");
    assert!(snap_response.success, "Snapshot should succeed");

    // Verify ScreenState with elements
    if let Some(ResponseData::ScreenState(screen_state)) = snap_response.data {
        // Json format includes rows
        assert!(
            screen_state.rows.is_some(),
            "Full format should include text"
        );

        // Full format SHOULD include elements
        assert!(
            screen_state.elements.is_some(),
            "Full format should include elements"
        );

        // Full format SHOULD include content_hash
        assert!(
            screen_state.content_hash.is_some(),
            "Full format should include content_hash"
        );

        let elements = screen_state.elements.unwrap();

        // Should detect at least the toggles (checkboxes are high confidence)
        // [x] -> Toggle checked=true, [ ] -> Toggle checked=false
        let toggles: Vec<_> = elements
            .iter()
            .filter(|e| e.kind == ElementKind::Toggle)
            .collect();
        assert!(
            toggles.len() >= 2,
            "Should detect at least 2 toggles, found {}",
            toggles.len()
        );

        // Verify toggle states
        let checked_toggle = toggles.iter().find(|t| t.checked == Some(true));
        let unchecked_toggle = toggles.iter().find(|t| t.checked == Some(false));
        assert!(
            checked_toggle.is_some(),
            "Should have a checked toggle ([x])"
        );
        assert!(
            unchecked_toggle.is_some(),
            "Should have an unchecked toggle ([ ])"
        );

        // Check toggle confidence is 1.0 (checkbox pattern)
        for toggle in &toggles {
            assert!(
                (toggle.confidence - 1.0).abs() < f32::EPSILON,
                "Toggle confidence should be 1.0, got {}",
                toggle.confidence
            );
        }

        // May also detect [OK] and [Cancel] as buttons
        let buttons: Vec<_> = elements
            .iter()
            .filter(|e| e.kind == ElementKind::Button)
            .collect();
        // Buttons have 0.8 confidence (bracket pattern)
        for button in &buttons {
            assert!(
                (button.confidence - 0.8).abs() < f32::EPSILON,
                "Button confidence should be 0.8, got {}",
                button.confidence
            );
        }

        // Verify JSON serialization is clean (check raw response)
        // - Non-focused elements should NOT have "focused" in their JSON
        // - Buttons should NOT have "checked" in their JSON
        let raw_json = &response_line;
        // Count occurrences of "focused" - should only appear for focused elements
        let focused_count = raw_json.matches("\"focused\"").count();
        let elements_with_focus = elements.iter().filter(|e| e.focused).count();
        assert_eq!(
            focused_count, elements_with_focus,
            "JSON should only include 'focused' for focused elements"
        );
    } else {
        panic!(
            "Expected ScreenState response data, got: {:?}",
            snap_response.data
        );
    }

    server_handle.abort();
    let _ = std::fs::remove_file(&socket_path);
}
