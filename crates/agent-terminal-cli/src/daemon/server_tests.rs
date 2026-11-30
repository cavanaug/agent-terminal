use super::*;
use agent_terminal_core::error::ErrorCode;
use agent_terminal_core::format::{RenderFeatures, RowRange};
use agent_terminal_core::protocol::{
    Command, Observe, SendPayload, SnapshotFormat, SnapshotReply, WaitCondition, PROTOCOL_VERSION,
};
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
        v: PROTOCOL_VERSION,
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

/// A daemon on a temp socket plus one connected client.
struct TestDaemon {
    _dir: tempfile::TempDir,
    reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: tokio::net::unix::OwnedWriteHalf,
    stop: ShutdownSignal,
    handle: tokio::task::JoinHandle<Result<()>>,
    next_id: u64,
}

impl TestDaemon {
    async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("t.sock");
        let server = DaemonServer::bind_to(socket_path.clone(), socket_path.with_extension("pid"))
            .await
            .unwrap();
        let stop = server.shutdown_signal();
        let handle = tokio::spawn(async move { server.run().await });
        let (reader, writer) = UnixStream::connect(&socket_path)
            .await
            .unwrap()
            .into_split();
        Self {
            _dir: dir,
            reader: BufReader::new(reader),
            writer,
            stop,
            handle,
            next_id: 0,
        }
    }

    async fn send(&mut self, command: Command) -> Response {
        self.next_id += 1;
        let raw = serde_json::to_string(&Request::new(self.next_id.to_string(), command)).unwrap();
        roundtrip(&mut self.reader, &mut self.writer, &raw).await
    }

    async fn ok(&mut self, command: Command) -> ResponseData {
        let response = self.send(command).await;
        assert!(response.success, "{:?}", response.error);
        response.data.unwrap()
    }

    async fn spawn(&mut self, name: Option<&str>, script: &str) -> String {
        match self
            .ok(Command::Spawn {
                command: vec!["sh".into(), "-c".into(), script.into()],
                session_name: name.map(str::to_string),
                cwd: Some("/".into()),
                env: vec![],
                term: "xterm-256color".into(),
                colorterm: None,
                cols: Some(40),
                rows: Some(10),
            })
            .await
        {
            ResponseData::SessionCreated { name, .. } => name,
            other => panic!("{other:?}"),
        }
    }

    async fn wait_text(&mut self, session: &str, text: &str) {
        self.ok(Command::Wait {
            session: Some(session.into()),
            condition: WaitCondition {
                text: Some(text.into()),
                ..WaitCondition::default()
            },
            timeout_ms: Some(5000),
            snapshot: None,
        })
        .await;
    }

    async fn snapshot(&mut self, session: &str, format: SnapshotFormat) -> SnapshotReply {
        match self
            .ok(Command::Snapshot {
                session: Some(session.into()),
                format,
                render_features: RenderFeatures::full(),
                elements: false,
                rows: None,
                line_numbers: false,
                header: true,
                full: false,
            })
            .await
        {
            ResponseData::Snapshot(reply) => reply,
            other => panic!("{other:?}"),
        }
    }

    async fn shutdown(self) {
        self.stop.trigger();
        timeout(Duration::from_secs(5), self.handle)
            .await
            .expect("shutdown")
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
async fn spawn_names_default_then_s1_and_reports_duplicates() {
    let mut d = TestDaemon::start().await;
    assert_eq!(d.spawn(None, "sleep 30").await, "default");
    assert_eq!(d.spawn(None, "sleep 30").await, "s1");
    assert_eq!(d.spawn(Some("web"), "sleep 30").await, "web");
    let dup = d
        .send(Command::Spawn {
            command: vec!["true".into()],
            session_name: Some("web".into()),
            cwd: Some("/".into()),
            env: vec![],
            term: "xterm".into(),
            colorterm: None,
            cols: None,
            rows: None,
        })
        .await;
    assert_eq!(dup.error.unwrap().code, ErrorCode::DuplicateSession);
    let bad = d
        .send(Command::Spawn {
            command: vec!["true".into()],
            session_name: Some("bad name".into()),
            cwd: Some("/".into()),
            env: vec![],
            term: "xterm".into(),
            colorterm: None,
            cols: Some(501),
            rows: None,
        })
        .await;
    assert_eq!(bad.error.unwrap().code, ErrorCode::InvalidInput);
    d.shutdown().await;
}

#[tokio::test]
async fn close_reports_the_session_name() {
    let mut d = TestDaemon::start().await;
    d.spawn(Some("web"), "sleep 30").await;
    match d
        .ok(Command::Close {
            session: Some("web".into()),
        })
        .await
    {
        ResponseData::Ok { message } => assert_eq!(message, "Session web closed"),
        other => panic!("{other:?}"),
    }
    d.shutdown().await;
}

#[tokio::test]
async fn snapshot_formats_and_rows() {
    let mut d = TestDaemon::start().await;
    let name = d
        .spawn(
            Some("snap"),
            "printf 'one\\ntwo\\n\\033[1mbold\\033[0m\\n'; sleep 30",
        )
        .await;
    d.wait_text(&name, "bold").await;

    let text = d.snapshot(&name, SnapshotFormat::Text).await;
    let content = text.content.unwrap();
    let mut lines = content.lines();
    let header = lines.next().unwrap();
    assert!(header.starts_with("# session=snap size=40x10 cursor=3,0 visible hash="));
    assert!(header.ends_with(" status=running"), "{header}");
    assert_eq!(lines.collect::<Vec<_>>(), ["one", "two", "bold"]);
    assert!(!content.contains('\x1b'));

    let ansi = d
        .snapshot(&name, SnapshotFormat::Ansi)
        .await
        .content
        .unwrap();
    assert!(ansi.contains("\x1b[1mbold\x1b[0m"), "{ansi:?}");

    let json = d
        .snapshot(&name, SnapshotFormat::Json)
        .await
        .snapshot
        .unwrap();
    assert_eq!(json.session, "snap");
    assert_eq!(json.rows.len(), 3, "blank rows omitted");
    assert_eq!(json.hash.len(), 16);
    assert_eq!(json.size.rows, 10);

    let ranged = d
        .ok(Command::Snapshot {
            session: Some(name.clone()),
            format: SnapshotFormat::Text,
            render_features: RenderFeatures::full(),
            elements: false,
            rows: Some(RowRange::parse("1:2").unwrap()),
            line_numbers: true,
            header: false,
            full: true,
        })
        .await;
    match ranged {
        ResponseData::Snapshot(reply) => {
            assert_eq!(reply.content.unwrap(), " 1│two\n");
            assert_eq!(reply.full.unwrap().rows.len(), 3, "full ignores --rows");
        }
        other => panic!("{other:?}"),
    }
    d.shutdown().await;
}

#[tokio::test]
async fn diff_returns_previous_snapshot_as_baseline() {
    let mut d = TestDaemon::start().await;
    let name = d.spawn(None, "cat").await;
    let first = d
        .ok(Command::Diff {
            session: None,
            update_baseline: true,
        })
        .await;
    let ResponseData::DiffBase { before, after } = first else {
        panic!("{first:?}")
    };
    assert!(before.is_none());
    let first_id = after.snapshot_id;

    d.ok(Command::Send {
        session: None,
        payload: SendPayload::Notation {
            text: "hello<CR>".into(),
        },
        delay_ms: 0,
        observe: Observe::default(),
    })
    .await;
    d.wait_text(&name, "hello").await;
    let second = d
        .ok(Command::Diff {
            session: None,
            update_baseline: true,
        })
        .await;
    let ResponseData::DiffBase { before, after } = second else {
        panic!("{second:?}")
    };
    assert_eq!(before.unwrap().snapshot_id, first_id);
    assert!(after.row_texts().iter().any(|t| t.contains("hello")));

    // A diff that does not update the baseline leaves it alone.
    let probe = d
        .ok(Command::Diff {
            session: None,
            update_baseline: false,
        })
        .await;
    let ResponseData::DiffBase { before: none, .. } = probe else {
        panic!("{probe:?}")
    };
    assert!(none.is_none());

    // A snapshot also becomes the baseline.
    let snap = d.snapshot("default", SnapshotFormat::Text).await;
    assert!(snap.content.is_some());
    let third = d
        .ok(Command::Diff {
            session: None,
            update_baseline: true,
        })
        .await;
    let ResponseData::DiffBase { before, .. } = third else {
        panic!("{third:?}")
    };
    assert_eq!(before.unwrap().snapshot_id, after.snapshot_id + 2);
    d.shutdown().await;
}

#[tokio::test]
async fn implicit_session_resolution_over_the_protocol() {
    let mut d = TestDaemon::start().await;
    let none = d
        .send(Command::Diff {
            session: None,
            update_baseline: true,
        })
        .await;
    assert_eq!(none.error.unwrap().code, ErrorCode::NoSession);
    d.spawn(Some("a"), "sleep 30").await;
    d.spawn(Some("b"), "sleep 30").await;
    let many = d
        .send(Command::Diff {
            session: None,
            update_baseline: true,
        })
        .await;
    assert_eq!(many.error.unwrap().code, ErrorCode::AmbiguousSession);
    d.ok(Command::Close {
        session: Some("b".into()),
    })
    .await;
    d.ok(Command::Diff {
        session: None,
        update_baseline: true,
    })
    .await;
    let gone = d
        .send(Command::Close {
            session: Some("b".into()),
        })
        .await;
    assert_eq!(gone.error.unwrap().code, ErrorCode::SessionNotFound);
    d.shutdown().await;
}

async fn roundtrip(
    reader: &mut BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    raw: &str,
) -> Response {
    writer.write_all(raw.as_bytes()).await.unwrap();
    writer.write_all(b"\n").await.unwrap();
    let mut line = String::new();
    timeout(Duration::from_secs(2), reader.read_line(&mut line))
        .await
        .expect("response timeout")
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

#[tokio::test]
async fn hello_is_always_answered_and_old_versions_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let socket_path = dir.path().join("v.sock");
    let server = DaemonServer::bind_to(socket_path.clone(), socket_path.with_extension("pid"))
        .await
        .unwrap();
    let stop = server.shutdown_signal();
    let handle = tokio::spawn(async move { server.run().await });

    let (r, mut w) = UnixStream::connect(&socket_path)
        .await
        .unwrap()
        .into_split();
    let mut r = BufReader::new(r);

    let hello = roundtrip(&mut r, &mut w, r#"{"id":"h","command":{"action":"hello"}}"#).await;
    match hello.data {
        Some(ResponseData::Hello {
            protocol,
            sessions,
            running,
            pid,
            ..
        }) => {
            assert_eq!(protocol, PROTOCOL_VERSION);
            assert_eq!((sessions, running), (0, 0));
            assert_eq!(pid, std::process::id());
        }
        other => panic!("expected hello, got {other:?}"),
    }

    let old = roundtrip(
        &mut r,
        &mut w,
        r#"{"id":"o","command":{"action":"list_sessions"}}"#,
    )
    .await;
    assert!(!old.success);
    assert_eq!(
        old.error.unwrap().code,
        agent_terminal_core::error::ErrorCode::ProtocolMismatch
    );

    let v1 = roundtrip(
        &mut r,
        &mut w,
        r#"{"v":1,"id":"p","command":{"action":"list_sessions"}}"#,
    )
    .await;
    assert_eq!(
        v1.error.unwrap().code,
        agent_terminal_core::error::ErrorCode::ProtocolMismatch
    );

    let current = roundtrip(
        &mut r,
        &mut w,
        r#"{"v":2,"id":"c","command":{"action":"list_sessions"}}"#,
    )
    .await;
    assert!(current.success);

    stop.trigger();
    timeout(Duration::from_secs(3), handle)
        .await
        .expect("idle connection must not block shutdown")
        .unwrap()
        .unwrap();
    assert!(!socket_path.exists());
}

#[tokio::test]
async fn second_daemon_on_same_socket_reports_already_running() {
    let dir = tempfile::tempdir().unwrap();
    let socket_path = dir.path().join("lock.sock");
    let pid_path = socket_path.with_extension("pid");
    let first = DaemonServer::bind_to(socket_path.clone(), pid_path.clone())
        .await
        .unwrap();
    let err = DaemonServer::bind_to(socket_path.clone(), pid_path.clone())
        .await
        .err()
        .expect("second bind must fail");
    assert!(err.downcast_ref::<AlreadyRunning>().is_some(), "{err:#}");
    assert!(socket_path.exists(), "loser must not delete the socket");
    drop(first);
    assert!(!socket_path.exists());
    // Lock released: a new daemon can take over. Retry briefly: a child
    // forked concurrently by another test can inherit the lock fd until its
    // exec closes it (O_CLOEXEC), holding the flock for a moment.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let third = loop {
        match DaemonServer::bind_to(socket_path.clone(), pid_path.clone()).await {
            Err(e)
                if e.downcast_ref::<AlreadyRunning>().is_some()
                    && std::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            other => break other,
        }
    };
    assert!(third.is_ok(), "{:#}", third.err().unwrap());
}

#[tokio::test]
async fn stale_socket_is_replaced_while_holding_the_lock() {
    let dir = tempfile::tempdir().unwrap();
    let socket_path = dir.path().join("stale.sock");
    drop(std::os::unix::net::UnixListener::bind(&socket_path).unwrap());
    assert!(socket_path.exists());
    let server =
        DaemonServer::bind_to(socket_path.clone(), socket_path.with_extension("pid")).await;
    assert!(server.is_ok());
}

#[test]
fn spawn_requires_an_absolute_existing_cwd() {
    assert!(validate_spawn_cwd(None).is_err());
    assert!(validate_spawn_cwd(Some("relative/dir")).is_err());
    assert!(validate_spawn_cwd(Some("/definitely/not/here")).is_err());
    assert_eq!(
        validate_spawn_cwd(Some("/")).unwrap(),
        std::path::PathBuf::from("/")
    );
}
